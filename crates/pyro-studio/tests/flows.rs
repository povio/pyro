//! Flows and review end to end: a small app served locally, States in a worktree built by a real
//! `pyro serve --fork`, input recorded on a frame, a flow played through frames, exported as a
//! Playwright test, and a review report of a style edit. Needs a built `pyro` binary
//! (`cargo build --profile test-fast -p pyro`, or `PYRO_BIN`); without one the tests say so and pass.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pyro_studio::engine::{FrameSpec, Mouse};
use pyro_studio::flows::model::{Action, Link};
use pyro_studio::flows::play::{play, CoreHost, wait_idle, Fingerprint, PlayEvent, PlayOptions};
use pyro_studio::flows::record::{ask, Recorder};
use pyro_studio::flows::{export, FlowStore};
use pyro_studio::review::capture::{decode_png, Capturer};
use pyro_studio::review::diff::{diff, Options};
use pyro_studio::review::report::{self, Attach, Pair};
use pyro_studio::states::model::*;
use pyro_studio::states::server::find_pyro;
use pyro_studio::states::{LiveFrame, Phase, StatesCore};

const PAGE: &str = r#"<!doctype html><meta charset=utf-8><title>Pandas</title>
<style>
body{font:16px sans-serif;margin:16px;background:#fff;color:#111}
#list li{padding:4px 8px;margin:2px;background:#cfc;list-style:none;color:#111}
button{padding:8px 16px;background:#ddd;border:0;color:#111}
dialog{padding:24px;background:#ffe;color:#111}
</style>
<h1>Pandas</h1>
<ul id=list></ul>
<p><button id=add>Add</button> <a href="/about">About</a></p>
<dialog id=dlg><form id=f><label>Name <input id=name></label> <button type=submit>Save</button></form></dialog>
<script>
function render(items){ document.getElementById('list').innerHTML = items.map(i=>'<li>'+i.name+'</li>').join(''); }
fetch('/api/items').then(r=>r.json()).then(render);
document.getElementById('add').addEventListener('click', ()=>document.getElementById('dlg').showModal());
document.getElementById('f').addEventListener('submit', (e)=>{
  e.preventDefault();
  const name = document.getElementById('name').value;
  fetch('/api/items', {method:'POST', body: name}).then(()=>{
    const li = document.createElement('li'); li.textContent = name; document.getElementById('list').appendChild(li);
    document.getElementById('dlg').close();
  });
});
</script>"#;

const ABOUT: &str = "<!doctype html><meta charset=utf-8><title>About</title><h1>About the pandas</h1><p>They eat bamboo.</p><a href=\"/\">Home</a>";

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
    let mut it = req.split_whitespace();
    let (method, path) = (it.next().unwrap_or("GET"), it.next().unwrap_or("/"));
    let (ctype, body) = if path.starts_with("/api/items") {
        ("application/json", if method == "POST" { "{}".to_owned() } else { r#"[{"name":"Panda"},{"name":"Red panda"}]"#.to_owned() })
    } else if path.starts_with("/about") {
        ("text/html; charset=utf-8", ABOUT.to_owned())
    } else {
        ("text/html; charset=utf-8", PAGE.to_owned())
    };
    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
}

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("pyro-flows-it-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn role(r: &str, name: &str) -> Target {
    Target { role: Some(r.into()), name: Some(name.into()), ..Target::default() }
}

struct Env {
    core: Arc<StatesCore>,
    worktree: PathBuf,
}

/// The app, its States (home, add-dialog, about) built; `None` when there is no pyro binary.
fn env(tag: &str) -> Option<Env> {
    let Ok(bin) = find_pyro() else {
        eprintln!("SKIPPED: no pyro binary (cargo build --profile test-fast -p pyro, or set PYRO_BIN)");
        return None;
    };
    eprintln!("using {}", bin.display());
    let origin = serve_app();
    let worktree = tmp(tag);
    let core = StatesCore::new(&worktree, Some(bin));
    core.set_app_url(Some(&format!("{origin}/")));
    let mut home = core.create("Home", None).unwrap();
    home.route = Some("/".into());
    home.environment.viewport = Some(Viewport { width: 480, height: 360 });
    core.update(home).unwrap();
    let mut dialog = core.create("Add dialog", Some("home")).unwrap();
    dialog.ui.dialogs = vec![DialogOpen { selector: "#dlg".into(), modal: true, open: true }];
    dialog.ui.forms.insert("#name".into(), FormValue::Text("Bamboo".into()));
    core.update(dialog).unwrap();
    let mut about = core.create("About", None).unwrap();
    about.route = Some("/about".into());
    core.update(about).unwrap();
    let statuses = core.materialize(None);
    assert!(statuses.iter().all(|s| s.phase == Phase::Ready), "{statuses:?}");
    Some(Env { core, worktree })
}

fn open(core: &Arc<StatesCore>, state: &str, id: u32) -> (LiveFrame, Capturer) {
    let cap = Capturer::new();
    let f = core.open(state, FrameSpec { url: String::new(), width: 480, height: 360, scale: 1.0, mobile: false }, id, 0.0, Box::new(cap.clone())).unwrap();
    assert!(cap.wait_after(0, Duration::from_secs(20)), "no pixels");
    wait_idle(&f, Duration::from_secs(3));
    (f, cap)
}

fn center(f: &LiveFrame, js_sel: &str) -> (f64, f64) {
    let v = f.eval(&format!("(() => {{ const r = document.querySelector({js_sel:?}).getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; }})()")).unwrap();
    (v[0].as_f64().unwrap(), v[1].as_f64().unwrap())
}

fn clicked(rec: &mut Recorder, f: &LiveFrame, x: f64, y: f64) {
    for kind in [Mouse::Down, Mouse::Up] {
        rec.mouse(f, kind, x, y);
        f.mouse(kind, x, y, 0.0, 0.0).unwrap();
    }
}

fn items(f: &LiveFrame) -> String {
    f.eval("Array.from(document.querySelectorAll('#list li')).map(l => l.textContent).join(',')").unwrap().as_str().unwrap().to_owned()
}

#[test]
fn record_a_session_and_save_it_as_a_state() {
    let Some(env) = env("record") else { return };
    let core = &env.core;
    let (f, _cap) = open(core, "home", 1);
    assert_eq!(items(&f), "Panda,Red panda");
    let mut rec = Recorder::new();
    rec.start(&f);

    // The locators the page chooses.
    let add = ask(&f, "at(1, 1)");
    assert!(add.is_null() || add["tag"].is_string());
    let (x, y) = center(&f, "#add");
    let hit = ask(&f, &format!("at({x}, {y})"));
    assert_eq!(hit["target"], serde_json::json!({ "role": "button", "name": "Add" }), "{hit}");
    assert_eq!(hit["how"], "role");
    let (ax, ay) = center(&f, "a");
    assert_eq!(ask(&f, &format!("at({ax}, {ay})"))["target"], serde_json::json!({ "role": "link", "name": "About" }));
    let li = center(&f, "#list li");
    let li_hit = ask(&f, &format!("at({}, {})", li.0, li.1));
    // "Panda" is also a substring of "Red panda", so neither role+name nor text names it alone: css.
    assert_eq!(li_hit["target"], serde_json::json!({ "css": "#list > li:nth-of-type(1)" }), "{li_hit}");
    assert_eq!(li_hit["how"], "css");

    // Click "Add", click the field, type a name, click Save.
    clicked(&mut rec, &f, x, y);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(f.eval("document.getElementById('dlg').open").unwrap(), true);
    let (nx, ny) = center(&f, "#name");
    let field = ask(&f, &format!("at({nx}, {ny})"));
    assert_eq!(field["target"], serde_json::json!({ "role": "textbox", "name": "Name" }), "{field}");
    clicked(&mut rec, &f, nx, ny);
    for chunk in ["Bam", "boo"] {
        rec.text(&f, chunk);
        f.text(chunk).unwrap();
    }
    assert_eq!(f.eval("document.getElementById('name').value").unwrap(), "Bamboo");
    let (sx, sy) = center(&f, "button[type=submit]");
    clicked(&mut rec, &f, sx, sy);
    wait_idle(&f, Duration::from_secs(3));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(items(&f), "Panda,Red panda,Bamboo");
    let recorded = rec.finish(&f);
    let steps: Vec<Step> = recorded.iter().map(|r| r.step.clone()).collect();
    eprintln!("recorded: {steps:#?}");
    assert_eq!(
        steps,
        vec![
            Step::Click { target: role("button", "Add") },
            Step::Fill { target: role("textbox", "Name"), value: "Bamboo".into() },
            Step::Click { target: role("button", "Save") },
            Step::Wait { target: None, ms: None },
        ]
    );

    // Save as State: derived from Home, materializes to the same page.
    let saved = rec.save_as_state(core, "home", "Home, added").unwrap();
    assert_eq!((saved.id.as_str(), saved.base.as_deref()), ("home-added", Some("home")));
    let st = core.materialize(Some(&["home-added".to_string()]));
    let st = st.iter().find(|s| s.id == "home-added").unwrap();
    assert_eq!(st.phase, Phase::Ready, "{st:?}");
    let (g, _c) = open(core, "home-added", 2);
    assert_eq!(items(&g), "Panda,Red panda,Bamboo", "the State replays the recording");
    let (a, b) = (Fingerprint::read(&f).unwrap(), Fingerprint::read(&g).unwrap());
    assert!(a.mismatch(&b, 0.95).is_none(), "same page: {:?}", a.mismatch(&b, 0.95));
    core.shutdown();
}

#[test]
fn play_a_three_node_flow_and_catch_a_wrong_link() {
    let Some(env) = env("play") else { return };
    let core = &env.core;
    // home-added by hand (what the recording gave).
    let mut added = core.create("Home, added", Some("home")).unwrap();
    added.steps = vec![
        Step::Click { target: role("button", "Add") },
        Step::Fill { target: Target { label: Some("Name".into()), ..Target::default() }, value: "Bamboo".into() },
        Step::Click { target: role("button", "Save") },
        Step::Wait { target: None, ms: None },
    ];
    core.update(added).unwrap();
    core.materialize(None);

    let flows = FlowStore::open(&env.worktree);
    flows.create("Add a panda").unwrap();
    flows.add_link("add-a-panda", Link { id: "open".into(), from: "home".into(), to: "add-dialog".into(), element: role("button", "Add"), action: Action::Click, ..Link::default() }).unwrap();
    flows
        .add_link(
            "add-a-panda",
            Link {
                id: "save".into(),
                from: "add-dialog".into(),
                to: "home-added".into(),
                element: Target { label: Some("Name".into()), ..Target::default() },
                action: Action::Submit,
                steps_between: vec![Step::Wait { target: None, ms: None }],
                ..Link::default()
            },
        )
        .unwrap();
    let flow = flows.get("add-a-panda").unwrap();
    let ids: std::collections::BTreeSet<String> = core.list().into_iter().map(|s| s.id).collect();
    assert!(flow.validate(&ids).is_empty(), "{:?}", flow.validate(&ids));
    assert_eq!(flow.nodes.len(), 3);

    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let caps = env.worktree.join("captures");
    let opts = PlayOptions { capture_dir: Some(caps.clone()), ..PlayOptions::default() };
    let report = play(&CoreHost(core.clone()), &flow, &opts, &move |e: PlayEvent| sink.lock().unwrap().push(e)).unwrap();
    let events = events.lock().unwrap().clone();
    for e in &events {
        eprintln!("  {e:?}");
    }
    assert!(report.ok(), "{report:?}");
    assert_eq!(report.visited, vec!["home", "add-dialog", "home-added"]);
    assert_eq!(report.links_played, vec!["open", "save"]);
    assert!(matches!(events.first(), Some(PlayEvent::NodeEntered { node, link: None, .. }) if node == "home"));
    assert!(matches!(events.last(), Some(PlayEvent::Done { ok: true })));
    assert!(events.iter().any(|e| matches!(e, PlayEvent::StepRun { link, index: 0, .. } if link == "save")));
    assert!(events.iter().any(|e| matches!(e, PlayEvent::NodeEntered { node, link: Some(l), .. } if node == "home-added" && l == "save")));
    assert!(report.steps_run >= 3);
    let pngs: Vec<_> = std::fs::read_dir(caps.join("add-a-panda")).unwrap().flatten().collect();
    assert!(pngs.len() >= 5, "node and step captures: {}", pngs.len());
    assert!(report.captures.iter().all(|p| decode_png(&std::fs::read(p).unwrap()).unwrap().width == 480));

    // A link whose target is wrong: "Add" does not lead to About.
    let mut bad = flow.clone();
    bad.id = "bad".into();
    bad.links.truncate(1);
    bad.links[0].to = "about".into();
    bad.add_node("about", 0.0, 0.0);
    let report = play(&CoreHost(core.clone()), &bad, &PlayOptions::default(), &|_: PlayEvent| {}).unwrap();
    eprintln!("mismatches: {:?}", report.mismatches);
    assert!(!report.ok());
    assert_eq!(report.mismatches.len(), 1);
    assert_eq!(report.mismatches[0].link, "open");
    assert!(report.mismatches[0].detail.contains("/about"), "{}", report.mismatches[0].detail);

    // A link whose element is not there fails loudly.
    let mut gone = flow.clone();
    gone.id = "gone".into();
    gone.links.truncate(1);
    gone.links[0].element = role("button", "Delete everything");
    let report = play(&CoreHost(core.clone()), &gone, &PlayOptions::default(), &|_: PlayEvent| {}).unwrap();
    assert_eq!(report.failures.len(), 1, "{report:?}");
    assert!(report.failures[0].1.contains("no element"), "{:?}", report.failures);

    // ── export: a Playwright test and baselines ──
    let flow = flows.get("add-a-panda").unwrap();
    let all = core.store().all();
    let written = export::export_flow(&env.worktree, &flow, &all).unwrap();
    assert_eq!(written.len(), 4);
    let spec = std::fs::read_to_string(env.worktree.join(export::DIR).join("add-a-panda.spec.ts")).unwrap();
    eprintln!("{spec}");
    assert!(spec.contains("page.getByRole('button', { name: 'Add' }).click()"));
    assert!(spec.contains("page.getByLabel('Name').press('Enter')"));
    assert!(spec.contains("toHaveScreenshot('add-a-panda-home-added.png')"));
    let nodes: Vec<String> = flow.nodes.iter().map(|n| n.state.clone()).collect();
    let sizes = [pyro_studio::review::Size { width: 480, height: 360, scale: 1.0 }];
    let dir = env.worktree.join("cap");
    let files = pyro_studio::review::capture_all(core, &nodes, &sizes, &dir, 9500).unwrap();
    assert_eq!(files, vec!["home@480x360.png", "add-dialog@480x360.png", "home-added@480x360.png"]);
    let images: Vec<(String, Vec<u8>)> = nodes.iter().zip(&files).map(|(n, f)| (n.clone(), std::fs::read(dir.join(f)).unwrap())).collect();
    let baselines = export::write_baselines(&env.worktree, &flow, &images).unwrap();
    assert!(baselines[0].ends_with("baselines/add-a-panda-home.png"));
    // The three screens look different.
    let imgs: Vec<_> = images.iter().map(|(_, p)| decode_png(p).unwrap()).collect();
    assert!(!diff(&imgs[0], &imgs[1], &Options::default()).is_identical());
    assert!(!diff(&imgs[0], &imgs[2], &Options::default()).is_identical());
    assert!(diff(&imgs[0], &imgs[0], &Options::default()).is_identical());
    core.shutdown();
}

#[test]
fn review_a_style_edit_and_publish_pictures_to_an_orphan_branch() {
    let Some(env) = env("review") else { return };
    let core = &env.core;
    let (f, cap) = open(core, "home", 1);
    let before = cap.settled(Duration::from_millis(150), Duration::from_secs(3)).unwrap();
    let n = cap.count();
    let rect = f.eval("(() => { const b = document.getElementById('add'); b.style.background = 'rgb(200, 0, 0)'; b.style.color = '#fff'; const r = b.getBoundingClientRect(); return [r.x, r.y, r.width, r.height]; })()").unwrap();
    assert!(cap.wait_after(n, Duration::from_secs(5)), "the edit painted");
    let after = cap.settled(Duration::from_millis(150), Duration::from_secs(3)).unwrap();
    let unrelated = Pair { name: "about@480x360".into(), before: Some(before.clone()), after: Some(before.clone()) };
    let pair = Pair { name: "home@480x360".into(), before: Some(before.clone()), after: Some(after.clone()) };
    let out = env.worktree.join("review");
    let r = report::build(&[pair, unrelated], &out, &Options::default()).unwrap();
    let e = &r.entries[0];
    eprintln!("{} {:?} {:.2}% boxes {:?}", e.name, e.status, e.percent, e.boxes);
    assert_eq!(r.changed().len(), 1);
    assert_eq!(e.boxes.len(), 1);
    let (x, y, w, h) = (rect[0].as_f64().unwrap(), rect[1].as_f64().unwrap(), rect[2].as_f64().unwrap(), rect[3].as_f64().unwrap());
    let b = e.boxes[0];
    assert!(f64::from(b.x) <= x + 4.0 && f64::from(b.y) <= y + 4.0 && f64::from(b.right()) >= x + w - 4.0 && f64::from(b.bottom()) >= y + h - 4.0, "box {b:?} covers the button {x},{y} {w}x{h}");
    assert!(e.percent > 0.1 && e.percent < 20.0);
    for name in [&e.before_file, &e.after_file, &e.diff_file, &e.side_by_side_file] {
        let p = out.join(name.as_ref().unwrap());
        let img = decode_png(&std::fs::read(&p).unwrap()).unwrap();
        assert!(img.width >= 480, "{}", p.display());
    }
    assert!(r.entries[1].before_file.is_none(), "unchanged screens write nothing");
    assert!(out.join("report.json").exists());
    let md = report::markdown(&r, &Default::default());
    eprintln!("{md}");
    assert!(md.contains("1 of 2 screens changed") && md.contains("home@480x360"));

    // Pictures on an orphan branch, pushed to a local bare repository standing in for GitHub.
    let repo = env.worktree.join("repo");
    let bare = env.worktree.join("remote.git");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |dir: &Path, args: &[&str]| {
        let o = std::process::Command::new("git").current_dir(dir).args(args).output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_owned()
    };
    git(&env.worktree, &["init", "-q", "--bare", bare.to_str().unwrap()]);
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "init"]);
    git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git(&repo, &["remote", "add", "gh", "git@github.com:povio/pyro.git"]);
    assert_eq!(Attach::Off, Attach::Off);
    let Attach::OrphanBranch { remote, branch } = Attach::orphan_branch() else { unreachable!() };
    let (commit, urls) = report::publish_images(&repo, &r, "pr-42", &remote, &branch, true).unwrap();
    assert!(urls.is_empty(), "a local remote has no GitHub URL");
    let tree = git(&bare, &["ls-tree", "-r", "--name-only", &branch]);
    eprintln!("on {branch}:\n{tree}");
    assert!(tree.contains("pr-42/home@480x360.diff.png") && tree.contains("pr-42/home@480x360.side-by-side.png"));
    assert_eq!(git(&bare, &["rev-parse", &branch]), commit);
    assert_eq!(git(&repo, &["rev-parse", "--abbrev-ref", "HEAD"]), "main", "the checked-out branch is untouched");
    assert_eq!(git(&repo, &["status", "--porcelain"]), "");
    // A second report on the same branch adds to it.
    let (second, _) = report::publish_images(&repo, &r, "pr-43", &remote, &branch, true).unwrap();
    assert_eq!(git(&bare, &["rev-list", "--count", &branch]), "2");
    assert_ne!(second, commit);
    // With a GitHub remote the pictures get links.
    let (_, urls) = report::publish_images(&repo, &r, "pr-44", "gh", &branch, false).unwrap();
    let u = &urls["home@480x360.side-by-side.png"];
    assert_eq!(u, "https://github.com/povio/pyro/blob/pyro-studio-review/pr-44/home@480x360.side-by-side.png?raw=true");
    let md = report::markdown(&r, &urls);
    assert!(md.contains(&format!("![home@480x360 before, after, diff]({u})")), "{md}");
    core.shutdown();
}
