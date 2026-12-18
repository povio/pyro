//! What the Swift shell sees of Demos (UniFFI): the library of demos as JSON files, editing, focus
//! tags from a canvas selection, live playback, staleness checks, export for the feature-video
//! skill, one-click render and motion recordings.
//!
//! Two kinds of frames are used:
//! * **Live playback** drives frames of the app's own `States` object (`attach_states`), so the
//!   page shows on the canvas; events carry the `frame` that shows each step.
//! * **Check, export, render and record** need pictures and run on a headless `StatesCore` this
//!   object makes itself over the same worktree (it builds the States once per `prepare`, which
//!   needs `set_app_url`). These calls block (seconds to minutes): call them off the main thread;
//!   progress arrives on `DemoProgress` on that thread.
//!
//! Formats: a demo crosses the boundary as JSON text in the file format of `demos::model`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::demos::check::check;
use crate::demos::export::{export, ExportOptions, Progress, ProgressListener};
use crate::demos::model::{to_file_text, Demo, DemoStatus};
use crate::demos::play::{CoreDemoHost, DemoEvent, DemoFrame, DemoHost, DemoListener, Player, PlayerOptions};
use crate::demos::record::{record_demo, RecordOptions};
use crate::demos::render::{render_demo, Narration, RenderOptions};
use crate::demos::resolve::{resolve_targets, tag_from_selection};
use crate::demos::store::{head_commit, DemoStore, StatusContext};
use crate::engine::{FrameId, Mouse};
use crate::ffi::MouseEvent;
use crate::flows::play::PlayFrame;
use crate::flows::record::PageIo;
use crate::review::capture::Image;
use crate::states::{Phase, StatesCore};
use crate::states_ffi::States;

#[derive(Debug, uniffi::Error)]
pub enum DemosError {
    Failed { message: String },
}

impl std::fmt::Display for DemosError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DemosError::Failed { message } => f.write_str(message),
        }
    }
}
impl std::error::Error for DemosError {}

fn failed(e: impl ToString) -> DemosError {
    DemosError::Failed { message: e.to_string() }
}

/// A row of the library. `status`: `up-to-date`, `stale`, `rendering`, `failed`; `status_since`
/// is the commit of the last render (stale), `status_detail` the reasons joined by newlines (stale) or the message (failed).
#[derive(uniffi::Record)]
pub struct DemoRow {
    pub id: String,
    pub folder: String,
    pub title: String,
    pub description: String,
    pub languages: Vec<String>,
    pub steps: u32,
    pub status: String,
    pub status_since: String,
    pub status_detail: String,
    /// Estimated length per language, `(code, seconds)` as `code=seconds` strings.
    pub lengths: Vec<String>,
    /// Steps whose narration is longer than 20 s in some language (ids).
    pub long_steps: Vec<String>,
}

/// One thing that happened in a live demo. `kind`: `started`, `step-entered` (all the step fields),
/// `action-run` (`index` = which action, `message` = what ran), `focus-problem` (`index` = step,
/// `target`, `outcome` = moved/renamed/lost, `message`), `failed` (`index`, `message`), `finished`.
#[derive(uniffi::Record)]
pub struct DemoEventInfo {
    pub kind: String,
    pub index: u32,
    pub step_id: String,
    pub label: String,
    pub state: String,
    pub page: String,
    /// The frame that shows the page.
    pub frame: u32,
    pub new_frame: bool,
    /// Focus boxes found, CSS px of the page, flat `x, y, w, h` per box.
    pub boxes: Vec<f64>,
    /// `none`, `highlight` or `spotlight`.
    pub overlay: String,
    pub narration: String,
    /// Speaker notes.
    pub notes: String,
    pub seconds: f64,
    pub width: u32,
    pub height: u32,
    pub target: u32,
    pub outcome: String,
    pub message: String,
}

#[uniffi::export(with_foreign)]
pub trait DemoEvents: Send + Sync {
    fn event(&self, event: DemoEventInfo);
}

/// A long job's progress: `stage` is `replay`, `capture`, `write`, `narrate`, `render`, `record` or `done`.
#[derive(uniffi::Record)]
pub struct ProgressInfo {
    pub stage: String,
    pub done: u32,
    pub total: u32,
    pub message: String,
}

#[uniffi::export(with_foreign)]
pub trait DemoProgress: Send + Sync {
    fn progress(&self, progress: ProgressInfo);
}

#[uniffi::export(with_foreign)]
pub trait DemosListener: Send + Sync {
    /// Demos were added, changed or removed on disk (by this object, git or an agent).
    fn demos_changed(&self, ids: Vec<String>);
}

/// One focus target's resolution in the page: `outcome` is `same`, `moved`, `renamed` or `lost`;
/// `via` `key`, `source`, `role-name`, `fuzzy` or `text`; `detail` e.g. `renamed (matched by fallback): "Add" to "Add panda"`.
/// `box_css` is `[x, y, w, h]` (empty when lost); `updated` is the target as JSON, to store with "re-tag".
#[derive(uniffi::Record)]
pub struct TargetInfo {
    pub index: u32,
    pub outcome: String,
    pub via: String,
    pub detail: String,
    pub box_css: Vec<f64>,
    pub updated: String,
}

/// The page size of a demo's stage, CSS px: what a live playback and every capture open frames at.
#[derive(uniffi::Record)]
pub struct StageSize {
    pub width: u32,
    pub height: u32,
}

#[derive(uniffi::Record)]
pub struct CheckInfo {
    pub demo: String,
    pub stale: bool,
    pub reasons: Vec<String>,
    /// The demo's library row as it is now, with the status this check found: no second call is needed.
    pub row: DemoRow,
}

#[derive(uniffi::Record)]
pub struct ExportInfo {
    pub script: String,
    pub shots: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(uniffi::Record)]
pub struct RenderInfo {
    pub script: String,
    /// The MP4s.
    pub outputs: Vec<String>,
    pub seconds: f64,
}

#[derive(uniffi::Record)]
pub struct RecordInfo {
    pub file: String,
    pub frames: u64,
    pub fps: u32,
    pub width: u32,
    pub height: u32,
    pub seconds: f64,
    pub encoder: String,
}

/// A `States` frame as a page to drive (it does not own the frame).
struct StatesIo {
    states: Arc<States>,
    frame: FrameId,
}

impl PageIo for StatesIo {
    fn eval(&self, expression: &str) -> Result<Value, String> {
        let text = self.states.frame_eval(self.frame, expression.to_owned()).map_err(|e| e.to_string())?;
        serde_json::from_str(&text).map_err(|e| format!("the page answered something unreadable: {e}"))
    }
    fn mouse(&self, kind: Mouse, x: f64, y: f64, dx: f64, dy: f64) -> Result<(), String> {
        let event = match kind {
            Mouse::Move => MouseEvent::Move,
            Mouse::Down => MouseEvent::Down,
            Mouse::Up => MouseEvent::Up,
            Mouse::Wheel => MouseEvent::Wheel,
        };
        self.states.frame_mouse(self.frame, event, x, y, dx, dy).map_err(|e| e.to_string())
    }
    fn text(&self, text: &str) -> Result<(), String> {
        self.states.frame_text(self.frame, text.to_owned()).map_err(|e| e.to_string())
    }
    fn key(&self, key: &str) -> Result<(), String> {
        self.states.frame_key(self.frame, key.to_owned()).map_err(|e| e.to_string())
    }
}

/// A frame this module opened on the `States` object: closed when dropped.
struct StatesFrame(StatesIo);

impl PageIo for StatesFrame {
    fn eval(&self, e: &str) -> Result<Value, String> {
        self.0.eval(e)
    }
    fn mouse(&self, kind: Mouse, x: f64, y: f64, dx: f64, dy: f64) -> Result<(), String> {
        self.0.mouse(kind, x, y, dx, dy)
    }
    fn text(&self, t: &str) -> Result<(), String> {
        self.0.text(t)
    }
    fn key(&self, k: &str) -> Result<(), String> {
        self.0.key(k)
    }
}

impl PlayFrame for StatesFrame {
    fn frame_id(&self) -> FrameId {
        self.0.frame
    }
    fn settled(&self, _: std::time::Duration, _: std::time::Duration) -> Option<Image> {
        None
    }
}

impl DemoFrame for StatesFrame {}

impl Drop for StatesFrame {
    fn drop(&mut self) {
        self.0.states.close_frame(self.0.frame);
    }
}

/// Frames of the app's `States` object: they show on the canvas.
struct StatesDemoHost(Arc<States>);

impl DemoHost for StatesDemoHost {
    fn open(&self, state: &str, width: u32, height: u32, scale: f64, frame: FrameId) -> Result<Box<dyn DemoFrame>, String> {
        self.0.open_frame(frame, state.to_owned(), width, height, scale, false, 0.0).map_err(|e| e.to_string())?;
        std::thread::sleep(std::time::Duration::from_millis(150));
        Ok(Box::new(StatesFrame(StatesIo { states: self.0.clone(), frame })))
    }
    fn state_hash(&self, state: &str) -> Option<String> {
        self.0.state_status(state.to_owned()).filter(|s| s.phase == Phase::Ready).map(|s| s.hash)
    }
    fn states(&self) -> std::collections::BTreeSet<String> {
        self.0.list_states().into_iter().map(|s| s.id).collect()
    }
}

struct ToEvents(Arc<dyn DemoEvents>);

impl DemoListener for ToEvents {
    fn event(&self, event: DemoEvent) {
        let blank = DemoEventInfo { kind: String::new(), index: 0, step_id: String::new(), label: String::new(), state: String::new(), page: String::new(), frame: 0, new_frame: false, boxes: Vec::new(), overlay: String::new(), narration: String::new(), notes: String::new(), seconds: 0.0, width: 0, height: 0, target: 0, outcome: String::new(), message: String::new() };
        let info = match event {
            DemoEvent::Started { demo, steps } => DemoEventInfo { kind: "started".into(), index: steps, message: demo, ..blank },
            DemoEvent::StepEntered(s) => DemoEventInfo {
                kind: "step-entered".into(),
                index: s.index,
                step_id: s.id,
                label: s.label,
                state: s.state,
                page: s.page,
                frame: s.frame,
                new_frame: s.new_frame,
                boxes: s.boxes.iter().flatten().copied().collect(),
                overlay: s.overlay.name().into(),
                narration: s.narration,
                notes: s.notes,
                seconds: s.seconds,
                width: s.width,
                height: s.height,
                ..blank
            },
            DemoEvent::ActionRun { index, description } => DemoEventInfo { kind: "action-run".into(), index, message: description, ..blank },
            DemoEvent::FocusProblem { index, target, outcome, detail } => DemoEventInfo { kind: "focus-problem".into(), index, target, outcome, message: detail, ..blank },
            DemoEvent::Failed { index, message } => DemoEventInfo { kind: "failed".into(), index, message, ..blank },
            DemoEvent::Finished => DemoEventInfo { kind: "finished".into(), ..blank },
        };
        self.0.event(info);
    }
}

struct ToProgress(Arc<dyn DemoProgress>);

impl ProgressListener for ToProgress {
    fn progress(&self, p: Progress) {
        self.0.progress(ProgressInfo { stage: p.stage, done: p.done, total: p.total, message: p.message });
    }
}

/// The demos of one workspace.
#[derive(uniffi::Object)]
pub struct Demos {
    worktree: PathBuf,
    pyro: Option<PathBuf>,
    store: DemoStore,
    listener: Mutex<Option<Arc<dyn DemosListener>>>,
    states: Mutex<Option<Arc<States>>>,
    app_url: Mutex<Option<String>>,
    headless: Mutex<Option<Arc<StatesCore>>>,
    player: Mutex<Option<Arc<Player>>>,
    /// How many times building the headless States did work (not every State cached).
    builds: std::sync::atomic::AtomicU32,
}

impl Demos {
    fn changed(&self, ids: Vec<String>) {
        let l = self.listener.lock().unwrap().clone();
        if let (Some(l), false) = (l, ids.is_empty()) {
            l.demos_changed(ids);
        }
    }

    fn demo(&self, id: &str) -> Result<Demo, DemosError> {
        self.store.demo(id).map_err(failed)
    }

    /// The headless host: States built over the worktree against the app URL.
    fn host(&self) -> Result<(Arc<StatesCore>, Arc<dyn DemoHost>), DemosError> {
        let url = self.app_url.lock().unwrap().clone().ok_or_else(|| failed("set_app_url first: the States load the running app"))?;
        let mut g = self.headless.lock().unwrap();
        let core = match g.as_ref() {
            Some(c) => c.clone(),
            None => {
                let c = StatesCore::new(&self.worktree, self.pyro.clone());
                *g = Some(c.clone());
                c
            }
        };
        core.set_app_url(Some(&url));
        core.rescan();
        let built = core.materialize(None);
        if built.iter().any(|s| !s.cached) {
            self.builds.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(bad) = built.iter().find(|s| s.phase != Phase::Ready) {
            return Err(failed(format!("State {:?} is not ready: {}", bad.id, bad.message)));
        }
        Ok((core.clone(), Arc::new(CoreDemoHost::new(core))))
    }

    fn context(&self) -> StatusContext {
        let hashes = self.headless.lock().unwrap().as_ref().map(|c| c.materialize(None).into_iter().filter(|s| s.phase == Phase::Ready).map(|s| (s.id, s.hash)).collect()).unwrap_or_default();
        StatusContext { head: head_commit(&self.worktree), state_hashes: hashes, states: self.states.lock().unwrap().as_ref().map(|s| s.list_states().into_iter().map(|x| x.id).collect()).unwrap_or_default() }
    }
}

fn row(i: crate::demos::store::LibraryItem) -> DemoRow {
    let (status_since, status_detail) = match &i.status {
        DemoStatus::Stale { since, reasons } => (since.clone(), reasons.join("\n")),
        DemoStatus::Failed(m) => (String::new(), m.clone()),
        _ => (String::new(), String::new()),
    };
    DemoRow {
        id: i.id,
        folder: i.folder,
        title: i.title,
        description: i.description,
        languages: i.languages,
        steps: i.steps,
        status: i.status.kind().into(),
        status_since,
        status_detail,
        lengths: i.length.iter().map(|l| format!("{}={:.1}", l.lang, l.seconds)).collect(),
        long_steps: i.length.iter().flat_map(|l| l.long_steps.clone()).collect::<std::collections::BTreeSet<_>>().into_iter().collect(),
    }
}

#[uniffi::export]
impl Demos {
    /// `worktree`: the workspace's folder (demos are files in its `.pyro-studio/demos`). `pyro`:
    /// the `pyro` binary for the headless States (None: `PYRO_BIN`, next to the app).
    #[uniffi::constructor]
    pub fn new(worktree: String, pyro: Option<String>) -> Arc<Demos> {
        Arc::new(Demos {
            store: DemoStore::open(&PathBuf::from(&worktree)),
            worktree: PathBuf::from(worktree),
            pyro: pyro.map(PathBuf::from),
            listener: Mutex::default(),
            states: Mutex::default(),
            app_url: Mutex::default(),
            headless: Mutex::default(),
            player: Mutex::default(),
            builds: std::sync::atomic::AtomicU32::new(0),
        })
    }

    pub fn set_listener(&self, listener: Option<Arc<dyn DemosListener>>) {
        *self.listener.lock().unwrap() = listener;
    }

    /// The workspace's `States` object: live playback opens its frames (they show on the canvas).
    pub fn attach_states(&self, states: Arc<States>) {
        *self.states.lock().unwrap() = Some(states);
    }

    /// The app changed under the headless States (HMR, a new commit): the next check, export, render or record builds the States again.
    pub fn app_changed(&self) {
        if let Some(c) = self.headless.lock().unwrap().as_ref() {
            c.bump_generation();
        }
    }

    /// The running app the headless States load (check, export, render, record).
    pub fn set_app_url(&self, url: Option<String>) {
        *self.app_url.lock().unwrap() = url;
    }

    // ───────────────────────────── library ─────────────────────────────

    /// Library rows, optionally only those matching `query` (title, description, folder, labels, narration).
    pub fn list_demos(&self, query: String, wpm: f64) -> Vec<DemoRow> {
        self.store.library(&query, &self.context(), wpm).into_iter().map(row).collect()
    }

    /// The size the demo's pages open at (its `viewport`; a step's own `size` overrides it, and
    /// each `step-entered` event reports the size of its step). A stage sized from this shows
    /// the page as it will be captured.
    pub fn demo_stage_size(&self, id: String) -> Result<StageSize, DemosError> {
        let d = self.demo(&id)?;
        Ok(StageSize { width: d.viewport.width, height: d.viewport.height })
    }

    pub fn folders(&self) -> Vec<String> {
        self.store.folders()
    }

    pub fn create_folder(&self, folder: String) -> Result<String, DemosError> {
        self.store.create_folder(&folder).map_err(failed)
    }

    pub fn rename_folder(&self, from: String, to: String) -> Result<(), DemosError> {
        self.store.rename_folder(&from, &to).map_err(failed)?;
        self.changed(self.store.list().into_iter().map(|e| e.demo.id).collect());
        Ok(())
    }

    pub fn delete_folder(&self, folder: String) -> Result<(), DemosError> {
        self.store.delete_folder(&folder).map_err(failed)
    }

    /// The demo as JSON text (the file's content).
    pub fn get_demo(&self, id: String) -> Result<String, DemosError> {
        Ok(to_file_text(&self.demo(&id)?))
    }

    pub fn create_demo(&self, title: String, folder: String) -> Result<DemoRow, DemosError> {
        let e = self.store.create(&title, &folder).map_err(failed)?;
        self.changed(vec![e.demo.id.clone()]);
        self.row_of(&e.demo.id)
    }

    /// Replaces a demo with the JSON text (its `id` names which).
    pub fn update_demo(&self, json: String) -> Result<DemoRow, DemosError> {
        let d: Demo = serde_json::from_str(&json).map_err(|e| failed(format!("not a demo: {e}")))?;
        let e = self.store.update(d).map_err(failed)?;
        self.changed(vec![e.demo.id.clone()]);
        self.row_of(&e.demo.id)
    }

    pub fn duplicate_demo(&self, id: String, title: String) -> Result<DemoRow, DemosError> {
        let e = self.store.duplicate(&id, &title).map_err(failed)?;
        self.changed(vec![e.demo.id.clone()]);
        self.row_of(&e.demo.id)
    }

    pub fn move_demo(&self, id: String, folder: String) -> Result<DemoRow, DemosError> {
        self.store.move_to(&id, &folder).map_err(failed)?;
        self.changed(vec![id.clone()]);
        self.row_of(&id)
    }

    pub fn delete_demo(&self, id: String) -> Result<(), DemosError> {
        self.store.delete(&id).map_err(failed)?;
        self.changed(vec![id]);
        Ok(())
    }

    /// Looks for demos changed on disk; the listener hears of them too.
    pub fn rescan(&self) -> Vec<String> {
        let ids = self.store.rescan();
        self.changed(ids.clone());
        ids
    }

    /// Why a file in the demos folder could not be read, `id: reason`.
    pub fn broken(&self) -> Vec<String> {
        self.store.broken().into_iter().map(|(k, v)| format!("{k}: {v}")).collect()
    }

    /// Problems that stop an export (missing narration, unknown State ...); empty when fine.
    pub fn problems(&self, id: String) -> Result<Vec<String>, DemosError> {
        let states: std::collections::BTreeSet<String> = self.states.lock().unwrap().as_ref().map(|s| s.list_states().into_iter().map(|x| x.id).collect()).unwrap_or_default();
        Ok(self.demo(&id)?.problems((!states.is_empty()).then_some(&states)))
    }

    /// The demos whose status is stale ("re-render stale").
    pub fn stale_demos(&self) -> Vec<String> {
        self.store.stale(&self.context())
    }

    // ───────────────────────────── focus tags ─────────────────────────────

    /// A focus target (JSON, the demo file's `focus` entry) for the element `path` names in a
    /// frame of the attached `States` (a canvas selection).
    pub fn tag_from_selection(&self, frame: u32, path: Vec<u32>) -> Result<String, DemosError> {
        let states = self.states.lock().unwrap().clone().ok_or_else(|| failed("attach_states first"))?;
        let t = tag_from_selection(&StatesIo { states, frame }, None, &path).map_err(failed)?;
        serde_json::to_string(&t).map_err(failed)
    }

    /// Finds the focus targets (JSON array) in a frame of the attached `States`: where each is
    /// now and whether it moved, was renamed or is lost. `scale` is the frame's device scale.
    pub fn resolve_focus(&self, frame: u32, focus_json: String, scale: f64) -> Result<Vec<TargetInfo>, DemosError> {
        let states = self.states.lock().unwrap().clone().ok_or_else(|| failed("attach_states first"))?;
        let focus: Vec<crate::demos::FocusTarget> = serde_json::from_str(&focus_json).map_err(|e| failed(format!("not a focus list: {e}")))?;
        let r = resolve_targets(&StatesIo { states, frame }, None, &focus, scale);
        Ok(r.targets.into_iter().map(|t| TargetInfo { index: t.index as u32, outcome: t.outcome.name().into(), via: t.via, detail: t.detail, box_css: t.box_css.map(|b| b.to_vec()).unwrap_or_default(), updated: t.updated.and_then(|u| serde_json::to_string(&u).ok()).unwrap_or_default() }).collect())
    }

    // ───────────────────────────── live playback ─────────────────────────────

    /// Starts demo `id` on the attached `States`: step 1 is entered (its events arrive on
    /// `events`, each with the `frame` showing the page). `lang` picks the narration shown;
    /// `reset_on_step` starts every step on a fresh page. There is no overlay unless the demo or a
    /// step asks for one.
    pub fn play(&self, id: String, lang: String, scale: f64, reset_on_step: bool, events: Arc<dyn DemoEvents>) -> Result<(), DemosError> {
        let states = self.states.lock().unwrap().clone().ok_or_else(|| failed("attach_states first"))?;
        let demo = self.demo(&id)?;
        let opts = PlayerOptions { lang, scale: if scale > 0.0 { scale } else { 1.0 }, reset_on_step, ..PlayerOptions::default() };
        let p = Arc::new(Player::new(Arc::new(StatesDemoHost(states)), demo, opts, Arc::new(ToEvents(events))));
        if let Some(old) = self.player.lock().unwrap().replace(p.clone()) {
            old.close();
        }
        p.start().map(|_| ()).map_err(failed)
    }

    /// The next step (false at the end: `finished` was sent).
    pub fn play_next(&self) -> Result<bool, DemosError> {
        Ok(self.live()?.next().map_err(failed)?.is_some())
    }

    pub fn play_previous(&self) -> Result<bool, DemosError> {
        Ok(self.live()?.previous().map_err(failed)?.is_some())
    }

    pub fn play_jump(&self, step: u32) -> Result<(), DemosError> {
        self.live()?.jump(step as usize).map(|_| ()).map_err(failed)
    }

    /// Finds the focus again after the presenter used the page (the step is announced again).
    pub fn play_refocus(&self) -> Result<(), DemosError> {
        self.live()?.refocus().map(|_| ()).map_err(failed)
    }

    /// Plays on from the current step, staying on each for its duration. Blocks: call it off the
    /// main thread; `play_stop`, `play_next` and `play_previous` from another thread end the wait.
    pub fn play_auto(&self) -> Result<(), DemosError> {
        self.live()?.autoplay().map_err(failed)
    }

    pub fn play_stop(&self) {
        if let Ok(p) = self.live() {
            p.stop();
        }
    }

    /// Ends playback and closes its page.
    pub fn play_close(&self) {
        if let Some(p) = self.player.lock().unwrap().take() {
            p.close();
        }
    }

    // ───────────────────────────── check, export, render, record ─────────────────────────────

    /// Replays the demo and compares it with its last render. The result also feeds the library status.
    pub fn check_demo(&self, id: String, progress: Arc<dyn DemoProgress>) -> Result<CheckInfo, DemosError> {
        let demo = self.demo(&id)?;
        let (_, host) = self.host()?;
        let r = check(&host, &demo, 1.0, &ToProgress(progress)).map_err(failed)?;
        self.store.set_check_result(&id, r.reasons.clone());
        let row = self.row_of(&id)?;
        self.changed(vec![id.clone()]);
        Ok(CheckInfo { demo: id, stale: r.stale, reasons: r.reasons, row })
    }

    /// Writes the feature-video work directory (`script.json`, `shots/`) into `out_dir` and stores
    /// the render fingerprint in the demo. `scale` is the device scale (3 is the skill's).
    pub fn export_demo(&self, id: String, out_dir: String, scale: f64, progress: Arc<dyn DemoProgress>) -> Result<ExportInfo, DemosError> {
        let demo = self.demo(&id)?;
        let (_, host) = self.host()?;
        let mut o = ExportOptions::new(&PathBuf::from(out_dir), &self.worktree);
        o.scale = if scale > 0.0 { scale } else { 3.0 };
        let r = export(&host, &demo, &o, &ToProgress(progress)).map_err(failed)?;
        self.store.mark_rendered(&id, r.rendered.clone()).map_err(failed)?;
        self.changed(vec![id]);
        Ok(ExportInfo { script: r.script.to_string_lossy().into(), shots: r.shots, warnings: r.warnings })
    }

    /// One click: export into `<data_dir>/demos/<id>/work` and run the skill's `render.mjs` (bun).
    /// `narration`: `skill` (edge-tts, needs the network), `silent`, or a program line
    /// `command:<program> <args with {text_file} {lang} {voice} {out}>`. `skill_dir`: the feature-video folder (empty: look for it).
    pub fn render_demo(&self, id: String, data_dir: String, skill_dir: String, narration: String, scale: f64, progress: Arc<dyn DemoProgress>) -> Result<RenderInfo, DemosError> {
        let demo = self.demo(&id)?;
        let (_, host) = self.host()?;
        let provider = match narration.as_str() {
            "" | "skill" => Narration::SkillTts,
            "silent" => Narration::Silent { wpm: 150.0 },
            other => match other.strip_prefix("command:").map(|c| c.split_whitespace().map(str::to_owned).collect::<Vec<_>>()) {
                Some(mut parts) if !parts.is_empty() => Narration::Command { program: parts.remove(0), args: parts },
                _ => return Err(failed("narration is `skill`, `silent` or `command:<program> <args>`")),
            },
        };
        let opts = RenderOptions { skill_dir: (!skill_dir.is_empty()).then(|| PathBuf::from(skill_dir)), narration: provider, ..RenderOptions::default() };
        let progress: Arc<dyn ProgressListener> = Arc::new(ToProgress(progress));
        let r = render_demo(&host, &demo, Some(&self.store), &self.worktree, &PathBuf::from(data_dir), if scale > 0.0 { scale } else { 3.0 }, &opts, &progress).map_err(failed)?;
        self.changed(vec![id]);
        Ok(RenderInfo { script: r.export.script.to_string_lossy().into(), outputs: r.render.outputs.iter().map(|p| p.to_string_lossy().into_owned()).collect(), seconds: r.render.seconds })
    }

    /// Re-renders every stale demo; the ids rendered (a failure stops at that demo).
    pub fn render_stale(&self, data_dir: String, skill_dir: String, narration: String, scale: f64, progress: Arc<dyn DemoProgress>) -> Result<Vec<String>, DemosError> {
        let mut done = Vec::new();
        for id in self.stale_demos() {
            self.render_demo(id.clone(), data_dir.clone(), skill_dir.clone(), narration.clone(), scale, progress.clone())?;
            done.push(id);
        }
        Ok(done)
    }

    /// Records a live motion clip of the demo (frames while its actions play, with a pointer and
    /// click ripples) into `out_file` (MP4, constant `fps`; needs `ffmpeg` on PATH).
    pub fn record_demo(&self, id: String, out_file: String, fps: u32, scale: f64, progress: Arc<dyn DemoProgress>) -> Result<RecordInfo, DemosError> {
        let demo = self.demo(&id)?;
        let (_, host) = self.host()?;
        let mut o = RecordOptions::new(&PathBuf::from(out_file));
        o.fps = if fps > 0 { fps } else { 30 };
        o.scale = if scale > 0.0 { scale } else { 1.0 };
        let r = record_demo(&host, &demo, &o, &ToProgress(progress)).map_err(failed)?;
        Ok(RecordInfo { file: r.file.to_string_lossy().into(), frames: r.frames, fps: r.fps, width: r.width, height: r.height, seconds: r.seconds, encoder: r.encoder })
    }

    /// How many times the headless States were built (a call that found them all cached does not count).
    pub fn headless_builds(&self) -> u32 {
        self.builds.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Stops the headless States (the app is closing the workspace).
    pub fn shutdown(&self) {
        self.play_close();
        if let Some(c) = self.headless.lock().unwrap().take() {
            c.shutdown();
        }
    }
}

impl Demos {
    fn live(&self) -> Result<Arc<Player>, DemosError> {
        self.player.lock().unwrap().clone().ok_or_else(|| failed("no demo is playing"))
    }

    fn row_of(&self, id: &str) -> Result<DemoRow, DemosError> {
        self.store.library("", &self.context(), 0.0).into_iter().find(|i| i.id == id).map(row).ok_or_else(|| failed(format!("no demo {id:?}")))
    }
}
