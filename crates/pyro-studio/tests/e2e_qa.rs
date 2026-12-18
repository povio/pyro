//! Pyro E2E for QA end to end: a fixture app, plans in plain words compiled against its live
//! page, run on Pyro's Playwright drop-in (`bun test`) in two sizes, recorded per step, then a
//! renamed button: the run fails, the diagnosis names the new name, and the Update-test patch
//! makes the next run pass. Needs a built `pyro` (`cargo build --profile test-fast -p pyro`, or
//! `PYRO_BIN`) and `bun`; without them the test says so and passes.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pyro_studio::e2e::diagnose::CauseKind;
use pyro_studio::e2e::plan::{Plan, Start};
use pyro_studio::e2e::recording::StepStatus;
use pyro_studio::e2e::run::{PlanState, RunEvent};
use pyro_studio::e2e::spec::SyncState;
use pyro_studio::e2e::{E2eCore, E2eListener, RecordingRef, RunRequest, Scope};
use pyro_studio::engine::FrameSpec;
use pyro_studio::flows::record::PageIo;
use pyro_studio::review::capture::{decode_png, Capturer};
use pyro_studio::states::model::*;
use pyro_studio::states::server::find_pyro;
use pyro_studio::states::{Phase, StatesCore};

static RENAMED: AtomicBool = AtomicBool::new(false);
/// Documents of `/account` the fixture server served: a State that loads it costs one per replay.
static ACCOUNT_HITS: AtomicUsize = AtomicUsize::new(0);

const ACCOUNT: &str = r#"<!doctype html><meta charset=utf-8><title>Account</title><h1>Account</h1>
<form id=f><label>User <input id=user></label> <button type=submit>Sign in</button></form><p id=welcome></p>
<script>document.getElementById('f').addEventListener('submit',(e)=>{e.preventDefault();
fetch('/api/signin',{method:'POST',body:document.getElementById('user').value}).then(r=>r.json()).then(j=>{document.getElementById('welcome').textContent='Welcome '+j.name});});</script>"#;

fn page() -> String {
    let label = if RENAMED.load(Ordering::SeqCst) { "Create" } else { "Add" };
    format!(
        r#"<!doctype html><meta charset=utf-8><title>Pandas</title>
<style>body{{font:16px sans-serif;margin:16px;background:#fff;color:#111}}li{{padding:4px 8px;margin:2px;background:#cfc;list-style:none}}button{{padding:8px 16px;background:#ddd;border:0}}dialog{{padding:24px;background:#ffe}}</style>
<h1>Pandas</h1><ul id=list></ul>
<p><button id=add>{label}</button> <a href="/about">About</a></p>
<dialog id=dlg><form id=f><label>Name <input id=name></label> <button type=submit>Save</button></form></dialog>
<script>
fetch('/api/items').then(r=>r.json()).then(items=>{{document.getElementById('list').innerHTML=items.map(i=>'<li>'+i.name+'</li>').join('')}});
document.getElementById('add').addEventListener('click',()=>document.getElementById('dlg').showModal());
document.getElementById('f').addEventListener('submit',(e)=>{{e.preventDefault();const name=document.getElementById('name').value;
fetch('/api/items',{{method:'POST',body:name}}).then(()=>{{const li=document.createElement('li');li.textContent=name;document.getElementById('list').appendChild(li);document.getElementById('dlg').close();}});}});
</script>"#
    )
}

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
    } else if path.starts_with("/api/signin") {
        std::thread::sleep(Duration::from_millis(300));
        ("application/json", r#"{"name":"Bamboo"}"#.to_owned())
    } else if path.starts_with("/account") {
        ACCOUNT_HITS.fetch_add(1, Ordering::SeqCst);
        ("text/html; charset=utf-8", ACCOUNT.to_owned())
    } else if path.starts_with("/about") {
        ("text/html; charset=utf-8", ABOUT.to_owned())
    } else {
        ("text/html; charset=utf-8", page())
    };
    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
}

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git").current_dir(dir).args(["-c", "user.name=T", "-c", "user.email=t@e.x", "-c", "commit.gpgsign=false"]).args(args).output().unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_owned()
}

#[derive(Default)]
struct Events(Mutex<Vec<String>>);

impl E2eListener for Events {
    fn library_changed(&self) {
        self.0.lock().unwrap().push("library".into());
    }
    fn run_event(&self, e: RunEvent) {
        let s = match e {
            RunEvent::Started { .. } => "started".to_owned(),
            RunEvent::JobStarted { plan, size } => format!("job {plan} {size}"),
            RunEvent::StepDone { plan, n, passed, .. } => format!("step {plan} {n} {passed}"),
            RunEvent::JobFinished { result } => format!("done {} {} {}", result.plan, result.size, result.passed),
            RunEvent::Finished { .. } => "finished".to_owned(),
        };
        self.0.lock().unwrap().push(s);
    }
}

fn rref(run: &str, plan: &str, size: &str) -> RecordingRef {
    RecordingRef { run: run.into(), plan: plan.into(), size: size.into() }
}

#[test]
fn plain_words_to_recorded_runs_to_a_fixed_test() {
    let Ok(bin) = find_pyro() else {
        eprintln!("SKIPPED: no pyro binary (cargo build --profile test-fast -p pyro, or set PYRO_BIN)");
        return;
    };
    if pyro_studio::e2e::run::find_bun().is_err() {
        eprintln!("SKIPPED: bun is not installed");
        return;
    }
    RENAMED.store(false, Ordering::SeqCst);
    let origin = serve_app();
    let root = std::env::temp_dir().join(format!("pyro-e2e-it-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let wt = root.join("app");
    std::fs::create_dir_all(&wt).unwrap();
    git(&wt, &["init", "-q", "-b", "main"]);
    git(&wt, &["checkout", "-q", "-b", "feature/add-panda"]);
    std::fs::write(wt.join("app.html"), "<button id=add>Add</button>\n").unwrap();
    git(&wt, &["add", "app.html"]);
    git(&wt, &["commit", "-q", "-m", "The app"]);
    let head = git(&wt, &["rev-parse", "HEAD"]);

    // A State to start from (a fork profile built by a real `pyro serve --fork`).
    let states = StatesCore::new(&wt, Some(bin.clone()));
    states.set_app_url(Some(&format!("{origin}/")));
    let mut home = states.create("Home", None).unwrap();
    home.route = Some("/".into());
    home.environment.viewport = Some(Viewport { width: 480, height: 360 });
    states.update(home).unwrap();
    assert!(states.materialize(None).iter().all(|s| s.phase == Phase::Ready));

    let e2e = E2eCore::new(&wt, &root.join("data"), Some(bin));
    e2e.set_dev_url(Some(origin.clone()));
    let events = Arc::new(Events::default());
    e2e.set_listener(Some(events.clone()));

    // ── write a plan in plain words; compile it against the live page of the State ──
    let plan = e2e
        .create_plan(
            "Shop",
            "Add a panda",
            "Adds a panda through the dialog and checks the list.",
            Start::State { id: "home".into() },
            vec!["smoke".into()],
            vec!["See Red panda".into(), "Click Add".into(), "Fill Bamboo into Name".into(), "Click Save".into(), "See Bamboo".into()],
        )
        .unwrap();
    assert_eq!(plan.id, "shop/add-a-panda");
    assert!(e2e.steps(&plan.id).unwrap().iter().all(|s| s.unresolved), "without a page, every name is a guess");
    let cap = Capturer::new();
    let frame = states.open("home", FrameSpec { url: String::new(), width: 480, height: 360, scale: 1.0, mobile: false }, 1, 0.0, Box::new(cap.clone())).unwrap();
    assert!(cap.wait_after(0, Duration::from_secs(20)), "no pixels");
    let compiled = e2e.compile_plan(&plan.id, Some(&frame as &dyn PageIo)).unwrap();
    for c in &compiled {
        eprintln!("{:?} {:?} {:?}", c.status, c.lines, c.note);
    }
    assert!(compiled.iter().all(|c| c.status == pyro_studio::e2e::compile::CompileStatus::Resolved), "{compiled:?}");
    let views = e2e.steps(&plan.id).unwrap();
    assert!(views.iter().all(|s| !s.unresolved && s.state == SyncState::InSync));
    assert_eq!(views[1].code, ["await page.getByRole('button', { name: 'Add' }).click();"]);
    assert_eq!(views[2].code, ["await page.getByLabel('Name').fill('Bamboo');"]);
    frame.close();
    eprintln!("{}", e2e.spec_text(&plan.id).unwrap());

    // A second plan from a route, with an expected result and a URL check.
    e2e.create_plan("Shop", "Browse", "", Start::Route { route: "/".into(), profile: None }, vec![], vec!["See Red panda".into(), "Click the About link".into(), "The URL is /about".into()]).unwrap();
    let browse = e2e.plan("shop/browse").unwrap();
    assert_eq!(browse.steps.len(), 3);
    assert_eq!(e2e.list("browse", &[], None).len(), 1);
    assert_eq!(e2e.list("panda", &["smoke".into()], None).len(), 1);
    assert_eq!(e2e.folders(), ["shop"]);

    // ── run everything in two sizes, in parallel ──
    let req = RunRequest { scope: Scope::All, sizes: vec!["480x360".into(), "390x844@2".into()], target: None, concurrency: 4 };
    let t = std::time::Instant::now();
    let rec = e2e.run(&req).unwrap();
    eprintln!("run 1: {} jobs in {:?}", rec.results.len(), t.elapsed());
    for r in &rec.results {
        eprintln!("{} {} passed={} {:?}", r.plan, r.size, r.passed, r.error);
    }
    assert_eq!(rec.results.len(), 4);
    assert!(rec.results.iter().all(|r| r.passed && r.recorded), "{:?}", rec.results);
    // The stamp.
    let st = &rec.stamp;
    assert_eq!(st.branch, "feature/add-panda");
    assert_eq!(st.commit, head);
    assert!(!st.dirty, "tests/e2e and .pyro-studio do not make a run dirty");
    assert_eq!(st.target.url, origin);
    assert_eq!(st.sizes, ["480x360", "390x844@2"]);
    assert!(st.finished_ms.is_some() && !st.pyro_version.is_empty());
    let ev = events.0.lock().unwrap().clone();
    assert!(ev.iter().any(|e| e.starts_with("step shop/add-a-panda 3 true")) && ev.last().map(String::as_str) == Some("finished"), "{ev:?}");

    // The recording: one capture per step (start included), the API call on the timeline.
    let r = rref(&rec.stamp.id, "shop/add-a-panda", "480x360");
    {
        let start = &e2e.recorded_run(&r).unwrap().steps[0];
        eprintln!("set-up of the State before step 1 (the Start step): {} ms", start.duration_ms);
    }
    let film = e2e.filmstrip(&r).unwrap();
    assert_eq!(film.len(), 1 + plan.steps.len());
    assert!(film.iter().all(|f| f.status == StepStatus::Passed && f.capture_path.as_ref().is_some_and(|p| Path::new(p).is_file())));
    let png = decode_png(&std::fs::read(film[1].capture_path.as_ref().unwrap()).unwrap()).unwrap();
    assert_eq!((png.width, png.height), (480, 360));
    let big = e2e.filmstrip(&rref(&rec.stamp.id, "shop/add-a-panda", "390x844@2")).unwrap();
    let png2 = decode_png(&std::fs::read(big[1].capture_path.as_ref().unwrap()).unwrap()).unwrap();
    assert_eq!((png2.width, png2.height), (780, 1688), "captures are at device pixels");
    let tl = e2e.timeline(&r).unwrap();
    assert!(tl.network.iter().any(|n| n.url.ends_with("/api/items") && n.method == "GET" && n.status == Some(200)), "{:?}", tl.network);
    assert!(tl.network.iter().any(|n| n.url.ends_with("/api/items") && n.method == "POST" && n.step == 4), "the POST belongs to the Save step");
    let click = e2e.step(&r, 2).unwrap();
    assert!(click.record.bbox.as_ref().is_some_and(|b| b.width > 10.0), "{:?}", click.record);
    assert!(click.record.locator.as_deref().unwrap().contains("getByRole('button'"));
    let save = e2e.step(&r, 4).unwrap();
    assert!(save.network.iter().any(|n| n.method == "POST"));
    // Sizes and per-step bytes.
    let dir = e2e.runs()[0].stamp.id.clone();
    let rd = std::env::temp_dir();
    let _ = rd;
    let per = {
        let d = root.join("data/e2e");
        let found = walk_find(&d, &format!("shop__add-a-panda@480x360")).unwrap();
        pyro_studio::e2e::recording::bytes_per_step(&found)
    };
    eprintln!("bytes per step (png + snapshot + elements): {per:?}  run {dir}");

    // Replay from a snapshot: the step's snapshot opens without the app, and shows the list.
    let snap = save.snapshot_path.clone().unwrap();
    let html = std::fs::read_to_string(&snap).unwrap();
    assert!(html.contains("Red panda") && html.contains("data-pyro-snapshot") && !html.contains("<script"));
    let replay = root.join("replay.spec.ts");
    let wright = pyro_studio::e2e::run::find_wright(&wt).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| "@povio/pyro/test".into());
    std::fs::write(&replay, format!("import {{ test, expect }} from '{wright}';\ntest('replay', async ({{ page }}) => {{\n  await page.goto('file://{snap}');\n  await expect(page.getByText('Red panda')).toBeVisible();\n  await expect(page.getByRole('heading', {{ name: 'Pandas' }})).toBeVisible();\n}});\n")).unwrap();
    let out = Command::new(pyro_studio::e2e::run::find_bun().unwrap()).current_dir(&wt).env("PYRO_BIN", find_pyro().unwrap()).args(["test", replay.to_str().unwrap()]).output().unwrap();
    assert!(out.status.success(), "replay of the snapshot failed:\n{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));

    // Status after one passing run.
    let s = e2e.status("shop/add-a-panda");
    assert_eq!((s.state, s.runs, s.failures), (PlanState::Passing, 1, 0));

    // ── rename the button in the app: the next run fails, and the diagnosis says why ──
    RENAMED.store(true, Ordering::SeqCst);
    std::fs::write(wt.join("app.html"), "<button id=add>Create</button>\n").unwrap();
    git(&wt, &["commit", "-q", "-am", "Say Create on the button"]);
    let req1 = RunRequest { scope: Scope::Plan { id: "shop/add-a-panda".into() }, sizes: vec!["480x360".into(), "390x844@2".into()], target: None, concurrency: 2 };
    let bad = e2e.run(&req1).unwrap();
    assert!(bad.results.iter().all(|r| !r.passed && r.failed_step == Some(2)), "{:?}", bad.results);
    assert_eq!(bad.stamp.commit, git(&wt, &["rev-parse", "HEAD"]));
    assert_ne!(bad.stamp.commit, head);
    let fr = rref(&bad.stamp.id, "shop/add-a-panda", "480x360");
    let run_rec = e2e.recorded_run(&fr).unwrap();
    assert_eq!(run_rec.steps.last().unwrap().status, StepStatus::Failed);
    let d = e2e.diagnose(&fr).unwrap().expect("a failed run has a diagnosis");
    eprintln!("{}\n{}", d.summary, d.evidence.join("\n"));
    assert_eq!(d.kind, CauseKind::Renamed);
    assert_eq!(d.step, 2);
    assert!(d.summary.contains("\"Add\"") && d.summary.contains("\"Create\""), "{}", d.summary);
    let cg = d.commit.as_ref().expect("the commit lookup ran");
    assert!(cg.certain && cg.subject.as_deref() == Some("Say Create on the button"), "{cg:?}");
    assert!(d.summary.contains(&cg.sha.clone().unwrap()[..9]));
    let fix = d.update_test.clone().unwrap();
    assert_eq!(fix.new_sentence, "Click Create");
    assert_eq!(fix.new_code, ["await page.getByRole('button', { name: 'Create' }).click();"]);
    assert!(d.fix_app.as_ref().unwrap().text.contains("Click Add") && d.mark_flaky.is_some());
    assert_eq!(e2e.status("shop/add-a-panda").state, PlanState::Failing);

    // Update test: the plan sentence and the code change; the next run passes.
    e2e.apply_update_test(&fix).unwrap();
    let p = e2e.plan("shop/add-a-panda").unwrap();
    assert_eq!(p.steps[1].sentence, "Click Create");
    assert!(e2e.steps(&p.id).unwrap().iter().all(|s| s.state == SyncState::InSync));
    let good = e2e.run(&req1).unwrap();
    assert!(good.results.iter().all(|r| r.passed), "{:?}", good.results);
    assert_eq!(e2e.status("shop/add-a-panda").state, PlanState::Passing);
    assert!(e2e.diagnose(&rref(&good.stamp.id, "shop/add-a-panda", "480x360")).unwrap().is_none());

    // Mark flaky: a tag and a retry policy.
    e2e.mark_flaky("shop/add-a-panda", "the list loads late", 2).unwrap();
    let p = e2e.plan("shop/add-a-panda").unwrap();
    assert!(p.tags.contains(&"flaky".to_string()) && p.flaky.is_some());
    assert!(e2e.spec_text(&p.id).unwrap().contains("test.describe.configure({ retries: 2 });"));
    assert_eq!(e2e.status("shop/add-a-panda").state, PlanState::Flaky);
    let again = e2e.run(&req1).unwrap();
    assert!(again.results.iter().all(|r| r.passed), "a spec with a retry policy still runs: {:?}", again.results);

    // History: four runs; the run list is newest first and each is stamped.
    let runs = e2e.runs();
    assert_eq!(runs.len(), 4);
    assert_eq!(runs[0].stamp.id, again.stamp.id);
    states.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

fn walk_find(dir: &Path, name: &str) -> Option<PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n.to_string_lossy() == name) {
                return Some(p);
            }
            if let Some(f) = walk_find(&p, name) {
                return Some(f);
            }
        }
    }
    None
}

#[allow(dead_code)]
fn unused(_: Plan) {}

/// What a State's set-up costs a test today (the spec's `states[..].setup(page, context)`: mocks,
/// storage, a load, forms, a click, a dialog, all replayed per test), against forking the State's
/// profile, which has all of it done (a run with the States attached takes the fork, see
/// `a_plan_from_a_state_runs_from_a_fork_of_its_profile`); this prints both numbers.
#[test]
fn a_states_setup_per_test_against_a_fork_of_its_profile() {
    let Ok(bin) = find_pyro() else {
        eprintln!("SKIPPED: no pyro binary");
        return;
    };
    if pyro_studio::e2e::run::find_bun().is_err() {
        eprintln!("SKIPPED: bun is not installed");
        return;
    }
    RENAMED.store(false, Ordering::SeqCst);
    let origin = serve_app();
    let root = std::env::temp_dir().join(format!("pyro-e2e-setup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let wt = root.join("app");
    std::fs::create_dir_all(&wt).unwrap();
    git(&wt, &["init", "-q", "-b", "main"]);
    std::fs::write(wt.join("app.html"), "x\n").unwrap();
    git(&wt, &["add", "app.html"]);
    git(&wt, &["commit", "-q", "-m", "The app"]);

    let states = StatesCore::new(&wt, Some(bin.clone()));
    states.set_app_url(Some(&format!("{origin}/")));
    let mut busy = states.create("Busy", None).unwrap();
    busy.route = Some("/".into());
    busy.environment.viewport = Some(Viewport { width: 480, height: 360 });
    busy.network = vec![Mock {
        matcher: MockMatch { method: Some("GET".into()), url: "/api/items".into(), regex: false },
        respond: Some(Respond { status: Some(200), json: Some(serde_json::json!([{"name": "Bamboo"}, {"name": "Fig"}])), ..Respond::default() }),
        ..Mock::default()
    }];
    busy.storage.local_storage.insert("theme".into(), Some("dark".into()));
    busy.ui.dialogs = vec![DialogOpen { selector: "#dlg".into(), modal: true, open: true }];
    busy.ui.forms.insert("#name".into(), FormValue::Text("Bamboo".into()));
    states.update(busy).unwrap();
    assert!(states.materialize(None).iter().all(|s| s.phase == Phase::Ready));

    let e2e = E2eCore::new(&wt, &root.join("data"), Some(bin));
    e2e.set_dev_url(Some(origin.clone()));
    e2e.create_plan("Shop", "Busy start", "", Start::State { id: "busy".into() }, vec![], vec!["See Bamboo".into()]).unwrap();
    let mut setup_ms = Vec::new();
    for _ in 0..3 {
        let req = RunRequest { scope: Scope::All, sizes: vec!["480x360".into()], target: None, concurrency: 1 };
        let rec = e2e.run(&req).unwrap();
        let r = rref(&rec.stamp.id, "shop/busy-start", "480x360");
        setup_ms.push(e2e.recorded_run(&r).unwrap().steps[0].duration_ms);
    }
    // A fork of the profile: the time to the first pixels of a page that is in the State.
    let mut fork_ms = Vec::new();
    for i in 0..3 {
        let cap = Capturer::new();
        let t = std::time::Instant::now();
        let f = states.open("busy", FrameSpec { url: String::new(), width: 480, height: 360, scale: 1.0, mobile: false }, 10 + i, 0.0, Box::new(cap.clone())).unwrap();
        assert!(cap.wait_after(0, Duration::from_secs(20)), "no pixels");
        fork_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(f.eval("document.querySelector('#name').value").unwrap(), "Bamboo");
    }
    eprintln!("State set-up per test, replayed by the spec: {setup_ms:?} ms; a fork of the State's profile: {fork_ms:.1?} ms");
    states.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

// ───────────────────────────── a run from a fork of the State ─────────────────────────────

/// A State that signs in (a form, a click, a response the mock delays by 300 ms), and 20 plans
/// that start from it, run in two sizes: replayed by each test (no States attached to the run),
/// then from a fork of the State's profile (States attached). Counts the documents the fixture
/// server served, and measures the set-up of each test and the run.
#[test]
fn a_plan_from_a_state_runs_from_a_fork_of_its_profile() {
    let Ok(bin) = find_pyro() else {
        eprintln!("SKIPPED: no pyro binary");
        return;
    };
    if pyro_studio::e2e::run::find_bun().is_err() {
        eprintln!("SKIPPED: bun is not installed");
        return;
    }
    const PLANS: usize = 20;
    RENAMED.store(false, Ordering::SeqCst);
    let origin = serve_app();
    let root = std::env::temp_dir().join(format!("pyro-e2e-fork-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let wt = root.join("app");
    std::fs::create_dir_all(&wt).unwrap();
    git(&wt, &["init", "-q", "-b", "main"]);
    std::fs::write(wt.join("app.html"), "x\n").unwrap();
    git(&wt, &["add", "app.html"]);
    git(&wt, &["commit", "-q", "-m", "The app"]);

    let states = StatesCore::new(&wt, Some(bin.clone()));
    states.set_app_url(Some(&format!("{origin}/")));
    let mut signed = states.create("Signed in", None).unwrap();
    signed.route = Some("/account".into());
    signed.environment.viewport = Some(Viewport { width: 480, height: 360 });
    signed.network = vec![Mock {
        matcher: MockMatch { method: Some("POST".into()), url: "/api/signin".into(), regex: false },
        respond: Some(Respond { status: Some(200), json: Some(serde_json::json!({"name": "Bamboo"})), ..Respond::default() }),
        delay_ms: Some(300),
        ..Mock::default()
    }];
    signed.steps = vec![
        Step::Fill { target: Target { label: Some("User".into()), ..Target::default() }, value: "bamboo".into() },
        Step::Click { target: Target { role: Some("button".into()), name: Some("Sign in".into()), ..Target::default() } },
        Step::Wait { target: Some(Target { text: Some("Welcome Bamboo".into()), ..Target::default() }), ms: None },
    ];
    states.update(signed).unwrap();
    let built = states.materialize(None);
    assert!(built.iter().all(|s| s.phase == Phase::Ready), "{built:?}");
    assert_eq!(ACCOUNT_HITS.load(Ordering::SeqCst), 1, "the State's page loaded once, to build the profile");

    let e2e = E2eCore::new(&wt, &root.join("data"), Some(bin.clone()));
    e2e.set_dev_url(Some(origin.clone()));
    let cap = Capturer::new();
    let frame = states.open("signed-in", FrameSpec { url: String::new(), width: 480, height: 360, scale: 1.0, mobile: false }, 1, 0.0, Box::new(cap.clone())).unwrap();
    assert!(cap.wait_after(0, Duration::from_secs(20)), "no pixels");
    for i in 0..PLANS {
        let plan = e2e.create_plan("Shop", &format!("Account {i}"), "", Start::State { id: "signed-in".into() }, vec![], vec!["See Welcome Bamboo".into()]).unwrap();
        let compiled = e2e.compile_plan(&plan.id, Some(&frame as &dyn PageIo)).unwrap();
        assert!(compiled.iter().all(|c| c.status == pyro_studio::e2e::compile::CompileStatus::Resolved), "{compiled:?}");
    }
    frame.close();
    let spec = e2e.spec_text("shop/account-0").unwrap();
    assert!(spec.contains("await states['signed-in'].setup(page, context);") && !spec.contains("pyroProfile"), "the spec in the repository stays portable:\n{spec}");

    let req = RunRequest { scope: Scope::All, sizes: vec!["480x360".into(), "390x844@2".into()], target: None, concurrency: 4 };
    let work_of = |run: &str| walk_find(&root.join("data"), run).map(|d| d.join("work")).unwrap();
    let copy_of = |run: &str| std::fs::read_to_string(work_of(run).join(format!("{}.spec.ts", pyro_studio::e2e::recording::folder_name("shop/account-0", "480x360")))).unwrap();

    // Without the States: every test replays the set-up (and loads /account).
    let before = ACCOUNT_HITS.load(Ordering::SeqCst);
    let t = std::time::Instant::now();
    let replayed = e2e.run(&req).unwrap();
    let replayed_total = t.elapsed();
    let replayed_hits = ACCOUNT_HITS.load(Ordering::SeqCst) - before;
    assert_eq!(replayed.results.len(), PLANS * 2);
    assert!(replayed.results.iter().all(|r| r.passed), "{:?}", replayed.results.iter().filter(|r| !r.passed).collect::<Vec<_>>());
    assert!(replayed_hits >= PLANS * 2, "{replayed_hits} loads of /account for {} tests", PLANS * 2);
    assert!(copy_of(&replayed.stamp.id).contains("await states['signed-in'].setup(page, context);") && !copy_of(&replayed.stamp.id).contains("pyroProfile"));

    // With them: the same plans, from a fork of the State's profile. The server serves no /account at all.
    e2e.attach_states(states.clone());
    let before = ACCOUNT_HITS.load(Ordering::SeqCst);
    let t = std::time::Instant::now();
    let forked = e2e.run(&req).unwrap();
    let forked_total = t.elapsed();
    let forked_hits = ACCOUNT_HITS.load(Ordering::SeqCst) - before;
    assert_eq!(forked.results.len(), PLANS * 2);
    assert!(forked.results.iter().all(|r| r.passed && r.recorded), "{:?}", forked.results.iter().filter(|r| !r.passed).collect::<Vec<_>>());
    assert_eq!(forked_hits, 0, "the State's set-up is not replayed: the server never saw /account again");
    let copy = copy_of(&forked.stamp.id);
    assert!(copy.contains("pyroProfile") && !copy.contains("states['signed-in'].setup(page, context);\n"), "{copy}");
    assert_eq!(ACCOUNT_HITS.load(Ordering::SeqCst), 1 + replayed_hits, "one load of the State's page besides the replayed run's: the profile's");
    eprintln!("20 plans x 2 sizes: replayed {replayed_total:.1?} ({replayed_hits} loads of /account), from a fork {forked_total:.1?} ({forked_hits} loads)");

    // Another target than the States' app URL replays (the profiles hold the States' app).
    let other = RunRequest { target: Some(pyro_studio::e2e::run::RunTarget { kind: pyro_studio::e2e::run::TargetKind::Custom, url: format!("{origin}/?x") }), scope: Scope::Plan { id: "shop/account-0".into() }, sizes: vec!["480x360".into()], concurrency: 1 };
    let r = e2e.run(&other).unwrap();
    assert!(r.results.iter().all(|r| r.passed), "{:?}", r.results);
    assert!(!copy_of(&r.stamp.id).contains("pyroProfile"));

    // The set-up of each test, from the test's start to the page being in the State: 20 tests per size.
    pyro_studio::e2e::run::write_support_files(&wt, &pyro_studio::states::Store::open(&wt).all()).unwrap();
    let wright = pyro_studio::e2e::run::find_wright(&wt).expect("the drop-in");
    let fork = states.fork_start("signed-in").expect("the State is built");
    let spec = format!(
        "import {{ test as base, expect }} from {w:?};\nimport {{ states }} from {s:?};\n\
         const test = base.extend<{{ t0: number }}>({{ t0: [async ({{}}, use) => {{ await use(performance.now()); }}, {{ auto: true }}] }});\n\
         test.use({{ viewport: {{ width: Number(process.env.W), height: Number(process.env.H) }}, baseURL: process.env.APP_URL, ...(process.env.FORK ? {{ pyroProfile: Number(process.env.FORK) }} : {{}}) }});\n\
         const times: number[] = [];\n\
         for (let i = 0; i < {PLANS}; i++) test(`t${{i}}`, async ({{ page, context, t0 }}) => {{\n\
           if (!process.env.FORK) await states['signed-in'].setup(page, context);\n\
           times.push(performance.now() - t0);\n\
           await expect(page.getByText('Welcome Bamboo')).toBeVisible();\n\
         }});\n\
         test.afterAll(() => {{ console.log('SETUP_MS ' + JSON.stringify(times)); }});\n",
        w = wright.to_string_lossy(),
        s = wt.join(".pyro-studio/playwright/states").to_string_lossy(),
    );
    let measure = root.join("measure.spec.ts");
    std::fs::write(&measure, spec).unwrap();
    let bun = pyro_studio::e2e::run::find_bun().unwrap();
    let mut report = Vec::new();
    for (w, h) in [(480u32, 360u32), (390, 844)] {
        for forked in [false, true] {
            let mut cmd = Command::new(&bun);
            cmd.current_dir(&wt).args(["test", "--timeout", "60000"]).arg(&measure).env("W", w.to_string()).env("H", h.to_string()).env("APP_URL", &origin).env("PYRO_BIN", &bin);
            if forked {
                cmd.env("PYRO_WS", &fork.endpoint).env("FORK", fork.profile.to_string());
            }
            let o = cmd.output().unwrap();
            let text = String::from_utf8_lossy(&o.stdout).to_string() + &String::from_utf8_lossy(&o.stderr);
            assert!(o.status.success(), "{text}");
            let line = text.lines().find_map(|l| l.strip_prefix("SETUP_MS ")).unwrap_or_else(|| panic!("no timings in:\n{text}"));
            let mut ms: Vec<f64> = serde_json::from_str(line).unwrap();
            assert_eq!(ms.len(), PLANS);
            ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let (p50, mean) = (ms[ms.len() / 2], ms.iter().sum::<f64>() / ms.len() as f64);
            report.push(format!("{w}x{h} {}: set-up per test p50 {p50:.0} ms, mean {mean:.0} ms, max {:.0} ms", if forked { "fork  " } else { "replay" }, ms[ms.len() - 1]));
        }
    }
    eprintln!("State set-up per test (20 tests per size):\n{}", report.join("\n"));
    states.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}
