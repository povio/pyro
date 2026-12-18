//! Running plans on Pyro, and the history of runs.
//!
//! A job is one plan at one size. Each job gets an instrumented copy of the plan's spec in
//! the run's `work/` folder (the spec in the repository is not touched), and runs as
//!
//! ```text
//! cd <worktree> && APP_URL=<target> PYRO_BIN=<pyro> PYRO_E2E=1 bun test --timeout <ms> <run>/work/<plan>@<size>.spec.ts
//! ```
//!
//! which is Pyro's Playwright drop-in (`packages/pyro/src/wright`, imported as `@povio/pyro/test`)
//! on `bun test`, with one `pyro` browser per job. Jobs run in parallel, `concurrency` at a time.
//! The copy adds the size (`test.use({ viewport, deviceScaleFactor })`), `baseURL`, and calls
//! the recorder between steps ([`super::recording`]). Every run is stamped ([`RunStamp`]).
//!
//! **Starting from a State.** A spec that starts from a State replays its set-up
//! (`states[..].setup(page, context)`: mocks, storage, a load, forms, steps) in every test when it
//! runs anywhere else (plain Playwright, Pyro without Studio): the spec in the repository keeps
//! that call. When the run has the workspace's States ([`super::E2eCore::attach_states`]) and the
//! State is built on its fork server, the run's copy of the spec does not replay it: the job gets
//! the server's endpoint (`PYRO_WS`) and the State's profile id (`test.use({ pyroProfile })`, see
//! `website/docs/playwright/boot-pools.md`), and each test's page is a fork of the State's prepared
//! page, at the test's size. Measured on the fixture (`tests/e2e_qa.rs`): a State's set-up costs a
//! test about 62 ms replayed against about 12 ms for a fork, and a State that signs in through a
//! 300 ms response about 320 ms against 3 ms (set-up of a test, from its start to the page being in the
//! State); 20 plans in two sizes run in 5.4 s replayed and 1.5 s forked.
//!
//! History lives in `<data dir>/e2e/<workspace key>/runs/<run id>/` (`run.json` and one
//! recording folder per job); the repository stays clean.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::plan::slug;
use super::recording::{self, folder_name};
use crate::flows::export::ts_str;

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

// ───────────────────────────── records ─────────────────────────────

/// A viewport to run in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct Size {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}

impl Size {
    /// `480x360` or `390x844@3`.
    pub fn parse(s: &str) -> Result<Size, String> {
        let (wh, scale) = match s.split_once('@') {
            Some((a, b)) => (a, b.parse::<f64>().map_err(|_| format!("`{s}`: the scale is not a number"))?),
            None => (s, 1.0),
        };
        let (w, h) = wh.split_once('x').ok_or_else(|| format!("`{s}` is not a size: use WIDTHxHEIGHT"))?;
        Ok(Size { width: w.trim().parse().map_err(|_| format!("`{s}`: bad width"))?, height: h.trim().parse().map_err(|_| format!("`{s}`: bad height"))?, scale })
    }

    pub fn name(&self) -> String {
        if (self.scale - 1.0).abs() < 1e-9 { format!("{}x{}", self.width, self.height) } else { format!("{}x{}@{}", self.width, self.height, self.scale) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum TargetKind {
    /// The workspace's own dev server (and local database).
    Dev,
    /// The preview of the workspace's pull request.
    Preview,
    Custom,
}

/// What the tests run against.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct RunTarget {
    pub kind: TargetKind,
    pub url: String,
}

/// Who and what a run was, always recorded with it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct RunStamp {
    pub id: String,
    pub branch: String,
    /// Full SHA of HEAD.
    pub commit: String,
    /// The app's files differ from HEAD (not counting `tests/e2e` and `.pyro-studio`): the run is
    /// of this commit plus uncommitted changes.
    pub dirty: bool,
    pub target: RunTarget,
    pub sizes: Vec<String>,
    pub pyro_version: String,
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
    /// The plans in this run.
    pub plans: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct PlanRunResult {
    pub plan: String,
    pub size: String,
    pub passed: bool,
    /// The step that failed (0 is the start).
    pub failed_step: Option<u32>,
    pub error: Option<String>,
    pub duration_ms: u64,
    /// The recording folder inside the run (empty when nothing was recorded).
    pub recording: String,
    pub recorded: bool,
    /// A hash of the spec that ran: flaky means mixed results for the same commit *and* the same test.
    #[serde(default)]
    pub spec: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct RunRecord {
    pub stamp: RunStamp,
    pub results: Vec<PlanRunResult>,
}

impl RunRecord {
    /// A plan passed in this run when it passed at every size.
    pub fn plan_passed(&self, plan: &str) -> Option<bool> {
        let r: Vec<&PlanRunResult> = self.results.iter().filter(|r| r.plan == plan).collect();
        if r.is_empty() { None } else { Some(r.iter().all(|r| r.passed)) }
    }
}

/// Streamed while a run goes.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum RunEvent {
    Started { stamp: RunStamp },
    JobStarted { plan: String, size: String },
    /// A step was recorded (live progress of a job).
    StepDone { plan: String, size: String, n: u32, sentence: String, passed: bool },
    JobFinished { result: PlanRunResult },
    Finished { record: RunRecord },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum PlanState {
    NeverRun,
    Passing,
    Failing,
    Flaky,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct PlanStatus {
    pub plan: String,
    pub state: PlanState,
    /// Runs counted (the last N).
    pub runs: u32,
    pub failures: u32,
    pub failure_rate: f64,
    pub last_run: Option<String>,
    pub last_commit: Option<String>,
    pub last_passed: Option<bool>,
    pub marked_flaky: bool,
}

/// Status from a plan's results, newest first, as `(commit, passed)`.
/// Flaky: some commit has both a pass and a fail, or the plan is marked flaky and last passed.
pub fn compute_status(plan: &str, history: &[(String, String, bool)], marked_flaky: bool) -> PlanStatus {
    let runs = history.len() as u32;
    let failures = history.iter().filter(|h| !h.2).count() as u32;
    let mut by_commit: HashMap<&str, (bool, bool)> = HashMap::new();
    for (_, c, p) in history {
        let e = by_commit.entry(c.as_str()).or_default();
        if *p { e.0 = true } else { e.1 = true }
    }
    let mixed = by_commit.values().any(|(p, f)| *p && *f);
    let last = history.first();
    let state = match last {
        None => PlanState::NeverRun,
        Some(_) if mixed => PlanState::Flaky,
        Some((_, _, true)) if marked_flaky => PlanState::Flaky,
        Some((_, _, true)) => PlanState::Passing,
        Some((_, _, false)) => PlanState::Failing,
    };
    PlanStatus {
        plan: plan.to_owned(),
        state,
        runs,
        failures,
        failure_rate: if runs == 0 { 0.0 } else { f64::from(failures) / f64::from(runs) },
        last_run: last.map(|h| h.0.clone()),
        last_commit: last.map(|h| h.1.split('+').next().unwrap_or_default().to_owned()),
        last_passed: last.map(|h| h.2),
        marked_flaky,
    }
}

// ───────────────────────────── history ─────────────────────────────

#[derive(Clone, Debug)]
pub struct RunStore {
    dir: PathBuf,
    /// Runs kept per plan.
    pub retention: usize,
}

/// A short stable key of a workspace folder.
pub fn workspace_key(worktree: &Path) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in worktree.to_string_lossy().bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{}-{:08x}", slug(&worktree.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()), h & 0xffff_ffff)
}

impl RunStore {
    pub fn new(data_dir: &Path, worktree: &Path) -> RunStore {
        RunStore { dir: data_dir.join("e2e").join(workspace_key(worktree)).join("runs"), retention: 20 }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn run_dir(&self, id: &str) -> PathBuf {
        self.dir.join(id)
    }

    pub fn recording_dir(&self, id: &str, folder: &str) -> PathBuf {
        self.run_dir(id).join(folder)
    }

    pub fn save(&self, rec: &RunRecord) -> Result<(), String> {
        let d = self.run_dir(&rec.stamp.id);
        std::fs::create_dir_all(&d).map_err(|e| format!("cannot create {}: {e}", d.display()))?;
        std::fs::write(d.join("run.json"), serde_json::to_string_pretty(rec).unwrap_or_default()).map_err(|e| format!("cannot write run.json: {e}"))
    }

    pub fn get(&self, id: &str) -> Option<RunRecord> {
        if id.contains('/') || id.contains("..") {
            return None;
        }
        serde_json::from_str(&std::fs::read_to_string(self.run_dir(id).join("run.json")).ok()?).ok()
    }

    /// Finished runs, newest first.
    pub fn list(&self) -> Vec<RunRecord> {
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return vec![] };
        let mut v: Vec<RunRecord> = rd.flatten().filter_map(|e| self.get(&e.file_name().to_string_lossy())).collect();
        v.sort_by(|a, b| b.stamp.started_ms.cmp(&a.stamp.started_ms).then(b.stamp.id.cmp(&a.stamp.id)));
        v
    }

    /// `(run id, "<commit>+<spec hash>", passed)` of the plan's last `n` runs, newest first.
    pub fn history(&self, plan: &str, n: usize) -> Vec<(String, String, bool)> {
        self.list()
            .iter()
            .filter_map(|r| {
                let spec = r.results.iter().find(|x| x.plan == plan).map(|x| x.spec.clone()).unwrap_or_default();
                r.plan_passed(plan).map(|p| (r.stamp.id.clone(), format!("{}+{spec}", r.stamp.commit), p))
            })
            .take(n)
            .collect()
    }

    pub fn status(&self, plan: &str, n: usize, marked_flaky: bool) -> PlanStatus {
        compute_status(plan, &self.history(plan, n), marked_flaky)
    }

    /// Deletes runs no plan needs any more: a run stays while it is among the newest
    /// `retention` runs of some plan in it.
    pub fn prune(&self) -> Vec<String> {
        let runs = self.list();
        let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
        let mut gone = Vec::new();
        for r in &runs {
            let mut keep = r.stamp.plans.is_empty();
            for p in &r.stamp.plans {
                let c = seen.entry(p.as_str()).or_default();
                *c += 1;
                if *c <= self.retention {
                    keep = true;
                }
            }
            if !keep {
                gone.push(r.stamp.id.clone());
            }
        }
        for id in &gone {
            let _ = std::fs::remove_dir_all(self.run_dir(id));
        }
        gone
    }
}

// ───────────────────────────── git and the binary ─────────────────────────────

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let o = Command::new("git").current_dir(dir).env("GIT_OPTIONAL_LOCKS", "0").args(args).output().ok()?;
    if !o.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&o.stdout).trim().to_owned())
}

/// Branch, HEAD and whether the app's files are modified.
pub fn git_stamp(worktree: &Path) -> (String, String, bool) {
    let branch = git(worktree, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    let commit = git(worktree, &["rev-parse", "HEAD"]).unwrap_or_default();
    let dirty = git(worktree, &["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| s.lines().any(|l| {
        let p = l.get(3..).unwrap_or("").trim_matches('"');
        !(p.starts_with("tests/e2e/") || p.starts_with(".pyro-studio/"))
    }));
    (branch, commit, dirty)
}

pub fn pyro_version(bin: &Path) -> String {
    Command::new(bin).arg("--version").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()).filter(|s| !s.is_empty()).unwrap_or_else(|| "unknown".into())
}

/// The drop-in's entry, for specs whose `@povio/pyro/test` import does not resolve from the
/// workspace: `PYRO_WRIGHT`, `<worktree>/node_modules/@povio/pyro`, or this repository's source.
pub fn find_wright(worktree: &Path) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("PYRO_WRIGHT") {
        return Some(PathBuf::from(p));
    }
    if worktree.join("node_modules/@povio/pyro/package.json").is_file() {
        return None; // resolves by itself
    }
    for base in [worktree.to_owned(), Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")] {
        let p = base.join("packages/pyro/src/wright/index.ts");
        if p.is_file() {
            return p.canonicalize().ok();
        }
    }
    None
}

fn which(name: &str) -> Option<PathBuf> {
    let paths = crate::assistant::provider::path_env();
    std::env::split_paths(&paths).map(|d| d.join(name)).find(|p| p.is_file())
}

pub fn find_bun() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("BUN") {
        return Ok(PathBuf::from(p));
    }
    which("bun").ok_or_else(|| "bun was not found on the PATH: Pyro's test runner needs it (https://bun.sh)".to_owned())
}

// ───────────────────────────── instrumenting a spec ─────────────────────────────

const VERBS: &[&str] = &[".click(", ".fill(", ".check(", ".uncheck(", ".hover(", ".press(", ".selectOption(", ".waitFor("];

fn is_locator(s: &str) -> bool {
    s.starts_with("page.getBy") || s.starts_with("page.locator(") || s.starts_with("page.frameLocator(")
}

/// The locator expression a line of step code acts on.
pub fn locator_of(line: &str) -> Option<String> {
    let t = line.trim().trim_end_matches(" // unresolved");
    if let Some(r) = t.strip_prefix("await expect(") {
        let end = r.find(").not.").or_else(|| r.find(").to"))?;
        let l = &r[..end];
        return is_locator(l).then(|| l.to_owned());
    }
    let r = t.strip_prefix("await ")?;
    if !is_locator(r) {
        return None;
    }
    let end = VERBS.iter().filter_map(|v| r.rfind(v)).max()?;
    Some(r[..end].to_owned())
}

fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

pub struct Instrument<'a> {
    pub plan: &'a str,
    pub size: &'a Size,
    pub spec_dir: &'a Path,
    pub recorder: &'a Path,
    pub out_dir: &'a Path,
    pub wright: Option<&'a Path>,
    pub action_timeout_ms: u64,
    /// The State's profile on the fork server of the job: the page is a fork of it, so the State's
    /// `setup(page, context)` call is not replayed.
    pub fork_profile: Option<u64>,
}

/// The run's copy of a spec: absolute imports, the size, and the recorder calls.
pub fn instrument(text: &str, i: &Instrument) -> Result<String, String> {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.iter().position(|l| l.trim_start().starts_with("test(") && l.contains("=>") && l.trim_end().ends_with('{')).ok_or("the spec has no `test('...', async ({ page }) => {` line, so it cannot be recorded")?;
    let end = lines.iter().rposition(|l| *l == "});").filter(|e| *e > start).ok_or("the spec's test does not end with `});` at the left margin")?;
    let mut out: Vec<String> = Vec::new();
    let mut replaced = false;
    for (k, l) in lines.iter().enumerate() {
        if k == start {
            out.push(format!("import {{ recorder }} from {};", ts_str(&i.recorder.to_string_lossy())));
            out.push(format!("test.use({{ viewport: {{ width: {}, height: {} }}, deviceScaleFactor: {}, baseURL: process.env.APP_URL, actionTimeout: {} }});", i.size.width, i.size.height, i.size.scale, i.action_timeout_ms));
            if let Some(profile) = i.fork_profile {
                out.push(format!("test.use({{ pyroProfile: {profile} }});"));
            }
            out.push(format!("(expect as any).configure?.({{ timeout: {} }});", i.action_timeout_ms));
            out.push((*l).to_owned());
            out.push(format!("  const __rec = await recorder(page, {}, {}, {});", ts_str(&i.out_dir.to_string_lossy()), ts_str(i.plan), ts_str(&i.size.name())));
            out.push("  try {".into());
            out.push("  await __rec.begin(0, 'Start');".into());
            continue;
        }
        if k == end {
            out.push("  await __rec.finish();".into());
            out.push("  } catch (e) { await __rec.fail(e); throw e; }".into());
            out.push((*l).to_owned());
            continue;
        }
        let mut line = (*l).to_owned();
        if k < start {
            // Imports: the drop-in, and relative files, by absolute path.
            if let Some(a) = line.find("from '") {
                let spec = &line[a + 6..];
                if let Some(b) = spec.find('\'') {
                    let target = &spec[..b];
                    let new = if target == "@povio/pyro/test" || target == "@povio/pyro/wright" {
                        i.wright.map(|w| w.to_string_lossy().into_owned())
                    } else if target.starts_with('.') {
                        Some(normalize(&i.spec_dir.join(target)).to_string_lossy().into_owned())
                    } else {
                        None
                    };
                    if let Some(n) = new {
                        line = format!("{}from {}{}", &line[..a], ts_str(&n), &line[a + 6 + b + 1..]);
                    }
                }
            }
        } else if k > start && k < end {
            if i.fork_profile.is_some() && !replaced && line.trim_start().starts_with("await states[") && line.trim_end().ends_with("].setup(page, context);") {
                replaced = true;
                out.push("  // (the page is a fork of the State's profile: its set-up is already done)".into());
                continue;
            }
            if let Some(r) = line.trim_start().strip_prefix("// step ") {
                if let Some((n, sentence)) = r.split_once(": ") {
                    if let Ok(n) = n.trim().parse::<u32>() {
                        let loc = lines[k + 1..end].iter().take_while(|x| !x.trim_start().starts_with("// step ")).find_map(|x| locator_of(x));
                        match loc {
                            Some(loc) => out.push(format!("  await __rec.begin({n}, {}, () => {loc}, {});", ts_str(sentence.trim()), ts_str(&loc))),
                            None => out.push(format!("  await __rec.begin({n}, {});", ts_str(sentence.trim()))),
                        }
                    }
                }
            }
        }
        out.push(line);
    }
    Ok(out.join("\n") + "\n")
}

// ───────────────────────────── running ─────────────────────────────

pub struct Job {
    pub plan: String,
    pub size: Size,
    pub spec_text: String,
    pub spec_dir: PathBuf,
    /// The State this plan starts from, as a fork on the fork server (none: the spec replays its set-up).
    pub fork: Option<JobFork>,
}

/// A State's profile on a fork server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobFork {
    pub endpoint: String,
    pub profile: u64,
}

pub struct RunOptions {
    pub worktree: PathBuf,
    pub data_dir: PathBuf,
    pub pyro_bin: PathBuf,
    pub target: RunTarget,
    pub concurrency: usize,
    pub action_timeout_ms: u64,
    pub job_timeout: Duration,
    pub retention: usize,
}

fn tail(path: &Path, max: usize) -> String {
    let t = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = t.lines().collect();
    lines[lines.len().saturating_sub(max)..].join("\n")
}

fn run_job(job: &Job, o: &RunOptions, run_dir: &Path, bun: &Path, wright: Option<&Path>, cancel: &AtomicBool, events: &(dyn Fn(RunEvent) + Sync)) -> PlanRunResult {
    let size_name = job.size.name();
    let folder = folder_name(&job.plan, &size_name);
    let out_dir = run_dir.join(&folder);
    let started = Instant::now();
    let spec_hash = super::spec::hash(&job.spec_text.lines().map(str::to_owned).collect::<Vec<_>>());
    let fail = |error: String, recorded: bool| PlanRunResult { spec: spec_hash.clone(), plan: job.plan.clone(), size: size_name.clone(), passed: false, failed_step: None, error: Some(error), duration_ms: started.elapsed().as_millis() as u64, recording: if recorded { folder.clone() } else { String::new() }, recorded };
    events(RunEvent::JobStarted { plan: job.plan.clone(), size: size_name.clone() });
    let _ = std::fs::create_dir_all(&out_dir);
    let work = run_dir.join("work");
    let recorder = work.join("recorder.ts");
    let copy = work.join(format!("{folder}.spec.ts"));
    let text = match instrument(&job.spec_text, &Instrument { plan: &job.plan, size: &job.size, spec_dir: &job.spec_dir, recorder: &recorder, out_dir: &out_dir, wright, action_timeout_ms: o.action_timeout_ms, fork_profile: job.fork.as_ref().map(|f| f.profile) }) {
        Ok(t) => t,
        Err(e) => return fail(e, false),
    };
    if let Err(e) = std::fs::write(&copy, text) {
        return fail(format!("cannot write {}: {e}", copy.display()), false);
    }
    let output = out_dir.join("output.txt");
    let Ok(file) = std::fs::File::create(&output) else { return fail("cannot create output.txt".into(), false) };
    let Ok(file2) = file.try_clone() else { return fail("cannot create output.txt".into(), false) };
    let mut cmd = Command::new(bun);
    cmd.current_dir(&o.worktree)
        .args(["test", "--timeout", &(o.job_timeout.as_millis() as u64).to_string()])
        .arg(&copy)
        .env("APP_URL", &o.target.url)
        .env("PYRO_BIN", &o.pyro_bin)
        .env("PYRO_E2E", "1")
        .env("PYRO_E2E_PLAN", &job.plan)
        .stdin(Stdio::null())
        .stdout(Stdio::from(file))
        .stderr(Stdio::from(file2));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    if let Some(f) = &job.fork {
        cmd.env("PYRO_WS", &f.endpoint);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return fail(format!("cannot start bun: {e}"), false),
    };
    let mut reported = 0usize;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {}
            Err(_) => break None,
        }
        if cancel.load(Ordering::SeqCst) || started.elapsed() > o.job_timeout + Duration::from_secs(10) {
            #[cfg(unix)]
            unsafe {
                libc::killpg(child.id() as i32, libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            let why = if cancel.load(Ordering::SeqCst) { "stopped" } else { "the test did not finish in time" };
            return fail(why.into(), recording::read_run(&out_dir).is_ok());
        }
        if let Ok(r) = recording::read_run(&out_dir) {
            for s in r.steps.iter().skip(reported) {
                events(RunEvent::StepDone { plan: job.plan.clone(), size: size_name.clone(), n: s.n, sentence: s.sentence.clone(), passed: s.status == recording::StepStatus::Passed });
            }
            reported = r.steps.len();
        }
        std::thread::sleep(Duration::from_millis(60));
    };
    #[cfg(unix)]
    unsafe {
        libc::killpg(child.id() as i32, libc::SIGKILL); // a pyro the test left behind
    }
    let ok = status.is_some_and(|s| s.success());
    let rec = recording::read_run(&out_dir);
    if let Ok(r) = &rec {
        for s in r.steps.iter().skip(reported) {
            events(RunEvent::StepDone { plan: job.plan.clone(), size: size_name.clone(), n: s.n, sentence: s.sentence.clone(), passed: s.status == recording::StepStatus::Passed });
        }
    }
    let duration_ms = started.elapsed().as_millis() as u64;
    match rec {
        Ok(r) => {
            let failed = r.steps.iter().find(|s| s.status == recording::StepStatus::Failed);
            let passed = ok && r.passed;
            PlanRunResult { spec: spec_hash.clone(), plan: job.plan.clone(), size: size_name, passed, failed_step: failed.map(|s| s.n), error: if passed { None } else { failed.and_then(|s| s.error.clone()).or(r.error).or_else(|| Some(tail(&output, 12))) }, duration_ms, recording: folder, recorded: true }
        }
        Err(_) => PlanRunResult { spec: spec_hash.clone(), plan: job.plan.clone(), size: size_name, passed: ok, failed_step: None, error: if ok { None } else { Some(tail(&output, 12)) }, duration_ms, recording: String::new(), recorded: false },
    }
}

/// Runs `jobs` and records the run. Blocks until done; `events` is called from the job threads.
pub fn run(jobs: Vec<Job>, o: &RunOptions, cancel: &AtomicBool, events: &(dyn Fn(RunEvent) + Sync)) -> Result<RunRecord, String> {
    let bun = find_bun()?;
    let (branch, commit, dirty) = git_stamp(&o.worktree);
    let started_ms = now_ms();
    let id = format!("{started_ms:013}-{:04x}", std::process::id() & 0xffff);
    let mut sizes: Vec<String> = Vec::new();
    let mut plans: Vec<String> = Vec::new();
    for j in &jobs {
        if !sizes.contains(&j.size.name()) {
            sizes.push(j.size.name());
        }
        if !plans.contains(&j.plan) {
            plans.push(j.plan.clone());
        }
    }
    let mut stamp = RunStamp { id: id.clone(), branch, commit, dirty, target: o.target.clone(), sizes, pyro_version: pyro_version(&o.pyro_bin), started_ms, finished_ms: None, plans };
    let store = {
        let mut s = RunStore::new(&o.data_dir, &o.worktree);
        s.retention = o.retention;
        s
    };
    let run_dir = store.run_dir(&id);
    std::fs::create_dir_all(run_dir.join("work")).map_err(|e| format!("cannot create {}: {e}", run_dir.display()))?;
    std::fs::write(run_dir.join("work/recorder.ts"), recording::HARNESS).map_err(|e| format!("cannot write the recorder: {e}"))?;
    store.save(&RunRecord { stamp: stamp.clone(), results: vec![] })?;
    events(RunEvent::Started { stamp: stamp.clone() });
    let wright = find_wright(&o.worktree);
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<(usize, PlanRunResult)>> = Mutex::new(Vec::new());
    let workers = o.concurrency.max(1).min(jobs.len().max(1));
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(job) = jobs.get(i) else { break };
                let r = if cancel.load(Ordering::SeqCst) {
                    PlanRunResult { spec: String::new(), plan: job.plan.clone(), size: job.size.name(), passed: false, failed_step: None, error: Some("stopped".into()), duration_ms: 0, recording: String::new(), recorded: false }
                } else {
                    run_job(job, o, &run_dir, &bun, wright.as_deref(), cancel, events)
                };
                events(RunEvent::JobFinished { result: r.clone() });
                results.lock().unwrap_or_else(|e| e.into_inner()).push((i, r));
            });
        }
    });
    let mut results = results.into_inner().unwrap_or_default();
    results.sort_by_key(|r| r.0);
    stamp.finished_ms = Some(now_ms());
    let record = RunRecord { stamp, results: results.into_iter().map(|r| r.1).collect() };
    store.save(&record)?;
    store.prune();
    events(RunEvent::Finished { record: record.clone() });
    Ok(record)
}

/// `engine.ts` and `states.ts` under `.pyro-studio/playwright/` for specs that start from a State.
pub fn write_support_files(worktree: &Path, states: &HashMap<String, crate::states::model::State>) -> Result<(), String> {
    use crate::flows::export;
    let dir = worktree.join(export::DIR);
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let engine = dir.join("engine.ts");
    if !engine.exists() {
        std::fs::write(&engine, export::engine_ts()).map_err(|e| e.to_string())?;
    }
    let states_ts = export::states_ts(states, worktree);
    let path = dir.join("states.ts");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(states_ts.as_str()) {
        std::fs::write(&path, states_ts).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(items: &[(&str, &str, bool)]) -> Vec<(String, String, bool)> {
        items.iter().map(|(a, b, c)| ((*a).to_owned(), (*b).to_owned(), *c)).collect()
    }

    #[test]
    fn status_and_flaky() {
        assert_eq!(compute_status("p", &[], false).state, PlanState::NeverRun);
        let s = compute_status("p", &h(&[("r3", "c2", true), ("r2", "c1", true), ("r1", "c1", true)]), false);
        assert_eq!((s.state, s.failure_rate), (PlanState::Passing, 0.0));
        let s = compute_status("p", &h(&[("r3", "c3", false), ("r2", "c2", true), ("r1", "c1", true)]), false);
        assert_eq!((s.state, s.failures, s.runs), (PlanState::Failing, 1, 3));
        assert!((s.failure_rate - 1.0 / 3.0).abs() < 1e-9);
        // Mixed results on the same commit: flaky, even when the last run passed.
        let s = compute_status("p", &h(&[("r3", "c2", true), ("r2", "c2", false), ("r1", "c1", true)]), false);
        assert_eq!(s.state, PlanState::Flaky);
        // A failure that follows a change of commit is a failure, not flakiness.
        let s = compute_status("p", &h(&[("r2", "c2", false), ("r1", "c1", true)]), false);
        assert_eq!(s.state, PlanState::Failing);
        assert_eq!(compute_status("p", &h(&[("r1", "c1", true)]), true).state, PlanState::Flaky);
        // A fix to the test on the same commit is not flakiness: the key carries the spec hash.
        let s = compute_status("p", &h(&[("r2", "c2+new", true), ("r1", "c2+old", false)]), false);
        assert_eq!((s.state, s.last_commit.as_deref()), (PlanState::Passing, Some("c2")));
    }

    fn rec(id: &str, t: u64, commit: &str, plans: &[(&str, bool)]) -> RunRecord {
        RunRecord {
            stamp: RunStamp { id: id.into(), branch: "b".into(), commit: commit.into(), dirty: false, target: RunTarget { kind: TargetKind::Dev, url: "http://x".into() }, sizes: vec!["480x360".into()], pyro_version: "v".into(), started_ms: t, finished_ms: Some(t + 1), plans: plans.iter().map(|p| p.0.to_owned()).collect() },
            results: plans.iter().map(|(p, ok)| PlanRunResult { spec: "s".into(), plan: (*p).into(), size: "480x360".into(), passed: *ok, failed_step: None, error: None, duration_ms: 1, recording: String::new(), recorded: false }).collect(),
        }
    }

    #[test]
    fn history_orders_prunes_and_keeps_what_a_plan_needs() {
        let d = std::env::temp_dir().join(format!("pyro-e2e-hist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let mut s = RunStore::new(&d, Path::new("/w/app"));
        s.retention = 2;
        s.save(&rec("a", 1, "c1", &[("p", true), ("q", true)])).unwrap();
        s.save(&rec("b", 2, "c1", &[("p", false)])).unwrap();
        s.save(&rec("c", 3, "c2", &[("p", true)])).unwrap();
        assert_eq!(s.list().iter().map(|r| r.stamp.id.as_str()).collect::<Vec<_>>(), ["c", "b", "a"]);
        assert_eq!(s.status("p", 10, false).state, PlanState::Flaky);
        // Run `a` is among p's newest 2? No (c, b), but q's only run: kept.
        assert!(s.prune().is_empty());
        s.save(&rec("d", 4, "c2", &[("q", true)])).unwrap();
        s.save(&rec("e", 5, "c2", &[("q", true)])).unwrap();
        assert_eq!(s.prune(), ["a"]);
        assert!(s.get("a").is_none() && s.get("b").is_some());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn sizes_parse() {
        assert_eq!(Size::parse("480x360").unwrap(), Size { width: 480, height: 360, scale: 1.0 });
        assert_eq!(Size::parse("390x844@3").unwrap().name(), "390x844@3");
        assert!(Size::parse("wide").is_err());
    }

    #[test]
    fn instrumenting_a_spec() {
        let spec = "import { test, expect } from '@povio/pyro/test';\nimport { states } from '../../../.pyro-studio/playwright/states';\n\ntest.use(states['home'].use);\n\ntest('T', async ({ page, context }) => {\n  // start: state home\n  await states['home'].setup(page, context);\n  // step 1: Click Add\n  await page.getByRole('button', { name: 'Add' }).click();\n  // step 2: See Bamboo\n  await expect(page.getByText('Bamboo')).toBeVisible();\n  // step 3: Press Enter\n  await page.keyboard.press('Enter');\n});\n\n// pyro-studio-sync: {}\n";
        let size = Size::parse("480x360").unwrap();
        let t = instrument(spec, &Instrument { plan: "shop/a", size: &size, spec_dir: Path::new("/w/tests/e2e/shop"), recorder: Path::new("/r/recorder.ts"), out_dir: Path::new("/r/out"), wright: Some(Path::new("/p/wright/index.ts")), action_timeout_ms: 4000, fork_profile: None }).unwrap();
        assert!(t.contains("from '/p/wright/index.ts'") && t.contains("from '/w/.pyro-studio/playwright/states'"), "{t}");
        assert!(t.contains("await __rec.begin(1, 'Click Add', () => page.getByRole('button', { name: 'Add' }), \"page.getByRole('button', { name: 'Add' })\");") || t.contains("await __rec.begin(1,"), "{t}");
        assert!(t.contains("await __rec.begin(2, 'See Bamboo', () => page.getByText('Bamboo')"));
        assert!(t.contains("await __rec.begin(3, 'Press Enter');"));
        assert!(t.contains("await states['home'].setup(page, context);") && !t.contains("pyroProfile"), "replayed without a fork: {t}");
        let forked = instrument(spec, &Instrument { plan: "shop/a", size: &size, spec_dir: Path::new("/w/tests/e2e/shop"), recorder: Path::new("/r/recorder.ts"), out_dir: Path::new("/r/out"), wright: Some(Path::new("/p/wright/index.ts")), action_timeout_ms: 4000, fork_profile: Some(7) }).unwrap();
        assert!(forked.contains("test.use({ pyroProfile: 7 });") && !forked.contains("].setup(page, context);\n"), "{forked}");
        assert!(forked.contains("await __rec.begin(1, 'Click Add'"), "{forked}");
        assert!(t.contains("viewport: { width: 480, height: 360 }") && t.contains("catch (e) { await __rec.fail(e); throw e; }"));
        assert!(instrument("test.skip();\n", &Instrument { plan: "a", size: &size, spec_dir: Path::new("/"), recorder: Path::new("/r"), out_dir: Path::new("/o"), wright: None, action_timeout_ms: 1, fork_profile: None }).is_err());
        assert_eq!(locator_of("await page.getByLabel('Name').fill('x'); // unresolved").as_deref(), Some("page.getByLabel('Name')"));
        assert_eq!(locator_of("await expect(page.getByText('a')).not.toBeChecked();").as_deref(), Some("page.getByText('a')"));
        assert_eq!(locator_of("await page.goto('/x');"), None);
    }
}
