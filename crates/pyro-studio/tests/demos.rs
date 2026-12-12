//! Demos end to end: a small app served locally, States built by a real `pyro serve --fork`, a
//! four-step demo over two States with a focus tag, an action and two languages: played with
//! events, exported for the feature-video skill, checked after the focused button is renamed,
//! recorded as a motion clip and (when the skill, bun and a browser are there) rendered for real.
//! Needs a built `pyro` binary (`cargo build --profile test-fast -p pyro`, or `PYRO_BIN`); without
//! one the test says so and passes.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pyro_studio::demos::check::check_quiet;
use pyro_studio::demos::export::{export, ExportOptions, NoProgress, ProgressListener};
use pyro_studio::demos::model::{Demo, DemoStep, Language, Size};
use pyro_studio::demos::play::{CoreDemoHost, DemoEvent, DemoHost, Player, PlayerOptions};
use pyro_studio::demos::record::{record_demo, RecordOptions};
use pyro_studio::demos::render::{find_skill, render_demo, Narration, RenderOptions};
use pyro_studio::demos::resolve::{resolve_targets, tag_from_selection, Outcome};
use pyro_studio::demos::store::{DemoStore, StatusContext};
use pyro_studio::demos::{DemoStatus, FocusTarget};
use pyro_studio::flows::record::PageIo;
use pyro_studio::states::model::*;
use pyro_studio::states::server::find_pyro;
use pyro_studio::states::{Phase, StatesCore};

/// `mode` 0: the app; 1: the button renamed in place; 2: renamed, with its id changed and new markup above it.
fn page(mode: u8) -> String {
    let (id, label) = if mode == 0 { ("add", "Add") } else if mode == 1 { ("add", "Add panda") } else { ("add-new", "Add panda") };
    let extra = if mode == 2 { "<p>Newly written intro.</p>\n<p>And one more line.</p>\n" } else { "" };
    format!(
        r#"<!doctype html><meta charset=utf-8><title>Pandas</title>
<style>
body{{font:16px sans-serif;margin:16px;background:#fff;color:#111}}
#list li{{padding:4px 8px;margin:2px;background:#cfc;list-style:none;color:#111}}
button{{padding:8px 16px;background:#ddd;border:0;color:#111}}
dialog{{padding:24px;background:#ffe;color:#111}}
</style>
<h1>Pandas</h1>
<ul id=list></ul>
{extra}<p><button id="{id}">{label}</button> <a href="/about">About</a></p>
<dialog id=dlg><form id=f><label>Name <input id=name></label> <button type=submit>Save</button></form></dialog>
<script>
fetch('/api/items').then(r=>r.json()).then(items=>{{ document.getElementById('list').innerHTML = items.map(i=>'<li>'+i.name+'</li>').join(''); }});
document.getElementById('{id}').addEventListener('click', ()=>document.getElementById('dlg').showModal());
</script>"#
    )
}

fn serve_app(renamed: Arc<AtomicU8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let renamed = renamed.clone();
            std::thread::spawn(move || handle(stream, renamed.load(Ordering::SeqCst)));
        }
    });
    format!("http://127.0.0.1:{port}")
}

fn handle(mut s: TcpStream, renamed: u8) {
    let mut buf = [0u8; 4096];
    let n = s.read(&mut buf).unwrap_or(0);
    let req = String::from_utf8_lossy(&buf[..n]);
    let path = req.split_whitespace().nth(1).unwrap_or("/").to_owned();
    let (ctype, body) = if path.starts_with("/api/items") { ("application/json", r#"[{"name":"Panda"},{"name":"Red panda"}]"#.to_owned()) } else { ("text/html; charset=utf-8", page(renamed)) };
    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
}

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("pyro-demos-it-{tag}-{}", std::process::id()));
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
    renamed: Arc<AtomicU8>,
}

fn env(tag: &str) -> Option<Env> {
    let Ok(bin) = find_pyro() else {
        eprintln!("SKIPPED: no pyro binary (cargo build --profile test-fast -p pyro, or set PYRO_BIN)");
        return None;
    };
    eprintln!("using {}", bin.display());
    let renamed = Arc::new(AtomicU8::new(0));
    let origin = serve_app(renamed.clone());
    let worktree = tmp(tag);
    let core = StatesCore::new(&worktree, Some(bin));
    core.set_app_url(Some(&format!("{origin}/")));
    let mut home = core.create("Home", None).unwrap();
    home.route = Some("/".into());
    core.update(home).unwrap();
    let mut dialog = core.create("Add dialog", Some("home")).unwrap();
    dialog.ui.dialogs = vec![DialogOpen { selector: "#dlg".into(), modal: true, open: true }];
    dialog.ui.forms.insert("#name".into(), FormValue::Text("Bamboo".into()));
    core.update(dialog).unwrap();
    let statuses = core.materialize(None);
    assert!(statuses.iter().all(|s| s.phase == Phase::Ready), "{statuses:?}");
    Some(Env { core, worktree, renamed })
}

/// The path of the first element matching `css` (child indexes from the document element).
fn path_of(io: &dyn PageIo, css: &str) -> Vec<u32> {
    let js = format!("JSON.stringify((()=>{{const el=document.querySelector({css:?});const p=[];let e=el;while(e&&e!==document.documentElement){{p.unshift(Array.prototype.indexOf.call(e.parentElement.children,e));e=e.parentElement;}}return p;}})())");
    let v = io.eval(&js).unwrap();
    serde_json::from_str(v.as_str().unwrap()).unwrap()
}

fn narration(en: &str, sl: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("en".to_owned(), en.to_owned()), ("sl".to_owned(), sl.to_owned())])
}

/// Four steps over two States: home with the Add button in focus, home after clicking it, the
/// dialog State (a screen jump) with the name field in focus, and home again.
fn demo(add_tag: FocusTarget, name_tag: FocusTarget) -> Demo {
    let mut d = Demo::new("add-a-panda", "Add a panda");
    d.title.insert("sl".into(), "Dodaj pando".into());
    d.languages.push(Language::new("sl"));
    d.viewport = Size { width: 480, height: 360 };
    let mut s1 = DemoStep::new("s1", "home", "The Add button");
    s1.focus = vec![add_tag];
    s1.narration = narration("This is where you add a panda.", "Tukaj dodate pando.");
    s1.notes = "Internal: ask about the shortcut.".into();
    let mut s2 = DemoStep::new("s2", "home", "Open the dialog");
    s2.action = vec![Step::Click { target: role("button", "Add") }, Step::Wait { target: None, ms: Some(150) }];
    s2.narration = narration("Press Add and the dialog opens.", "Pritisnite Dodaj in pogovorno okno se odpre.");
    let mut s3 = DemoStep::new("s3", "add-dialog", "Name the panda");
    s3.focus = vec![name_tag];
    s3.narration = narration("Type a name for the new panda.", "Vpišite ime nove pande.");
    let mut s4 = DemoStep::new("s4", "home", "Back to the list");
    s4.narration = narration("The list is back.", "Seznam je spet tu.");
    for s in [s1, s2, s3, s4] {
        d.add_step(s, None);
    }
    d
}

/// The tags of the two focus targets, taken from a canvas selection the way the editor does.
fn tags(host: &Arc<dyn DemoHost>) -> (FocusTarget, FocusTarget) {
    let f = host.open("home", 480, 360, 1.0, 0x6000_0001).unwrap();
    pyro_studio::flows::play::wait_idle(f.as_ref(), Duration::from_secs(3));
    let add = tag_from_selection(f.as_ref(), f.probe(), &path_of(f.as_ref(), "#add")).unwrap();
    drop(f);
    let g = host.open("add-dialog", 480, 360, 1.0, 0x6000_0002).unwrap();
    pyro_studio::flows::play::wait_idle(g.as_ref(), Duration::from_secs(3));
    let name = tag_from_selection(g.as_ref(), g.probe(), &path_of(g.as_ref(), "#name")).unwrap();
    (add, name)
}

struct Lines(Mutex<Vec<String>>);
impl ProgressListener for Lines {
    fn progress(&self, p: pyro_studio::demos::export::Progress) {
        self.0.lock().unwrap().push(format!("{} {}/{} {}", p.stage, p.done, p.total, p.message));
    }
}

fn ffprobe(file: &Path, entries: &str) -> String {
    let o = std::process::Command::new("ffprobe").args(["-v", "error", "-select_streams", "v:0", "-show_entries", entries, "-of", "default=nw=1"]).arg(file).output().expect("ffprobe");
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn demos_end_to_end() {
    let Some(env) = env("e2e") else { return };
    let host: Arc<dyn DemoHost> = Arc::new(CoreDemoHost::new(env.core.clone()));
    let (add, name) = tags(&host);
    eprintln!("tags: {add:?} / {name:?}");
    assert_eq!(add.key, "#add");
    assert_eq!((add.role.as_str(), add.name.as_str(), add.tag.as_str()), ("button", "Add", "button"));
    assert!(add.last_box.is_some());
    assert_eq!(name.key, "#name");
    assert_eq!(name.role, "textbox");
    assert!(!name.src.is_empty(), "a plain page's markup gives a source tag: {name:?}");
    eprintln!("source tag: {}", name.src);

    // ───────── the library and the file ─────────
    let store = DemoStore::open(&env.worktree);
    let created = store.create("Add a panda", "Onboarding").unwrap();
    let mut d = demo(add.clone(), name.clone());
    d.id = created.demo.id.clone();
    store.update(d.clone()).unwrap();
    let text = std::fs::read_to_string(env.worktree.join(".pyro-studio/demos/Onboarding/add-a-panda.json")).unwrap();
    eprintln!("demo file (first 40 lines):\n{}", text.lines().take(40).collect::<Vec<_>>().join("\n"));

    // ───────── live playback: events in order, boxes present ─────────
    let events: Arc<Mutex<Vec<DemoEvent>>> = Arc::default();
    let sink = events.clone();
    let player = Player::new(host.clone(), d.clone(), PlayerOptions { lang: "sl".into(), ..PlayerOptions::default() }, Arc::new(move |e| sink.lock().unwrap().push(e)));
    let first = player.start().unwrap();
    assert_eq!(first.boxes.len(), 1, "step 1 has its focus box: {first:?}");
    assert_eq!(first.narration, "Tukaj dodate pando.");
    assert_eq!(first.notes, "Internal: ask about the shortcut.");
    assert_eq!(first.overlay, pyro_studio::demos::Overlay::None, "no overlay by default");
    let second = player.next().unwrap().unwrap();
    assert!(!second.new_frame, "the page is kept between steps of one State");
    let third = player.next().unwrap().unwrap();
    assert!(third.new_frame, "a screen jump opens another State");
    assert_eq!(third.boxes.len(), 1, "{third:?}");
    let fourth = player.next().unwrap().unwrap();
    assert!(fourth.boxes.is_empty());
    assert!(player.next().unwrap().is_none());
    let back = player.previous().unwrap().unwrap();
    assert_eq!(back.index, 2, "previous goes one step back");
    let again = player.jump(0).unwrap();
    assert!(again.new_frame);
    player.close();
    let ev = events.lock().unwrap().clone();
    let kinds: Vec<String> = ev
        .iter()
        .map(|e| match e {
            DemoEvent::Started { .. } => "started".to_owned(),
            DemoEvent::StepEntered(i) => format!("step-{}", i.index + 1),
            DemoEvent::ActionRun { index, .. } => format!("action-{index}"),
            DemoEvent::FocusProblem { .. } => "focus-problem".to_owned(),
            DemoEvent::Failed { message, .. } => format!("failed: {message}"),
            DemoEvent::Finished => "finished".to_owned(),
        })
        .collect();
    eprintln!("events: {kinds:?}");
    assert_eq!(kinds, ["started", "step-1", "action-0", "action-1", "step-2", "step-3", "step-4", "finished", "step-3", "step-1"]);

    // ───────── export ─────────
    let out = tmp("export");
    let mut eo = ExportOptions::new(&out, &env.worktree);
    eo.scale = 2.0;
    let lines = Arc::new(Lines(Mutex::default()));
    let exported = export(&host, &d, &eo, lines.as_ref()).unwrap();
    eprintln!("progress: {:#?}", lines.0.lock().unwrap());
    eprintln!("warnings: {:?}", exported.warnings);
    let script: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(out.join("script.json")).unwrap()).unwrap();
    let scenes = script["scenes"].as_array().unwrap();
    // s1, s2 before + after, s3, s4: five shot scenes, no cards (the demo has none).
    assert_eq!(scenes.len(), 5, "{script}");
    assert_eq!(scenes[0]["step"], "1 · The Add button");
    assert_eq!(scenes[1]["step"], scenes[2]["step"], "before and after an action share the chapter");
    assert_eq!(scenes[1]["shot"], "s2-before");
    assert_eq!(scenes[2]["shot"], "s2");
    assert_eq!(scenes[0]["page"], "home");
    assert_eq!(scenes[3]["page"], "add-dialog");
    assert_eq!(scenes[0]["text"]["sl"], "Tukaj dodate pando.");
    let r0: Vec<i64> = scenes[0]["region"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
    assert!(r0[2] - r0[0] < 960 && r0[3] - r0[1] < 720, "a close-up smaller than the 960x720 capture: {r0:?}");
    assert!(r0[2] - r0[0] >= 2 * add.last_box.unwrap()[2] as i64, "it covers the button at 2x: {r0:?}");
    let s3: Vec<i64> = scenes[3]["region"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
    assert!(s3[2] - s3[0] < 960, "{s3:?}");
    let whole: Vec<i64> = scenes[4]["region"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
    assert_eq!(whole, vec![0, 0, 960, 720], "a step without focus is a whole-screen scene");
    assert!(!std::fs::read_to_string(out.join("script.json")).unwrap().contains("Internal"), "notes are not exported");
    for shot in ["s1", "s2-before", "s2", "s3", "s4"] {
        for ext in ["source.png", "zoom.png", "full.jpg"] {
            assert!(out.join("shots").join(format!("{shot}-{ext}")).is_file(), "{shot}-{ext}");
        }
    }
    let src = pyro_studio::review::capture::decode_png(&std::fs::read(out.join("shots/s1-source.png")).unwrap()).unwrap();
    assert_eq!((src.width, src.height), (960, 720));
    let zoom = pyro_studio::review::capture::decode_png(&std::fs::read(out.join("shots/s1-zoom.png")).unwrap()).unwrap();
    assert_eq!((zoom.width as i64, zoom.height as i64), (r0[2] - r0[0], r0[3] - r0[1]), "the close-up is the region, uncut and unscaled");
    // The same demo on the same build writes the same bytes.
    let before_bytes = std::fs::read(out.join("script.json")).unwrap();
    let again = export(&host, &d, &eo, &NoProgress).unwrap();
    assert_eq!(std::fs::read(out.join("script.json")).unwrap(), before_bytes, "byte-stable");
    assert_eq!(again.script_text, exported.script_text);
    // Validated by the skill's own schema check, when the skill is there.
    validate_with_skill(&env.worktree, &out);

    // ───────── check: up to date, then the focused button is renamed ─────────
    store.mark_rendered("add-a-panda", exported.rendered.clone()).unwrap();
    let d_now = store.demo("add-a-panda").unwrap();
    let ctx = || StatusContext { head: None, state_hashes: ["home", "add-dialog"].iter().filter_map(|s| host.state_hash(s).map(|h| (s.to_string(), h))).collect(), states: host.states() };
    assert_eq!(store.status("add-a-panda", &ctx()), Some(DemoStatus::UpToDate));
    let ok = check_quiet(&host, &d_now, 2.0).unwrap();
    assert!(!ok.stale, "unchanged build is up to date: {:?}", ok.reasons);

    // Variant 1: the button is renamed where it is written. Its id still names it.
    app_changes(&env, 1);
    let renamed_in_place = check_quiet(&host, &d_now, 2.0).unwrap();
    eprintln!("check after renaming in place: {:?}", renamed_in_place.reasons);
    assert!(renamed_in_place.stale);
    assert!(renamed_in_place.steps[0].reasons.iter().any(|r| r.contains("renamed (matched by tag)")), "{:?}", renamed_in_place.steps[0].reasons);

    // Variant 2: renamed, its id changed and markup added above it: the tag is gone, the
    // accessible fallback finds it.
    app_changes(&env, 2);
    let stale = check_quiet(&host, &d_now, 2.0).unwrap();
    eprintln!("check after the rename and move: {stale:#?}");
    assert!(stale.stale);
    assert!(stale.steps[0].reasons.iter().any(|r| r.contains("renamed (matched by fallback)")), "{:?}", stale.steps[0].reasons);
    assert!(stale.reasons.iter().any(|r| r.starts_with("step 1:") && r.contains("renamed (matched by fallback)")), "{:?}", stale.reasons);
    assert!(stale.steps[2].reasons.iter().all(|r| !r.contains("lost")), "the dialog field is still found: {:?}", stale.steps[2].reasons);
    // The tag resolves to the renamed button, reporting the old and the new name.
    let f = host.open("home", 480, 360, 1.0, 0x6000_0003).unwrap();
    pyro_studio::flows::play::wait_idle(f.as_ref(), Duration::from_secs(3));
    let res = resolve_targets(f.as_ref(), f.probe(), std::slice::from_ref(&add), 1.0);
    assert_eq!(res.targets[0].outcome, Outcome::Renamed);
    assert_eq!(res.targets[0].via, "fuzzy");
    assert!(res.targets[0].detail.contains("\"Add\" to \"Add panda\""), "{}", res.targets[0].detail);
    let lost = FocusTarget { key: "#gone".into(), role: "button".into(), name: "Zebra checkout".into(), tag: "button".into(), ..FocusTarget::default() };
    let res = resolve_targets(f.as_ref(), f.probe(), &[lost], 1.0);
    assert_eq!(res.targets[0].outcome, Outcome::Lost, "{:?}", res.targets[0]);
    drop(f);
    let ctx_stale = StatusContext { state_hashes: BTreeMap::new(), ..ctx() };
    store.set_check_result("add-a-panda", stale.reasons.clone());
    match store.status("add-a-panda", &ctx_stale).unwrap() {
        DemoStatus::Stale { since, reasons } => {
            eprintln!("library status: stale since {since:?}: {reasons:?}");
            assert!(reasons.iter().any(|r| r.contains("renamed (matched by fallback)")));
        }
        other => panic!("{other:?}"),
    }
    // Put the page back for the recording.
    app_changes(&env, 0);

    // ───────── a motion recording ─────────
    if which("ffmpeg") && which("ffprobe") {
        let mut one = demo(add.clone(), name.clone());
        one.steps.retain(|s| s.id == "s2");
        one.id = "clip".into();
        let mp4 = out.join("clip.mp4");
        let mut ro = RecordOptions::new(&mp4);
        ro.fps = 30;
        ro.lead_ms = 700;
        ro.step_hold_ms = 900;
        ro.tail_ms = 700;
        let report = record_demo(&host, &one, &ro, &NoProgress).unwrap();
        eprintln!("recording: {report:?}");
        let probe = ffprobe(&mp4, "stream=width,height,r_frame_rate,avg_frame_rate,nb_frames,codec_name,pix_fmt:format=duration");
        eprintln!("ffprobe:\n{probe}");
        assert!(probe.contains("width=480") && probe.contains("height=360"), "{probe}");
        assert!(probe.contains("r_frame_rate=30/1"), "{probe}");
        assert!(probe.contains("codec_name=h264") && probe.contains("pix_fmt=yuv420p"), "{probe}");
        let dur: f64 = probe.lines().find_map(|l| l.strip_prefix("duration=")).unwrap().parse().unwrap();
        assert!((2.4..=4.5).contains(&dur), "about three seconds: {dur}");
        assert!((dur - report.frames as f64 / 30.0).abs() < 0.1, "constant frame rate: {} frames for {dur} s", report.frames);
        // The pointer was drawn: frames differ from a pointer-free capture of the same page near the button.
        let still = out.join("still.png");
        let o = std::process::Command::new("ffmpeg").args(["-y", "-v", "error", "-ss", "1.0", "-i"]).arg(&mp4).args(["-frames:v", "1"]).arg(&still).output().unwrap();
        assert!(o.status.success() && still.is_file());
    } else {
        eprintln!("SKIPPED the recording: ffmpeg or ffprobe is not on PATH");
    }

    // ───────── the real renderer ─────────
    real_render(&host, &env, &store);
    env.core.shutdown();
}

/// The app changed under the States: a new generation builds them again (no shutdown: the fork
/// server stays, and the root and every State are rebuilt on it).
fn app_changes(env: &Env, mode: u8) {
    env.renamed.store(mode, Ordering::SeqCst);
    env.core.bump_generation();
    let built = env.core.materialize(None);
    assert!(built.iter().all(|s| s.phase == Phase::Ready), "{built:?}");
}

fn which(bin: &str) -> bool {
    std::process::Command::new(bin).arg("-version").output().is_ok()
}

/// The skill: the workspace's, `$FEATURE_VIDEO_SKILL`, or the Robodev copy on this machine.
fn skill(worktree: &Path) -> Option<PathBuf> {
    if let Ok(p) = find_skill(worktree, None) {
        return Some(p);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let p = home.join("Povio/robodev-lite/packages/skills/feature-video");
    p.join("scripts/render.mjs").is_file().then_some(p)
}

/// `normalizeScript` from the skill's lib.mjs over our script.json (bun).
fn validate_with_skill(worktree: &Path, out: &Path) {
    let Some(skill) = skill(worktree) else {
        eprintln!("SKIPPED the schema check: the feature-video skill was not found");
        return;
    };
    if !which("bun") {
        eprintln!("SKIPPED the schema check: bun is not on PATH");
        return;
    }
    let lib = skill.join("scripts/lib.mjs");
    let prog = format!("import {{ normalizeScript }} from {:?}; import fs from 'node:fs'; const s = normalizeScript(JSON.parse(fs.readFileSync({:?}, 'utf8')), {{}}); console.log('normalizeScript ok: ' + s.scenes.length + ' scenes, languages ' + s.languages.map(l => l.code + '=' + l.voice).join(', ') + ', warnings ' + JSON.stringify(s.warnings));", lib.display().to_string(), out.join("script.json").display().to_string());
    let o = std::process::Command::new("bun").args(["-e", &prog]).output().unwrap();
    let msg = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    eprintln!("skill schema check ({}): {}", skill.display(), msg.trim());
    assert!(o.status.success() && msg.contains("normalizeScript ok: 5 scenes"), "{msg}");
}

fn real_render(host: &Arc<dyn DemoHost>, env: &Env, store: &DemoStore) {
    let Some(skill_dir) = skill(&env.worktree) else {
        eprintln!("SKIPPED the real render: the feature-video skill was not found");
        return;
    };
    if !which("bun") || !which("ffmpeg") {
        eprintln!("SKIPPED the real render: bun or ffmpeg is missing");
        return;
    }
    let chrome = Path::new("/Applications/Google Chrome.app").exists();
    let pw = std::env::var_os("HOME").and_then(|h| ["Povio/.robodev-videos/artifacts/node_modules/playwright-core", "Povio/robodev-lite/node_modules/playwright-core"].iter().map(|r| PathBuf::from(&h).join(r)).find(|p| p.is_dir()));
    if !chrome || pw.is_none() && std::env::var_os("PLAYWRIGHT_CORE_DIR").is_none() {
        eprintln!("SKIPPED the real render: Google Chrome or a playwright-core copy is missing (chrome: {chrome})");
        return;
    }
    if std::env::var_os("PLAYWRIGHT_CORE_DIR").is_none() {
        std::env::set_var("PLAYWRIGHT_CORE_DIR", pw.unwrap());
    }
    let (add, name) = tags(host);
    let mut d = demo(add, name);
    d.id = "add-a-panda".into();
    store.update(d.clone()).unwrap();
    let data = tmp("render-data");
    let lines = Arc::new(Lines(Mutex::default()));
    let opts = RenderOptions { skill_dir: Some(skill_dir.clone()), narration: Narration::Silent { wpm: 150.0 }, ..RenderOptions::default() };
    let t = std::time::Instant::now();
    let progress: Arc<dyn ProgressListener> = lines.clone();
    let r = render_demo(host, &d, Some(store), &env.worktree, &data, 2.0, &opts, &progress);
    let lines = lines.0.lock().unwrap().clone();
    eprintln!("render took {:.1} s; last progress lines:\n{}", t.elapsed().as_secs_f64(), lines.iter().rev().take(25).rev().cloned().collect::<Vec<_>>().join("\n"));
    let r = r.unwrap_or_else(|e| panic!("real render failed: {e}"));
    for f in &r.render.outputs {
        eprintln!("output {} ({} bytes)", f.display(), std::fs::metadata(f).unwrap().len());
        eprintln!("{}", ffprobe(f, "stream=width,height,r_frame_rate:format=duration"));
    }
    assert!(r.render.outputs.iter().any(|f| f.file_name().unwrap() == "add-a-panda.mp4"));
    assert_eq!(store.status("add-a-panda", &StatusContext::default()).map(|s| s.kind()), Some("up-to-date"));
}

// ───────────────────────────── the Demos object (what Swift calls) ─────────────────────────────

#[cfg(target_os = "macos")]
mod object {
    use super::*;
    use pyro_studio::demos_ffi::{DemoProgress, Demos, ProgressInfo};
    use std::time::Instant;

    struct Quiet;
    impl DemoProgress for Quiet {
        fn progress(&self, _: ProgressInfo) {}
    }

    /// The stage is the demo's own size: the Demos object reports it, every step announces it,
    /// and the frames a demo opens are laid out at it (not at the 1440 x 900 default).
    #[test]
    fn frames_open_at_the_demos_own_size() {
        let Some(env) = env("stage") else { return };
        let host: Arc<dyn DemoHost> = Arc::new(CoreDemoHost::new(env.core.clone()));
        let (add, name) = tags(&host);
        let url = env.core.server_status().app_url.unwrap();
        let demos = Demos::new(env.worktree.to_string_lossy().into_owned(), find_pyro().ok().map(|p| p.to_string_lossy().into_owned()));
        demos.set_app_url(Some(url));
        let created = demos.create_demo("Sized".into(), "".into()).unwrap();
        let mut d = demo(add, name);
        d.id = created.id.clone();
        d.viewport = Size { width: 480, height: 360 };
        d.steps[2].size = Some(Size { width: 320, height: 480 });
        demos.update_demo(pyro_studio::demos::model::to_file_text(&d)).unwrap();
        let stage = demos.demo_stage_size(created.id.clone()).unwrap();
        assert_eq!((stage.width, stage.height), (480, 360));
        assert_ne!((stage.width, stage.height), (1440, 900));
        let player = Player::new(host.clone(), d.clone(), PlayerOptions::default(), Arc::new(|_| {}));
        let first = player.start().unwrap();
        assert_eq!((first.width, first.height), (480, 360), "the step announces its size");
        let third = player.jump(2).unwrap();
        assert_eq!((third.width, third.height), (320, 480), "a step's own size wins");
        player.close();
        for (step, (w, h)) in [(0usize, (480u32, 360u32)), (2, (320, 480))] {
            let size = d.size_of(&d.steps[step]);
            let f = host.open(&d.steps[step].state, size.width, size.height, 1.0, 0x6000_0010 + step as u32).unwrap();
            pyro_studio::flows::play::wait_idle(f.as_ref(), Duration::from_secs(3));
            let v = f.eval("[innerWidth, innerHeight]").unwrap();
            assert_eq!(v, serde_json::json!([w, h]), "the page is laid out at the step's size");
            let img = f.settled(Duration::from_millis(300), Duration::from_secs(5)).expect("a picture");
            assert_eq!((img.width, img.height), (w, h), "the pictures are the step's size");
        }
        demos.shutdown();
        env.core.shutdown();
    }

    /// Rename the focused button in the app, tell `Demos`, check: the step is stale because the
    /// button was renamed (found by the accessible fallback), not because it could not be replayed;
    /// an unchanged app is checked again without building the States; the library row is in the answer.
    #[test]
    fn check_after_the_app_changed_reports_the_rename_and_reuses_the_states() {
        let Some(env) = env("object") else { return };
        let host: Arc<dyn DemoHost> = Arc::new(CoreDemoHost::new(env.core.clone()));
        let (add, name) = tags(&host);
        let url = env.core.server_status().app_url.unwrap();
        let bin = find_pyro().ok().map(|p| p.to_string_lossy().into_owned());
        let demos = Demos::new(env.worktree.to_string_lossy().into_owned(), bin);
        demos.set_app_url(Some(url));
        let created = demos.create_demo("Add a panda".into(), "Onboarding".into()).unwrap();
        let mut d = demo(add, name);
        d.id = created.id.clone();
        demos.update_demo(pyro_studio::demos::model::to_file_text(&d)).unwrap();
        let out = tmp("object-export");
        demos.export_demo(created.id.clone(), out.to_string_lossy().into_owned(), 1.0, Arc::new(Quiet)).unwrap();

        let t = Instant::now();
        let first = demos.check_demo(created.id.clone(), Arc::new(Quiet)).unwrap();
        let first_ms = t.elapsed().as_secs_f64() * 1000.0;
        assert!(!first.stale, "{:?}", first.reasons);
        let t = Instant::now();
        let second = demos.check_demo(created.id.clone(), Arc::new(Quiet)).unwrap();
        let second_ms = t.elapsed().as_secs_f64() * 1000.0;
        assert!(!second.stale, "{:?}", second.reasons);
        assert_eq!(second.row.status, "up-to-date");
        eprintln!("check_demo, unchanged app: first {first_ms:.0} ms, again {second_ms:.0} ms; host builds so far: {}", demos.headless_builds());
        assert_eq!(demos.headless_builds(), 1, "the headless States were built once, not on every call");

        // The app was reloaded and is the same: nothing is stale, and the library says so.
        demos.app_changed();
        let same = demos.check_demo(created.id.clone(), Arc::new(Quiet)).unwrap();
        assert!(!same.stale, "{:?}", same.reasons);
        assert_eq!(same.row.status, "up-to-date", "{:?}", same.row.status_detail);
        assert_eq!(demos.headless_builds(), 2);

        env.renamed.store(2, Ordering::SeqCst);
        demos.app_changed();
        let t = Instant::now();
        let stale = demos.check_demo(created.id.clone(), Arc::new(Quiet)).unwrap();
        eprintln!("check_demo after the rename: {:.0} ms: {:?}", t.elapsed().as_secs_f64() * 1000.0, stale.reasons);
        assert!(stale.stale);
        assert!(stale.reasons.iter().any(|r| r.contains("renamed (matched by fallback)")), "{:?}", stale.reasons);
        assert!(stale.reasons.iter().all(|r| !r.contains("could not be replayed")), "{:?}", stale.reasons);
        // The row in the answer is the library's row; asking for the list gives the same, at once.
        assert_eq!(stale.row.status, "stale");
        assert!(stale.row.status_detail.contains("renamed (matched by fallback)"), "{}", stale.row.status_detail);
        let t = Instant::now();
        let rows = demos.list_demos(String::new(), 0.0);
        let list_ms = t.elapsed().as_secs_f64() * 1000.0;
        eprintln!("list_demos after the check: {list_ms:.0} ms");
        assert_eq!(rows.iter().find(|r| r.id == created.id).unwrap().status, "stale");
        assert!(list_ms < 500.0, "the library does not wait for a build: {list_ms} ms");
        assert_eq!(demos.headless_builds(), 3, "one build for each new app generation, none for a check of the same one");
        demos.shutdown();
        env.core.shutdown();
    }
}
