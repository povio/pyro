//! What the Swift shell sees of Flows (UniFFI): the flows of a workspace as JSON files, recording
//! steps from the canvas, playing a flow through frames, exporting Playwright tests.
//!
//! `Flows` is built over the `States` object of the same workspace and uses only its public
//! methods (`open_frame`, `frame_eval`, `frame_mouse`, `list_states`, `get_state` ...), so its
//! frames are `States` frames: they show on the canvas and the shell can snapshot them.
//!
//! Recording: while a State frame is in Interact mode the shell calls `record_mouse`,
//! `record_text` or `record_key` **before** forwarding the same event with `States.frame_*`.
//! `record_finish` ends the recording and returns the steps (JSON, the State model's `steps`);
//! `record_save_as_state` makes a derived State of them; `record_link` makes a link.
//!
//! Play blocks until the flow is done (seconds): call it off the main thread. Its events arrive
//! on that thread; each carries the `frame` that shows the page, so the canvas can animate the walk
//! and snapshot the frame (`Review.capture_surface_png`) at each event.
//!
//! Formats: a flow crosses the boundary as JSON text in the file format of `flows::model`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::engine::{FrameId, Mouse};
use crate::ffi::MouseEvent;
use crate::flows::model::{to_file_text, Flow, Link};
use crate::flows::play::{self, PlayEvent, PlayFrame, PlayHost, PlayListener, PlayOptions};
use crate::flows::record::{link_from_steps, PageIo, Recorder};
use crate::flows::store::FlowStore;
use crate::review::capture::Image;
use crate::states::model::{State, Step};
use crate::states_ffi::States;

#[derive(Debug, uniffi::Error)]
pub enum FlowsError {
    Failed { message: String },
}

impl std::fmt::Display for FlowsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FlowsError::Failed { message } => f.write_str(message),
        }
    }
}
impl std::error::Error for FlowsError {}

fn failed(e: impl ToString) -> FlowsError {
    FlowsError::Failed { message: e.to_string() }
}

/// A flow in a list.
#[derive(uniffi::Record)]
pub struct FlowInfo {
    pub id: String,
    pub name: String,
    pub start: String,
    pub nodes: u32,
    pub links: u32,
    pub notes: String,
}

fn info(f: &Flow) -> FlowInfo {
    FlowInfo { id: f.id.clone(), name: f.name.clone(), start: f.start.clone(), nodes: f.nodes.len() as u32, links: f.links.len() as u32, notes: f.notes.clone() }
}

/// A problem with a flow. `kind`: `no-start`, `dangling-state`, `dangling-node`, `unreachable`,
/// `duplicate-node`, `duplicate-link`, `bad-link`.
#[derive(uniffi::Record)]
pub struct FlowIssue {
    pub kind: String,
    /// The State id or link id it is about.
    pub subject: String,
    pub message: String,
}

/// One thing that happened while a flow played. `kind`: `node-entered` (`node`, `link` when a link
/// led here, `frame`), `step-run` (`link`, `index`, `message` = what ran, `frame`), `mismatch`
/// (`link`, `node` = the State expected, `message`), `failed` (`link`, `message`), `captured`
/// (`node`, `file`), `done` (`ok`). Fields that do not apply are empty or zero.
#[derive(uniffi::Record)]
pub struct PlayEventInfo {
    pub kind: String,
    pub node: String,
    pub link: String,
    pub frame: u32,
    pub index: u32,
    pub message: String,
    pub file: String,
    pub ok: bool,
}

/// A box in a frame's CSS px.
#[derive(uniffi::Record)]
pub struct ElementBox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[uniffi::export(with_foreign)]
pub trait PlayEvents: Send + Sync {
    fn event(&self, event: PlayEventInfo);
}

#[uniffi::export(with_foreign)]
pub trait FlowsListener: Send + Sync {
    /// Flows were added, changed or removed on disk (by this object, git or an agent).
    fn flows_changed(&self, ids: Vec<String>);
}

#[derive(uniffi::Record)]
pub struct PlayMismatch {
    pub link: String,
    pub expected_state: String,
    pub detail: String,
    pub similarity: f64,
}

#[derive(uniffi::Record)]
pub struct PlayResult {
    pub ok: bool,
    pub visited: Vec<String>,
    pub links_played: Vec<String>,
    pub steps_run: u32,
    pub mismatches: Vec<PlayMismatch>,
    /// `(link, message)` as `link: message` lines.
    pub failures: Vec<String>,
}

fn event_info(e: PlayEvent) -> PlayEventInfo {
    let blank = PlayEventInfo { kind: String::new(), node: String::new(), link: String::new(), frame: 0, index: 0, message: String::new(), file: String::new(), ok: false };
    match e {
        PlayEvent::NodeEntered { node, link, frame } => PlayEventInfo { kind: "node-entered".into(), node, link: link.unwrap_or_default(), frame, ..blank },
        PlayEvent::StepRun { link, index, description, frame } => PlayEventInfo { kind: "step-run".into(), link, index, message: description, frame, ..blank },
        PlayEvent::Mismatch { link, expected, detail } => PlayEventInfo { kind: "mismatch".into(), link, node: expected, message: detail, ..blank },
        PlayEvent::Failed { link, message } => PlayEventInfo { kind: "failed".into(), link, message, ..blank },
        PlayEvent::Captured { node, link, step, file } => PlayEventInfo { kind: "captured".into(), node, link: link.unwrap_or_default(), index: step.unwrap_or(0), file, ..blank },
        PlayEvent::Done { ok } => PlayEventInfo { kind: "done".into(), ok, ..blank },
    }
}

struct ToEvents(Arc<dyn PlayEvents>);

impl PlayListener for ToEvents {
    fn event(&self, event: PlayEvent) {
        self.0.event(event_info(event));
    }
}

/// A `States` frame as a page to drive (it does not own the frame).
struct StatesPage {
    states: Arc<States>,
    frame: FrameId,
}

/// A frame this module opened: closed when dropped. Every call fails once `stop` is set (`Flows.play_stop`),
/// which ends the play at its next step.
struct StatesFrame(StatesPage, Arc<AtomicBool>);

impl StatesFrame {
    fn check(&self) -> Result<(), String> {
        if self.1.load(Ordering::SeqCst) {
            Err("stopped".into())
        } else {
            Ok(())
        }
    }
}

impl PageIo for StatesFrame {
    fn eval(&self, e: &str) -> Result<Value, String> {
        self.check()?;
        self.0.eval(e)
    }
    fn mouse(&self, kind: Mouse, x: f64, y: f64, dx: f64, dy: f64) -> Result<(), String> {
        self.check()?;
        self.0.mouse(kind, x, y, dx, dy)
    }
    fn text(&self, t: &str) -> Result<(), String> {
        self.check()?;
        self.0.text(t)
    }
    fn key(&self, k: &str) -> Result<(), String> {
        self.check()?;
        self.0.key(k)
    }
}

impl PageIo for StatesPage {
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

impl PlayFrame for StatesFrame {
    fn frame_id(&self) -> FrameId {
        self.0.frame
    }
    fn settled(&self, _: std::time::Duration, _: std::time::Duration) -> Option<Image> {
        None
    }
}

impl Drop for StatesFrame {
    fn drop(&mut self) {
        self.0.states.close_frame(self.0.frame);
    }
}

struct StatesHost(Arc<States>, Arc<AtomicBool>);

impl PlayHost for StatesHost {
    fn open(&self, state: &str, width: u32, height: u32, scale: f64, frame: FrameId) -> Result<Box<dyn PlayFrame>, String> {
        if self.1.load(Ordering::SeqCst) {
            return Err("stopped".into());
        }
        self.0.open_frame(frame, state.to_owned(), width, height, scale, false, 0.0).map_err(|e| e.to_string())?;
        // The first pixels arrive at once; give the page its first paint.
        std::thread::sleep(std::time::Duration::from_millis(150));
        Ok(Box::new(StatesFrame(StatesPage { states: self.0.clone(), frame }, self.1.clone())))
    }
}

/// The flows of one workspace.
#[derive(uniffi::Object)]
pub struct Flows {
    worktree: PathBuf,
    store: FlowStore,
    states: Arc<States>,
    recorders: Mutex<HashMap<u32, Recorder>>,
    listener: Mutex<Option<Arc<dyn FlowsListener>>>,
    next_frame: AtomicU32,
    stop: Arc<AtomicBool>,
}

impl Flows {
    fn changed(&self, ids: Vec<String>) {
        let l = self.listener.lock().unwrap().clone();
        if let (Some(l), false) = (l, ids.is_empty()) {
            l.flows_changed(ids);
        }
    }

    fn flow(&self, id: &str) -> Result<Flow, FlowsError> {
        self.store.get(id).ok_or_else(|| failed(format!("no flow {id:?}")))
    }

    fn state_ids(&self) -> std::collections::BTreeSet<String> {
        self.states.list_states().into_iter().map(|s| s.id).collect()
    }

    fn all_states(&self) -> HashMap<String, State> {
        self.states.list_states().into_iter().filter_map(|s| self.states.get_state(s.id.clone()).ok().and_then(|j| serde_json::from_str::<State>(&j).ok()).map(|st| (s.id, st))).collect()
    }

    fn page(&self, frame: u32) -> StatesPage {
        StatesPage { states: self.states.clone(), frame }
    }

    fn with_recorder<T>(&self, frame: u32, f: impl FnOnce(&mut Recorder, &StatesPage) -> T) -> Result<T, FlowsError> {
        let page = self.page(frame);
        let mut g = self.recorders.lock().unwrap();
        let rec = g.get_mut(&frame).ok_or_else(|| failed(format!("frame {frame} is not recording")))?;
        Ok(f(rec, &page))
    }
}

#[uniffi::export]
impl Flows {
    /// `worktree`: the workspace's folder (flows are files in its `.pyro-studio/flows`). `states`:
    /// the workspace's `States` object, whose frames recording and playing use.
    #[uniffi::constructor]
    pub fn new(worktree: String, states: Arc<States>) -> Arc<Flows> {
        Arc::new(Flows { store: FlowStore::open(&PathBuf::from(&worktree)), worktree: PathBuf::from(worktree), states, recorders: Mutex::default(), listener: Mutex::default(), next_frame: AtomicU32::new(0x4000_0000), stop: Arc::default() })
    }

    pub fn set_listener(&self, listener: Option<Arc<dyn FlowsListener>>) {
        *self.listener.lock().unwrap() = listener;
    }

    // ───────────────────────────── flows ─────────────────────────────

    pub fn list_flows(&self) -> Vec<FlowInfo> {
        self.store.list().iter().map(info).collect()
    }

    /// The flow as JSON text (the file's content).
    pub fn get_flow(&self, id: String) -> Result<String, FlowsError> {
        Ok(to_file_text(&self.flow(&id)?))
    }

    pub fn create_flow(&self, name: String) -> Result<FlowInfo, FlowsError> {
        let f = self.store.create(&name).map_err(failed)?;
        self.changed(vec![f.id.clone()]);
        Ok(info(&f))
    }

    /// Replaces a flow with the JSON text (its `id` names which).
    pub fn update_flow(&self, json: String) -> Result<FlowInfo, FlowsError> {
        let f: Flow = serde_json::from_str(&json).map_err(|e| failed(format!("not a flow: {e}")))?;
        let f = self.store.update(f).map_err(failed)?;
        self.changed(vec![f.id.clone()]);
        Ok(info(&f))
    }

    pub fn rename_flow(&self, id: String, name: String) -> Result<FlowInfo, FlowsError> {
        let f = self.store.rename(&id, &name).map_err(failed)?;
        self.changed(vec![id]);
        Ok(info(&f))
    }

    pub fn duplicate_flow(&self, id: String, name: String) -> Result<FlowInfo, FlowsError> {
        let f = self.store.duplicate(&id, &name).map_err(failed)?;
        self.changed(vec![f.id.clone()]);
        Ok(info(&f))
    }

    pub fn delete_flow(&self, id: String) -> Result<(), FlowsError> {
        self.store.delete(&id).map_err(failed)?;
        self.changed(vec![id]);
        Ok(())
    }

    /// Looks for flows changed on disk; the listener hears of them too.
    pub fn rescan(&self) -> Vec<String> {
        let ids = self.store.rescan();
        self.changed(ids.clone());
        ids
    }

    /// The flows that have State `state` as a node.
    pub fn flows_using(&self, state: String) -> Vec<String> {
        self.store.using(&state)
    }

    pub fn add_node(&self, flow: String, state: String, x: f64, y: f64) -> Result<(), FlowsError> {
        let mut f = self.flow(&flow)?;
        f.add_node(&state, x, y);
        self.store.update(f).map_err(failed)?;
        self.changed(vec![flow]);
        Ok(())
    }

    pub fn place_node(&self, flow: String, state: String, x: f64, y: f64) -> Result<(), FlowsError> {
        let mut f = self.flow(&flow)?;
        if !f.place(&state, x, y) {
            return Err(failed(format!("{state:?} is not a node of {flow:?}")));
        }
        self.store.update(f).map_err(failed)?;
        Ok(())
    }

    /// Auto layout: forgets every node's saved place; the canvas lays the nodes out in layers again.
    pub fn reset_layout(&self, flow: String) -> Result<(), FlowsError> {
        let mut f = self.flow(&flow)?;
        f.reset_layout();
        self.store.update(f).map_err(failed)?;
        self.changed(vec![flow]);
        Ok(())
    }

    pub fn remove_node(&self, flow: String, state: String) -> Result<(), FlowsError> {
        let mut f = self.flow(&flow)?;
        f.remove_node(&state);
        self.store.update(f).map_err(failed)?;
        self.changed(vec![flow]);
        Ok(())
    }

    /// Adds a link (JSON text of a link; `id` may be empty). Returns its id.
    pub fn add_link(&self, flow: String, link_json: String) -> Result<String, FlowsError> {
        let link: Link = serde_json::from_str(&link_json).map_err(|e| failed(format!("not a link: {e}")))?;
        let id = self.store.add_link(&flow, link).map_err(failed)?;
        self.changed(vec![flow]);
        Ok(id)
    }

    pub fn remove_link(&self, flow: String, link: String) -> Result<(), FlowsError> {
        let mut f = self.flow(&flow)?;
        if !f.remove_link(&link) {
            return Err(failed(format!("no link {link:?}")));
        }
        self.store.update(f).map_err(failed)?;
        self.changed(vec![flow]);
        Ok(())
    }

    /// What is wrong with the flow against the States that exist now (empty: nothing).
    pub fn validate_flow(&self, id: String) -> Result<Vec<FlowIssue>, FlowsError> {
        let ids = self.state_ids();
        Ok(self
            .store
            .validate(&id, &ids)
            .map_err(failed)?
            .into_iter()
            .map(|i| FlowIssue { kind: format!("{:?}", i.kind).chars().enumerate().flat_map(|(n, c)| if c.is_uppercase() && n > 0 { vec!['-', c.to_ascii_lowercase()] } else { vec![c.to_ascii_lowercase()] }).collect(), subject: i.subject, message: i.message })
            .collect())
    }

    // ───────────────────────────── locate ─────────────────────────────

    /// The locator (a link's `element`, JSON) of the element at (`x`, `y`) in `frame`, in the order the
    /// recorder prefers; empty when nothing is there.
    pub fn locate(&self, frame: u32, x: f64, y: f64) -> Result<String, FlowsError> {
        let v = self.page(frame).eval(&crate::flows::script::call(&format!("at({x}, {y})"))).map_err(failed)?;
        let v = match v {
            Value::String(s) => serde_json::from_str::<Value>(&s).unwrap_or(Value::Null),
            other => other,
        };
        match v.get("target") {
            Some(t) => Ok(t.to_string()),
            None => Ok(String::new()),
        }
    }

    /// Where the element of link `link` of `flow` is in `frame` (the frame showing the link's source State),
    /// without moving the page; `None` when the page has no such element.
    pub fn link_box(&self, frame: u32, flow: String, link: String) -> Result<Option<ElementBox>, FlowsError> {
        let f = self.flow(&flow)?;
        let l = f.links.iter().find(|l| l.id == link).ok_or_else(|| failed(format!("no link {link:?}")))?;
        let t = crate::flows::script::target_json(&l.element);
        let js = format!(
            "(() => {{ const F = {lib}; const sx = scrollX, sy = scrollY; const c = F.center({t}); if (!c) return JSON.stringify(null); const px = scrollX, py = scrollY; const el = document.elementFromPoint(c.x, c.y); const r = (el || document.body).getBoundingClientRect(); scrollTo(sx, sy); return JSON.stringify({{x: r.x + px - sx, y: r.y + py - sy, width: r.width, height: r.height}}); }})()",
            lib = crate::flows::script::LIB
        );
        let v = self.page(frame).eval(&js).map_err(failed)?;
        let v = match v {
            Value::String(s) => serde_json::from_str::<Value>(&s).unwrap_or(Value::Null),
            other => other,
        };
        let n = |k: &str| v.get(k).and_then(Value::as_f64);
        Ok(match (n("x"), n("y"), n("width"), n("height")) {
            (Some(x), Some(y), Some(width), Some(height)) => Some(ElementBox { x, y, width, height }),
            _ => None,
        })
    }

    // ───────────────────────────── record ─────────────────────────────

    /// Starts recording on `frame` (a State frame in Interact mode).
    pub fn record_start(&self, frame: u32) -> Result<(), FlowsError> {
        let mut rec = Recorder::new();
        rec.start(&self.page(frame));
        self.recorders.lock().unwrap().insert(frame, rec);
        Ok(())
    }

    /// A pointer event, **before** `States.frame_mouse` forwards it.
    pub fn record_mouse(&self, frame: u32, event: MouseEvent, x: f64, y: f64) -> Result<(), FlowsError> {
        let kind = match event {
            MouseEvent::Move => Mouse::Move,
            MouseEvent::Down => Mouse::Down,
            MouseEvent::Up => Mouse::Up,
            MouseEvent::Wheel => Mouse::Wheel,
        };
        self.with_recorder(frame, |r, p| r.mouse(p, kind, x, y))
    }

    pub fn record_text(&self, frame: u32, text: String) -> Result<(), FlowsError> {
        self.with_recorder(frame, |r, p| r.text(p, &text))
    }

    pub fn record_key(&self, frame: u32, key: String) -> Result<(), FlowsError> {
        self.with_recorder(frame, |r, p| r.key(p, &key))
    }

    /// The steps recorded so far (JSON array in the State model's `steps` format), without ending.
    pub fn record_steps(&self, frame: u32) -> Result<String, FlowsError> {
        self.with_recorder(frame, |r, _| serde_json::to_string_pretty(&r.steps()).unwrap_or_default())
    }

    /// Ends the recording and returns its steps (JSON). The recorder is gone; a new `record_start` begins again.
    pub fn record_finish(&self, frame: u32) -> Result<String, FlowsError> {
        let steps = self.with_recorder(frame, |r, p| {
            r.finish(p);
            r.steps()
        })?;
        self.recorders.lock().unwrap().remove(&frame);
        serde_json::to_string_pretty(&steps).map_err(failed)
    }

    pub fn record_cancel(&self, frame: u32) {
        self.recorders.lock().unwrap().remove(&frame);
    }

    /// "Save as State": a new State derived from `base` (the frame's State) with `steps` (the JSON
    /// `record_finish` returned). The new State's id; materialize it to open it.
    pub fn save_steps_as_state(&self, base: String, name: String, steps_json: String) -> Result<String, FlowsError> {
        let steps: Vec<Step> = serde_json::from_str(&steps_json).map_err(|e| failed(format!("not steps: {e}")))?;
        if steps.is_empty() {
            return Err(failed("nothing was recorded"));
        }
        let created = self.states.create_state(name, Some(base)).map_err(failed)?;
        let json = self.states.get_state(created.id.clone()).map_err(failed)?;
        let mut s: State = serde_json::from_str(&json).map_err(failed)?;
        s.steps = steps;
        self.states.update_state(crate::states::model::to_file_text(&s)).map_err(failed)?;
        Ok(created.id)
    }

    /// A link from recorded steps (JSON): the first is the action on its element, the rest happen between.
    /// Returns the link as JSON for `add_link`.
    pub fn link_from_steps(&self, from: String, to: String, steps_json: String) -> Result<String, FlowsError> {
        let steps: Vec<Step> = serde_json::from_str(&steps_json).map_err(|e| failed(format!("not steps: {e}")))?;
        let link = link_from_steps("", &from, &to, &steps).ok_or_else(|| failed("the recording does not start with an action on an element"))?;
        serde_json::to_string_pretty(&link).map_err(failed)
    }

    // ───────────────────────────── play ─────────────────────────────

    /// Plays the flow in frames of `width` x `height` CSS px (they are `States` frames, ids from
    /// `first_frame` up; the States must be materialized). Blocks until done.
    pub fn play(&self, id: String, width: u32, height: u32, scale: f64, first_frame: Option<u32>, events: Arc<dyn PlayEvents>) -> Result<PlayResult, FlowsError> {
        let flow = self.flow(&id)?;
        let first = first_frame.unwrap_or_else(|| self.next_frame.fetch_add(1000, Ordering::SeqCst));
        let opts = PlayOptions { width, height, scale, first_frame: first, capture_dir: None, ..PlayOptions::default() };
        self.stop.store(false, Ordering::SeqCst);
        let r = play::play(&StatesHost(self.states.clone(), self.stop.clone()), &flow, &opts, &ToEvents(events)).map_err(failed)?;
        Ok(PlayResult {
            ok: r.ok(),
            visited: r.visited.clone(),
            links_played: r.links_played.clone(),
            steps_run: r.steps_run,
            mismatches: r.mismatches.iter().map(|m| PlayMismatch { link: m.link.clone(), expected_state: m.expected.clone(), detail: m.detail.clone(), similarity: m.similarity }).collect(),
            failures: r.failures.iter().map(|(l, m)| format!("{l}: {m}")).collect(),
        })
    }

    /// Ends a running `play` at its next step (it returns with a failure "stopped").
    pub fn play_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    // ───────────────────────────── export ─────────────────────────────

    /// Writes the Playwright test of the flow under `.pyro-studio/playwright/`; the paths written.
    pub fn export_flow(&self, id: String) -> Result<Vec<String>, FlowsError> {
        let flow = self.flow(&id)?;
        let states = self.all_states();
        crate::flows::export::export_flow(&self.worktree, &flow, &states).map(|v| v.into_iter().map(|p| p.to_string_lossy().into_owned()).collect()).map_err(failed)
    }

    /// The test file's text without writing it.
    pub fn export_preview(&self, id: String) -> Result<String, FlowsError> {
        Ok(crate::flows::export::spec_ts(&self.flow(&id)?, &self.all_states()))
    }

    /// Writes the visual baselines: `pngs[i]` is the picture of node `nodes[i]` (State ids).
    pub fn export_baselines(&self, id: String, nodes: Vec<String>, pngs: Vec<Vec<u8>>) -> Result<Vec<String>, FlowsError> {
        if nodes.len() != pngs.len() {
            return Err(failed("each node needs a picture"));
        }
        let flow = self.flow(&id)?;
        let images: Vec<(String, Vec<u8>)> = nodes.into_iter().zip(pngs).collect();
        crate::flows::export::write_baselines(&self.worktree, &flow, &images).map(|v| v.into_iter().map(|p| p.to_string_lossy().into_owned()).collect()).map_err(failed)
    }
}
