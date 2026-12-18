//! What the Swift shell sees of Pyro E2E for QA (UniFFI): the plan library, sentences compiled
//! to code, runs, recordings, diagnosis and fixes of one workspace. The logic is `e2e::E2eCore`.
//!
//! Calls that run tests (`run`, `draft`, `compile_with_ai`, `compile_plan`) block until done:
//! call them off the main thread. `run` reports through `E2eListener::run_event` on background
//! threads (`Started`, `JobStarted`, `StepDone` for live progress, `JobFinished`, `Finished`).
//!
//! UI model, in the words of the plan view:
//! * library: `list` / `folders` / `statuses` (pass, fail, flaky with `failure_rate`);
//! * a plan: `plan` (the words) next to `steps` (each sentence with its code, `state` showing
//!   drift: `SentenceChanged`, `CodeEdited`, `Conflict`, and `unresolved` / `needs_ai` marks);
//! * scrub: `recorded_run` and `filmstrip` give one frame per step (step 0 is the start), the
//!   PNG at device pixels; `step` gives the snapshot to open in a frame (`snapshot_url`, no app
//!   needed), the network calls and console messages of that step; `timeline` the whole run;
//! * fix: `diagnose` returns the cause and three fixes as data: `update_test` (apply with
//!   `apply_update_test`), `fix_app` (hand its `text` and `note` to `Assistant.ask_as_variant`),
//!   `mark_flaky` (apply with `mark_flaky`).

use std::path::PathBuf;
use std::sync::Arc;

use crate::e2e::compile::CompiledStep;
use crate::e2e::diagnose::{Diagnosis, UpdateTest};
use crate::e2e::draft::{Draft, DraftSource, Drafter};
use crate::e2e::plan::{Plan, Start};
use crate::e2e::recording::{Frame, RecordedRun, StepDetail, Timeline};
use crate::e2e::run::{PlanStatus, RunRecord, RunTarget};
use crate::e2e::spec::SyncState;
use crate::e2e::store::{PlanEntry, StepView};
use crate::e2e::{E2eCore, E2eError, E2eListener, RecordingRef, RunRequest};
use crate::flows::record::PageIo;

/// The live page of the canvas, for resolving names while sentences are compiled: answers a
/// script's JSON result and takes input. `eval` returns `None` when the page cannot answer.
#[uniffi::export(with_foreign)]
pub trait E2eLivePage: Send + Sync {
    fn eval(&self, expression: String) -> Option<String>;
    fn click(&self, kind: u32, x: f64, y: f64);
    fn text(&self, text: String);
    fn key(&self, key: String);
}

struct Page(Arc<dyn E2eLivePage>);

impl PageIo for Page {
    fn eval(&self, expression: &str) -> Result<serde_json::Value, String> {
        match self.0.eval(expression.to_owned()) {
            None => Err("the page did not answer".into()),
            Some(t) if t == "undefined" => Ok(serde_json::Value::Null),
            Some(t) => serde_json::from_str(&t).map_err(|e| format!("unreadable answer: {e}")),
        }
    }
    fn mouse(&self, kind: crate::engine::Mouse, x: f64, y: f64, _dx: f64, _dy: f64) -> Result<(), String> {
        self.0.click(kind as u32, x, y);
        Ok(())
    }
    fn text(&self, text: &str) -> Result<(), String> {
        self.0.text(text.to_owned());
        Ok(())
    }
    fn key(&self, key: &str) -> Result<(), String> {
        self.0.key(key.to_owned());
        Ok(())
    }
}

/// The assistant, as far as drafting needs: ask one question, get the answer text.
#[uniffi::export(with_foreign)]
pub trait E2eDrafter: Send + Sync {
    fn complete(&self, prompt: String) -> Result<String, E2eError>;
}

struct Foreign(Arc<dyn E2eDrafter>);

impl Drafter for Foreign {
    fn complete(&self, prompt: &str) -> Result<String, String> {
        self.0.complete(prompt.to_owned()).map_err(|e| e.message().to_owned())
    }
}

#[derive(uniffi::Object)]
pub struct E2e {
    core: Arc<E2eCore>,
}

type R<T> = Result<T, E2eError>;

#[uniffi::export]
impl E2e {
    /// `worktree`: the workspace's folder. `data_dir`: where run history is kept (not in the
    /// repository). `pyro`: the `pyro` binary; None finds it.
    #[uniffi::constructor]
    pub fn new(worktree: String, data_dir: String, pyro: Option<String>) -> Arc<E2e> {
        Arc::new(E2e { core: E2eCore::new(&PathBuf::from(worktree), &PathBuf::from(data_dir), pyro.map(PathBuf::from)) })
    }

    /// The workspace's `States` object: a plan that starts from a State then runs from a fork of the
    /// State's profile on its fork server (the run builds the State first) instead of replaying its
    /// set-up in every test. Without it, or when the run's target is not the States' app URL, plans
    /// replay their set-up as before.
    pub fn attach_states(&self, states: Arc<crate::states_ffi::States>) {
        self.core.attach_states(states.core());
    }

    pub fn set_listener(&self, listener: Option<Arc<dyn E2eListener>>) {
        self.core.set_listener(listener);
    }

    /// The assistant used for `draft` and `compile_with_ai` (a read-only thread per question).
    pub fn set_drafter(&self, drafter: Option<Arc<dyn E2eDrafter>>) {
        self.core.set_drafter(drafter.map(|d| Arc::new(Foreign(d)) as Arc<dyn Drafter>));
    }

    /// What runs go against by default: the workspace's dev server, or its pull request's preview.
    pub fn set_dev_url(&self, url: Option<String>) {
        self.core.set_dev_url(url);
    }

    pub fn set_preview_url(&self, url: Option<String>) {
        self.core.set_preview_url(url);
    }

    /// Runs kept per plan (default 20).
    pub fn set_retention(&self, n: u32) {
        self.core.set_retention(n);
    }

    // ── library ──

    /// Plans matching every word of `query` and every tag, in `folder` and below.
    pub fn list(&self, query: String, tags: Vec<String>, folder: Option<String>) -> Vec<PlanEntry> {
        self.core.list(&query, &tags, folder.as_deref())
    }

    pub fn folders(&self) -> Vec<String> {
        self.core.folders()
    }

    pub fn rescan(&self) -> Vec<PlanEntry> {
        self.core.rescan()
    }

    pub fn statuses(&self) -> Vec<PlanStatus> {
        self.core.statuses()
    }

    pub fn status(&self, id: String) -> PlanStatus {
        self.core.status(&id)
    }

    pub fn plan(&self, id: String) -> R<Plan> {
        self.core.plan(&id)
    }

    pub fn steps(&self, id: String) -> R<Vec<StepView>> {
        self.core.steps(&id)
    }

    /// The plan as Markdown text (what is on disk).
    pub fn plan_text(&self, id: String) -> R<String> {
        Ok(self.core.plan(&id)?.print())
    }

    pub fn spec_text(&self, id: String) -> Option<String> {
        self.core.spec_text(&id)
    }

    pub fn create_plan(&self, folder: String, title: String, description: String, start: Start, tags: Vec<String>, sentences: Vec<String>) -> R<Plan> {
        self.core.create_plan(&folder, &title, &description, start, tags, sentences)
    }

    /// Saves the plan and syncs its code: steps whose sentence changed are compiled again, hand
    /// edits are kept. The sync state of each step after.
    pub fn save_plan(&self, plan: Plan) -> R<Vec<SyncState>> {
        self.core.save_plan(plan, None)
    }

    /// Like `save_plan`, resolving names against the live page of a frame.
    pub fn save_plan_live(&self, plan: Plan, page: Arc<dyn E2eLivePage>) -> R<Vec<SyncState>> {
        self.core.save_plan(plan, Some(&Page(page)))
    }

    pub fn delete_plan(&self, id: String) -> R<()> {
        self.core.delete_plan(&id)
    }

    pub fn rename_plan(&self, id: String, new_id: String) -> R<Plan> {
        self.core.rename_plan(&id, &new_id)
    }

    /// Keeps the hand edit of a step as the code for its sentence.
    pub fn accept_edit(&self, id: String, step: u32) -> R<()> {
        self.core.accept_edit(&id, step)
    }

    // ── compile and draft ──

    pub fn compile_sentence(&self, sentence: String, expect: Vec<String>) -> CompiledStep {
        self.core.compile_sentence(&sentence, &expect, None)
    }

    /// Compiles the plan again from its sentences (hand edits included) and rewrites the spec;
    /// with a live page, names are checked against it and the steps are performed on it.
    pub fn compile_plan(&self, id: String, page: Option<Arc<dyn E2eLivePage>>) -> R<Vec<CompiledStep>> {
        match page {
            Some(p) => self.core.compile_plan(&id, Some(&Page(p))),
            None => self.core.compile_plan(&id, None),
        }
    }

    /// An AI draft of a plan from a description, acceptance criteria, a flow or a demo (not saved).
    pub fn draft(&self, source: DraftSource, folder: String) -> R<Draft> {
        self.core.draft(&source, &folder)
    }

    /// A plan from a flow, without AI (not saved).
    pub fn draft_from_flow(&self, flow: String, folder: String) -> R<Plan> {
        self.core.draft_from_flow(&flow, &folder)
    }

    /// Has the assistant write the code of a step the compiler refused; checked, then saved.
    pub fn compile_with_ai(&self, id: String, step: u32) -> R<CompiledStep> {
        self.core.compile_with_ai(&id, step)
    }

    // ── run ──

    /// Runs plans (one, a folder, a tag or all) in the sizes, in parallel. Blocks until done.
    pub fn run(&self, request: RunRequest) -> R<RunRecord> {
        self.core.run(&request)
    }

    pub fn stop(&self) {
        self.core.stop();
    }

    /// Finished runs, newest first, each stamped with branch, commit, dirty flag, target, sizes
    /// and Pyro version.
    pub fn runs(&self) -> Vec<RunRecord> {
        self.core.runs()
    }

    pub fn run_record(&self, id: String) -> Option<RunRecord> {
        self.core.run_record(&id)
    }

    pub fn custom_target(&self, url: String) -> RunTarget {
        RunTarget { kind: crate::e2e::run::TargetKind::Custom, url }
    }

    // ── recordings ──

    pub fn recorded_run(&self, r: RecordingRef) -> R<RecordedRun> {
        self.core.recorded_run(&r)
    }

    pub fn timeline(&self, r: RecordingRef) -> R<Timeline> {
        self.core.timeline(&r)
    }

    pub fn step(&self, r: RecordingRef, n: u32) -> R<StepDetail> {
        self.core.step(&r, n)
    }

    pub fn filmstrip(&self, r: RecordingRef) -> R<Vec<Frame>> {
        self.core.filmstrip(&r)
    }

    // ── diagnose and fix ──

    pub fn diagnose(&self, r: RecordingRef) -> R<Option<Diagnosis>> {
        self.core.diagnose(&r)
    }

    pub fn apply_update_test(&self, fix: UpdateTest) -> R<()> {
        self.core.apply_update_test(&fix)
    }

    pub fn mark_flaky(&self, plan: String, reason: String, retries: u32) -> R<()> {
        self.core.mark_flaky(&plan, &reason, retries)
    }

    pub fn unmark_flaky(&self, plan: String) -> R<()> {
        self.core.unmark_flaky(&plan)
    }
}
