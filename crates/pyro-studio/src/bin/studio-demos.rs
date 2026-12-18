//! Demos without the app, for CI: `studio-demos <check|export|render|list> --repo DIR --app-url URL`.
//!
//! * `list`: the library, with status and length.
//! * `check`: replays every demo (or `--demo ID`) against the build at `--app-url` and compares it
//!   with its last render; prints why a demo is stale; exits 1 when any is (so CI can fail or
//!   re-render).
//! * `export`: writes each demo's `script.json` and captures under `--out` (default
//!   `<repo>/.pyro-studio/demos-out/<id>`), and stores the fingerprint in the demo file.
//! * `render`: `export`, then the feature-video skill's `render.mjs`; `--stale` renders only the
//!   stale demos; `--silent` uses a quiet narration track instead of edge-tts (no network);
//!   `--skill DIR` names the skill; MP4s land in `--out/<id>/work`.
//!
//! Common: `--pyro PATH` (else `PYRO_BIN` or the pyro next to this binary), `--scale N` (device
//! scale for captures, default 3; `check` uses the scale of the last render), `--width/--height`
//! are the demo's own. Nothing is uploaded anywhere.

#[cfg(not(unix))]
fn main() {
    eprintln!("studio-demos needs fork mode (unix)");
}

#[cfg(unix)]
fn main() {
    std::process::exit(cli::run());
}

#[cfg(unix)]
mod cli {
    use std::path::PathBuf;
    use std::sync::Arc;

    use pyro_studio::demos::check::check;
    use pyro_studio::demos::export::{export, ExportOptions, Progress, ProgressListener};
    use pyro_studio::demos::play::{CoreDemoHost, DemoHost};
    use pyro_studio::demos::render::{render_demo, Narration, RenderOptions};
    use pyro_studio::demos::store::{head_commit, DemoStore, StatusContext};
    use pyro_studio::states::server::find_pyro;
    use pyro_studio::states::{Phase, StatesCore};

    #[derive(Default)]
    struct Args {
        cmd: String,
        repo: Option<PathBuf>,
        app_url: Option<String>,
        pyro: Option<PathBuf>,
        demo: Option<String>,
        out: Option<PathBuf>,
        skill: Option<PathBuf>,
        scale: Option<f64>,
        stale: bool,
        silent: bool,
    }

    fn parse() -> Result<Args, String> {
        let mut a = Args::default();
        let mut it = std::env::args().skip(1);
        a.cmd = it.next().ok_or("usage: studio-demos <list|check|export|render> --repo DIR --app-url URL [--demo ID] [--out DIR] [--pyro PATH] [--skill DIR] [--scale N] [--stale] [--silent]")?;
        while let Some(f) = it.next() {
            let mut val = |name: &str| it.next().ok_or(format!("{name} needs a value"));
            match f.as_str() {
                "--repo" => a.repo = Some(val("--repo")?.into()),
                "--app-url" => a.app_url = Some(val("--app-url")?),
                "--pyro" => a.pyro = Some(val("--pyro")?.into()),
                "--demo" => a.demo = Some(val("--demo")?),
                "--out" => a.out = Some(val("--out")?.into()),
                "--skill" => a.skill = Some(val("--skill")?.into()),
                "--scale" => a.scale = Some(val("--scale")?.parse().map_err(|_| "--scale is a number")?),
                "--stale" => a.stale = true,
                "--silent" => a.silent = true,
                other => return Err(format!("unknown argument {other}")),
            }
        }
        Ok(a)
    }

    struct Print;
    impl ProgressListener for Print {
        fn progress(&self, p: Progress) {
            eprintln!("[{}] {}/{} {}", p.stage, p.done, p.total, p.message);
        }
    }

    pub fn run() -> i32 {
        match go() {
            Ok(code) => code,
            Err(e) => {
                eprintln!("studio-demos: {e}");
                2
            }
        }
    }

    fn go() -> Result<i32, String> {
        let a = parse()?;
        let repo = std::fs::canonicalize(a.repo.clone().unwrap_or_else(|| PathBuf::from("."))).map_err(|e| format!("--repo: {e}"))?;
        let store = DemoStore::open(&repo);
        let mut ids: Vec<String> = match &a.demo {
            Some(d) => vec![d.clone()],
            None => store.list().into_iter().map(|e| e.demo.id).collect(),
        };
        if ids.is_empty() {
            println!("no demos in {}", store.dir().display());
            return Ok(0);
        }
        let pyro = match a.pyro.clone() {
            Some(p) => p,
            None => find_pyro()?,
        };
        let core = StatesCore::new(&repo, Some(pyro));
        core.set_app_url(Some(a.app_url.as_deref().ok_or("--app-url is required: the running app the States load")?));
        let statuses = core.materialize(None);
        for s in &statuses {
            if s.phase != Phase::Ready {
                eprintln!("State {} is not ready: {}", s.id, s.message);
            }
        }
        let host: Arc<dyn DemoHost> = Arc::new(CoreDemoHost::new(core.clone()));
        let ctx = StatusContext { head: head_commit(&repo), state_hashes: statuses.iter().filter(|s| s.phase == Phase::Ready).map(|s| (s.id.clone(), s.hash.clone())).collect(), states: host.states() };
        let progress: Arc<dyn ProgressListener> = Arc::new(Print);
        let mut code = 0;
        if a.stale {
            let stale: std::collections::BTreeSet<String> = store.stale(&ctx).into_iter().collect();
            ids.retain(|i| stale.contains(i));
        }
        for id in &ids {
            let demo = store.demo(id).map_err(|e| e.to_string())?;
            match a.cmd.as_str() {
                "list" => {
                    let lib = store.library("", &ctx, 0.0);
                    if let Some(i) = lib.iter().find(|i| &i.id == id) {
                        let len: Vec<String> = i.length.iter().map(|l| format!("{} {:.0}s", l.lang, l.seconds)).collect();
                        println!("{:<28} {:<12} {:>2} steps  {}  [{}]", i.id, i.status.kind(), i.steps, len.join(" "), i.folder);
                    }
                }
                "check" => {
                    let r = check(&host, &demo, a.scale.unwrap_or(1.0), &Print)?;
                    if r.stale {
                        code = 1;
                        println!("{id}: stale");
                        for m in &r.reasons {
                            println!("  {m}");
                        }
                    } else {
                        println!("{id}: up to date");
                    }
                    store.set_check_result(id, r.reasons.clone());
                }
                "export" => {
                    let out = a.out.clone().unwrap_or_else(|| repo.join(".pyro-studio/demos-out")).join(id);
                    let mut o = ExportOptions::new(&out, &repo);
                    o.scale = a.scale.unwrap_or(3.0);
                    let r = export(&host, &demo, &o, &Print)?;
                    for w in &r.warnings {
                        eprintln!("warning: {w}");
                    }
                    store.mark_rendered(id, r.rendered).map_err(|e| e.to_string())?;
                    println!("{id}: {}", r.script.display());
                }
                "render" => {
                    let out = a.out.clone().unwrap_or_else(|| repo.join(".pyro-studio/demos-out"));
                    let opts = RenderOptions { skill_dir: a.skill.clone(), narration: if a.silent { Narration::Silent { wpm: 150.0 } } else { Narration::SkillTts }, ..RenderOptions::default() };
                    let r = render_demo(&host, &demo, Some(&store), &repo, &out, a.scale.unwrap_or(3.0), &opts, &progress)?;
                    for f in &r.render.outputs {
                        println!("{id}: {}", f.display());
                    }
                }
                other => return Err(format!("unknown command {other:?} (list, check, export, render)")),
            }
        }
        core.shutdown();
        Ok(code)
    }
}
