//! Phase 13, Pyro E2E for QA: tests in plain words, recorded runs you can scrub, and fixes.
//!
//! * [`plan`]: a plan as one Markdown file (`tests/e2e/<folder>/<name>.plan.md`).
//! * [`compile`]: sentences to Playwright code, deterministically; [`draft`]: AI drafting.
//! * [`spec`]: the generated `<name>.spec.ts`, and syncing it with the plan (hand edits kept).
//! * [`store`]: the library (folders, search, create, edit, move, delete, drift).
//! * [`run`]: running plans on Pyro's Playwright drop-in with `bun test`, stamped and kept.
//! * [`recording`]: per-step capture, replayable snapshot, network and console timeline.
//! * [`diagnose`]: failure cause from the evidence, and the three fixes.
//!
//! [`E2eCore`] ties them to one workspace; `e2e_ffi::E2e` is its UniFFI face.

pub mod compile;
pub mod diagnose;
pub mod draft;
pub mod plan;
pub mod recording;
pub mod run;
pub mod spec;
pub mod store;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use compile::{CompileStatus, CompiledStep};
use diagnose::{Diagnosis, UpdateTest};
use draft::{Draft, DraftSource, Drafter};
use plan::{Flaky, Plan, Start};
use recording::{Frame, StepDetail, Timeline};
use run::{PlanStatus, RunEvent, RunRecord, RunStore, RunTarget, Size, TargetKind};
use spec::SyncState;
use store::{Library, PlanEntry, StepView};

use crate::flows::record::PageIo;

/// Why a call did not happen. `message` is a sentence to show.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Error))]
pub enum E2eError {
    NotFound { message: String },
    Invalid { message: String },
    /// bun, pyro or the assistant is missing or failed.
    Failed { message: String },
}

impl E2eError {
    pub fn message(&self) -> &str {
        match self {
            E2eError::NotFound { message } | E2eError::Invalid { message } | E2eError::Failed { message } => message,
        }
    }
}

impl std::fmt::Display for E2eError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for E2eError {}

impl From<String> for E2eError {
    fn from(message: String) -> Self {
        E2eError::Failed { message }
    }
}

type Result<T> = std::result::Result<T, E2eError>;

/// Told about runs as they happen. Called on background threads: hop to the main thread before
/// touching views, and do not call back into the object from inside a callback.
#[cfg_attr(target_os = "macos", uniffi::export(with_foreign))]
pub trait E2eListener: Send + Sync {
    /// The library changed on disk (a plan or spec was written, moved or deleted).
    fn library_changed(&self);
    fn run_event(&self, event: RunEvent);
}

/// What to run.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum Scope {
    Plan { id: String },
    /// A folder and everything below.
    Folder { path: String },
    All,
    /// Every plan with this tag.
    Tag { tag: String },
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct RunRequest {
    pub scope: Scope,
    /// `WIDTHxHEIGHT` or `WIDTHxHEIGHT@SCALE`; none means `1280x800`.
    pub sizes: Vec<String>,
    /// Default: the dev server, else the preview, set with `set_dev_url` / `set_preview_url`.
    pub target: Option<RunTarget>,
    /// Jobs at a time (plans x sizes); 0 means 4.
    pub concurrency: u32,
}

/// Where the recording of a plan at a size in a run is.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct RecordingRef {
    pub run: String,
    pub plan: String,
    pub size: String,
}

pub struct E2eCore {
    worktree: PathBuf,
    data_dir: PathBuf,
    pyro: Option<PathBuf>,
    lib: Library,
    dev_url: Mutex<Option<String>>,
    preview_url: Mutex<Option<String>>,
    drafter: RwLock<Option<Arc<dyn Drafter>>>,
    listener: RwLock<Option<Arc<dyn E2eListener>>>,
    cancel: Arc<AtomicBool>,
    /// Runs counted for a plan's status.
    status_window: usize,
    retention: Mutex<usize>,
    /// The workspace's States: a plan that starts from one forks its profile (see `run`).
    states: Mutex<Option<Arc<crate::states::StatesCore>>>,
}

fn invalid<T>(m: impl Into<String>) -> Result<T> {
    Err(E2eError::Invalid { message: m.into() })
}

impl E2eCore {
    /// `worktree`: the workspace's folder (plans live in its `tests/e2e`). `data_dir`: where run
    /// history is kept (never inside the repository). `pyro`: the binary the tests start; `None`
    /// finds it (`PYRO_BIN`, next to the app, this repository's build).
    pub fn new(worktree: &Path, data_dir: &Path, pyro: Option<PathBuf>) -> Arc<E2eCore> {
        Arc::new(E2eCore {
            worktree: worktree.to_owned(),
            data_dir: data_dir.to_owned(),
            pyro,
            lib: Library::new(worktree),
            dev_url: Mutex::new(None),
            preview_url: Mutex::new(None),
            drafter: RwLock::new(None),
            listener: RwLock::new(None),
            cancel: Arc::new(AtomicBool::new(false)),
            status_window: 10,
            retention: Mutex::new(20),
            states: Mutex::new(None),
        })
    }

    pub fn set_listener(&self, l: Option<Arc<dyn E2eListener>>) {
        *self.listener.write().unwrap_or_else(|e| e.into_inner()) = l;
    }

    pub fn set_drafter(&self, d: Option<Arc<dyn Drafter>>) {
        *self.drafter.write().unwrap_or_else(|e| e.into_inner()) = d;
    }

    pub fn set_dev_url(&self, url: Option<String>) {
        *self.dev_url.lock().unwrap_or_else(|e| e.into_inner()) = url;
    }

    pub fn set_preview_url(&self, url: Option<String>) {
        *self.preview_url.lock().unwrap_or_else(|e| e.into_inner()) = url;
    }

    /// Runs kept per plan (default 20).
    pub fn set_retention(&self, n: u32) {
        *self.retention.lock().unwrap_or_else(|e| e.into_inner()) = n.max(1) as usize;
    }

    /// The workspace's States. With them, a plan that starts from a State runs from a fork of
    /// the State's profile on their fork server (the State is built first, when it is not) instead
    /// of replaying its set-up in every test; without them, or when the State cannot be forked,
    /// the run replays as before.
    pub fn attach_states(&self, states: Arc<crate::states::StatesCore>) {
        *self.states.lock().unwrap_or_else(|e| e.into_inner()) = Some(states);
    }

    /// The fork of each State the plans in `plans` start from, for a run against `target`.
    fn fork_starts(&self, plans: &[String], target: &RunTarget) -> HashMap<String, crate::states::ForkStart> {
        let Some(states) = self.states.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return HashMap::new() };
        // The profiles hold the app at the States' own URL: any other target replays.
        let same = |a: &str, b: &str| a.trim_end_matches('/') == b.trim_end_matches('/');
        if !states.app_url().is_some_and(|u| same(&u, &target.url)) {
            return HashMap::new();
        }
        let mut ids: Vec<String> = plans.iter().filter_map(|p| self.plan(p).ok()).filter_map(|p| if let Start::State { id } = p.start { Some(id) } else { None }).collect();
        ids.sort();
        ids.dedup();
        if ids.is_empty() {
            return HashMap::new();
        }
        states.materialize(Some(&ids));
        ids.into_iter().filter_map(|id| states.fork_start(&id).map(|f| (id, f))).collect()
    }

    pub fn library(&self) -> &Library {
        &self.lib
    }

    fn store(&self) -> RunStore {
        let mut s = RunStore::new(&self.data_dir, &self.worktree);
        s.retention = *self.retention.lock().unwrap_or_else(|e| e.into_inner());
        s
    }

    fn changed(&self) {
        if let Some(l) = self.listener.read().unwrap_or_else(|e| e.into_inner()).clone() {
            l.library_changed();
        }
    }

    fn pyro_bin(&self) -> Result<PathBuf> {
        match &self.pyro {
            Some(p) => Ok(p.clone()),
            None => Ok(crate::states::server::find_pyro()?),
        }
    }

    // ───────────── library ─────────────

    pub fn list(&self, query: &str, tags: &[String], folder: Option<&str>) -> Vec<PlanEntry> {
        self.lib.search(query, tags, folder)
    }

    pub fn folders(&self) -> Vec<String> {
        self.lib.folders()
    }

    pub fn plan(&self, id: &str) -> Result<Plan> {
        self.lib.get(id).map_err(|m| E2eError::NotFound { message: m })
    }

    pub fn steps(&self, id: &str) -> Result<Vec<StepView>> {
        self.lib.steps(id).map_err(|m| E2eError::NotFound { message: m })
    }

    /// Writes the plan and syncs its spec; returns each step's sync state.
    pub fn save_plan(&self, plan: Plan, io: Option<&dyn PageIo>) -> Result<Vec<SyncState>> {
        if plan.title.trim().is_empty() {
            return invalid("A plan needs a title.");
        }
        let st = self.lib.save(plan, io)?;
        self.changed();
        Ok(st)
    }

    /// A new plan from sentences.
    pub fn create_plan(&self, folder: &str, title: &str, description: &str, start: Start, tags: Vec<String>, sentences: Vec<String>) -> Result<Plan> {
        let id = store::make_id(folder, title);
        if self.lib.plan_path(&id).exists() {
            return invalid(format!("There is already a plan called {id}."));
        }
        let mut p = Plan::new(&id, title.trim());
        p.description = description.trim().to_owned();
        p.start = start;
        p.tags = tags;
        p.steps = sentences.into_iter().filter(|s| !s.trim().is_empty()).map(|s| plan::PlanStep { sentence: s.trim().to_owned(), expect: vec![] }).collect();
        p.hoist_start();
        self.lib.save(p.clone(), None)?;
        self.changed();
        Ok(p)
    }

    pub fn delete_plan(&self, id: &str) -> Result<()> {
        self.lib.delete(id)?;
        self.changed();
        Ok(())
    }

    pub fn rename_plan(&self, id: &str, new_id: &str) -> Result<Plan> {
        let p = self.lib.rename(id, new_id)?;
        self.changed();
        Ok(p)
    }

    /// The hand edit of a step is accepted as the plan's code for it.
    pub fn accept_edit(&self, id: &str, step: u32) -> Result<()> {
        self.lib.accept_edit(id, step as usize)?;
        self.changed();
        Ok(())
    }

    pub fn spec_text(&self, id: &str) -> Option<String> {
        self.lib.spec_text(id)
    }

    /// Reads the folder again (after a pull, a branch switch or an agent's edit).
    pub fn rescan(&self) -> Vec<PlanEntry> {
        let v = self.lib.scan();
        self.changed();
        v
    }

    /// Every plan's status from the run history.
    pub fn statuses(&self) -> Vec<PlanStatus> {
        let store = self.store();
        self.lib.ids().iter().map(|id| store.status(id, self.status_window, self.lib.get(id).is_ok_and(|p| p.flaky.is_some()))).collect()
    }

    pub fn status(&self, id: &str) -> PlanStatus {
        self.store().status(id, self.status_window, self.lib.get(id).is_ok_and(|p| p.flaky.is_some()))
    }

    // ───────────── compile and draft ─────────────

    pub fn compile_sentence(&self, sentence: &str, expect: &[String], io: Option<&dyn PageIo>) -> CompiledStep {
        compile::compile_step(sentence, expect, io, 1, "plan")
    }

    /// Compiles every step again of a saved plan, against a live page when given (it is
    /// stepped through as the sentences are compiled), and rewrites the spec.
    pub fn compile_plan(&self, id: &str, io: Option<&dyn PageIo>) -> Result<Vec<CompiledStep>> {
        let c = self.lib.regenerate(id, io)?;
        self.changed();
        Ok(c)
    }

    fn drafter(&self) -> Result<Arc<dyn Drafter>> {
        self.drafter.read().unwrap_or_else(|e| e.into_inner()).clone().ok_or_else(|| E2eError::Failed { message: "No assistant is connected: set one up in the assistant settings.".into() })
    }

    /// An AI draft of a plan (not saved).
    pub fn draft(&self, source: &DraftSource, folder: &str) -> Result<Draft> {
        let d = self.drafter()?;
        let id = store::make_id(folder, "draft");
        let mut dr = draft::draft(d.as_ref(), &self.worktree, source, &id)?;
        dr.plan.id = store::make_id(folder, &dr.plan.title);
        Ok(dr)
    }

    /// A plan from a flow without AI (not saved).
    pub fn draft_from_flow(&self, flow: &str, folder: &str) -> Result<Plan> {
        let f = crate::flows::FlowStore::open(&self.worktree).get(flow).ok_or_else(|| E2eError::NotFound { message: format!("There is no flow {flow}.") })?;
        Ok(draft::plan_from_flow(&f, &store::make_id(folder, &f.name)))
    }

    /// Writes step `n` of a plan with the assistant (a sentence the compiler refused).
    pub fn compile_with_ai(&self, id: &str, step: u32) -> Result<CompiledStep> {
        let plan = self.plan(id)?;
        let s = plan.steps.get(step as usize - 1).ok_or_else(|| E2eError::NotFound { message: format!("No step {step}.") })?;
        let note = match &plan.start {
            Start::State { id } => format!("The test starts in the State \"{id}\"."),
            Start::Route { route, .. } => format!("The test starts at {route}."),
            Start::None => String::new(),
        };
        let c = draft::compile_with_ai(self.drafter()?.as_ref(), &s.sentence, &note)?;
        self.lib.set_step_code(id, step as usize, &c.lines)?;
        self.changed();
        Ok(c)
    }

    // ───────────── running ─────────────

    fn plans_in(&self, scope: &Scope) -> Result<Vec<String>> {
        let ids = self.lib.ids();
        let v: Vec<String> = match scope {
            Scope::Plan { id } => ids.into_iter().filter(|i| i == id).collect(),
            Scope::Folder { path } => {
                let p = path.trim_matches('/');
                ids.into_iter().filter(|i| p.is_empty() || i.starts_with(&format!("{p}/"))).collect()
            }
            Scope::All => ids,
            Scope::Tag { tag } => ids.into_iter().filter(|i| self.lib.get(i).is_ok_and(|p| p.tags.iter().any(|t| t.eq_ignore_ascii_case(tag)))).collect(),
        };
        if v.is_empty() {
            return Err(E2eError::NotFound { message: "No plan matches.".into() });
        }
        Ok(v)
    }

    /// Runs plans and blocks until they are done; progress comes through the listener. Every
    /// run is recorded and stamped (branch, commit, dirty, target, sizes, Pyro version).
    pub fn run(&self, req: &RunRequest) -> Result<RunRecord> {
        let plans = self.plans_in(&req.scope)?;
        let sizes: Vec<Size> = if req.sizes.is_empty() { vec![Size::parse("1280x800")?] } else { req.sizes.iter().map(|s| Size::parse(s)).collect::<std::result::Result<_, _>>()? };
        let target = match &req.target {
            Some(t) => t.clone(),
            None => match (self.dev_url.lock().unwrap_or_else(|e| e.into_inner()).clone(), self.preview_url.lock().unwrap_or_else(|e| e.into_inner()).clone()) {
                (Some(u), _) => RunTarget { kind: TargetKind::Dev, url: u },
                (None, Some(u)) => RunTarget { kind: TargetKind::Preview, url: u },
                _ => return invalid("There is nothing to run against: start the dev server, or give a preview URL."),
            },
        };
        let mut jobs = Vec::new();
        let mut needs_states = false;
        for id in &plans {
            let plan = self.plan(id)?;
            let text = self.lib.spec_text(id).ok_or_else(|| E2eError::Invalid { message: format!("{id} has no spec yet: save the plan first.") })?;
            needs_states |= text.contains(".pyro-studio/playwright/states");
            let dir = self.lib.spec_path(id).parent().map(Path::to_owned).unwrap_or_else(|| self.lib.dir());
            for s in &sizes {
                jobs.push(run::Job { plan: plan.id.clone(), size: s.clone(), spec_text: text.clone(), spec_dir: dir.clone(), fork: None });
            }
        }
        let forks = self.fork_starts(&plans, &target);
        for j in &mut jobs {
            if let Ok(Plan { start: Start::State { id }, .. }) = self.plan(&j.plan) {
                j.fork = forks.get(&id).map(|f| run::JobFork { endpoint: f.endpoint.clone(), profile: f.profile });
            }
        }
        if needs_states {
            run::write_support_files(&self.worktree, &crate::states::Store::open(&self.worktree).all())?;
        }
        let opts = run::RunOptions {
            worktree: self.worktree.clone(),
            data_dir: self.data_dir.clone(),
            pyro_bin: self.pyro_bin()?,
            target,
            concurrency: if req.concurrency == 0 { 4 } else { req.concurrency as usize },
            action_timeout_ms: 4000,
            job_timeout: Duration::from_secs(90),
            retention: *self.retention.lock().unwrap_or_else(|e| e.into_inner()),
        };
        self.cancel.store(false, Ordering::SeqCst);
        let listener = self.listener.read().unwrap_or_else(|e| e.into_inner()).clone();
        let emit = move |e: RunEvent| {
            if let Some(l) = &listener {
                l.run_event(e);
            }
        };
        Ok(run::run(jobs, &opts, &self.cancel, &emit)?)
    }

    /// Stops the run in progress (its jobs are killed).
    pub fn stop(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn runs(&self) -> Vec<RunRecord> {
        self.store().list()
    }

    pub fn run_record(&self, id: &str) -> Option<RunRecord> {
        self.store().get(id)
    }

    // ───────────── recordings ─────────────

    fn recording_dir(&self, r: &RecordingRef) -> Result<PathBuf> {
        let rec = self.store().get(&r.run).ok_or_else(|| E2eError::NotFound { message: format!("No run {}.", r.run) })?;
        let res = rec.results.iter().find(|x| x.plan == r.plan && x.size == r.size).ok_or_else(|| E2eError::NotFound { message: format!("{} did not run at {} in {}.", r.plan, r.size, r.run) })?;
        if !res.recorded {
            return Err(E2eError::NotFound { message: "This job was not recorded.".into() });
        }
        Ok(self.store().recording_dir(&r.run, &res.recording))
    }

    /// The run's steps with status, locator and counts: what the scrubber draws.
    pub fn recorded_run(&self, r: &RecordingRef) -> Result<recording::RecordedRun> {
        Ok(recording::read_run(&self.recording_dir(r)?)?)
    }

    /// Network calls and console messages of the run, each tied to its step.
    pub fn timeline(&self, r: &RecordingRef) -> Result<Timeline> {
        Ok(recording::read_timeline(&self.recording_dir(r)?))
    }

    /// One step: its capture, snapshot (and a `file://` URL to open it in a frame), elements,
    /// and the network and console of that step.
    pub fn step(&self, r: &RecordingRef, n: u32) -> Result<StepDetail> {
        Ok(recording::step_detail(&self.recording_dir(r)?, n)?)
    }

    /// One capture per step, start included (step 0), at the size's device pixels.
    pub fn filmstrip(&self, r: &RecordingRef) -> Result<Vec<Frame>> {
        Ok(recording::filmstrip(&self.recording_dir(r)?)?)
    }

    // ───────────── diagnose and fix ─────────────

    /// Why the plan failed in a run, with the three fixes. `None` when it passed.
    pub fn diagnose(&self, r: &RecordingRef) -> Result<Option<Diagnosis>> {
        let dir = self.recording_dir(r)?;
        let rec = recording::read_run(&dir)?;
        let Some(step) = diagnose::failed_step(&rec) else { return Ok(None) };
        let plan = self.plan(&r.plan)?;
        let code = self.lib.spec_text(&r.plan).and_then(|t| spec::parse(&t)).and_then(|s| s.steps.into_iter().find(|x| x.n as u32 == step.n)).map(|s| s.code).unwrap_or_default();
        let elements = step.a11y.as_ref().map(|f| diagnose::read_elements(&dir.join(f))).unwrap_or_default();
        let tl = recording::read_timeline(&dir);
        // The page at this step in the last run that passed at this size, for "what changed".
        let store = self.store();
        let baseline = store.list().into_iter().skip_while(|x| x.stamp.id != r.run).skip(1).find_map(|x| {
            let res = x.results.iter().find(|y| y.plan == r.plan && y.size == r.size && y.passed && y.recorded)?;
            let d = store.recording_dir(&x.stamp.id, &res.recording);
            let run = recording::read_run(&d).ok()?;
            let st = run.steps.iter().find(|q| q.n == step.n)?;
            Some(diagnose::read_elements(&d.join(st.a11y.as_ref()?)))
        });
        let hist = self.store().history(&r.plan, self.status_window);
        let failures = (hist.iter().filter(|h| !h.2).count() as u32, hist.len() as u32);
        let repo = self.worktree.clone();
        Ok(Some(diagnose::diagnose(&diagnose::Input { plan: &plan, run_id: &r.run, recorded: &rec, step, code: &code, elements: &elements, baseline: baseline.as_deref(), timeline: &tl, repo: Some(&repo), failures })))
    }

    /// Applies *Update test*: the plan's sentence and the step's code.
    pub fn apply_update_test(&self, fix: &UpdateTest) -> Result<()> {
        let mut plan = self.plan(&fix.plan)?;
        let s = plan.steps.get_mut(fix.step as usize - 1).ok_or_else(|| E2eError::NotFound { message: format!("No step {}.", fix.step) })?;
        if s.sentence != fix.old_sentence {
            return invalid("The step changed since the diagnosis: run it again.");
        }
        s.sentence.clone_from(&fix.new_sentence);
        for e in &mut s.expect {
            if let Some(i) = fix.old_sentence.strip_prefix("Click ").zip(fix.new_sentence.strip_prefix("Click ")) {
                *e = e.replace(i.0, i.1);
            }
        }
        self.lib.save(plan, None)?;
        self.lib.set_step_code(&fix.plan, fix.step as usize, &fix.new_code)?;
        self.changed();
        Ok(())
    }

    /// Applies *Mark flaky*: a `flaky` tag and `Flaky:` line in the plan, retries in the spec.
    pub fn mark_flaky(&self, plan: &str, reason: &str, retries: u32) -> Result<()> {
        let mut p = self.plan(plan)?;
        p.flaky = Some(Flaky { reason: reason.trim().to_owned(), retries: retries.max(1) });
        if !p.tags.iter().any(|t| t == "flaky") {
            p.tags.push("flaky".into());
        }
        self.lib.save(p, None)?;
        self.changed();
        Ok(())
    }

    /// Takes the flaky mark off (the tag, the reason and the retries).
    pub fn unmark_flaky(&self, plan: &str) -> Result<()> {
        let mut p = self.plan(plan)?;
        p.flaky = None;
        p.tags.retain(|t| t != "flaky");
        self.lib.save(p, None)?;
        self.changed();
        Ok(())
    }
}

/// Is a sentence compiled well enough to run? (Not `NeedsAi`.)
pub fn runnable(s: &CompiledStep) -> bool {
    s.status != CompileStatus::NeedsAi
}
