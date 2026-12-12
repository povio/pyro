//! Live playback of a Demo, and the replay every other job (check, export, record) is built on.
//!
//! A [`DemoHost`] opens frames of States (a [`CoreDemoHost`] over a `StatesCore`, or the UniFFI
//! `States` object's frames, whose pixels show on the canvas). [`Replayer`] walks the steps: a step
//! on the same State and size as the one before keeps its page (so an action goes on from where the
//! last one left it), anything else opens a fresh frame, which is how profile and screen jumps work.
//! [`Player`] is the live demo: `start`, `next`, `previous`, `jump`, `autoplay`; each step entered
//! is announced to a [`DemoListener`] with the focus boxes (for an optional overlay), the speaker
//! notes and the narration text. There is no overlay unless the demo or the step asks for one, and
//! the presenter may keep using the page between steps (`reset_on_step` starts every step fresh).

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::model::{count_words, Demo, DemoStep, Overlay, Size, DEFAULT_WPM};
use super::resolve::{resolve_step, CssBox, SourceProbe, StepResolution, TargetResolution};
use crate::engine::{FrameId, FrameSpec, Forced, Hit, Mouse, RenderStats, Sink, FrameUpdate};
use crate::flows::play::{run_step, wait_idle, PlayFrame};
use crate::flows::record::PageIo;
use crate::host::{FrameHost, RectTuple};
use crate::review::capture::{Capturer, Image};
use crate::states::{LiveFrame, StatesCore};

/// Sees what a frame does while it is recorded: every picture, and where the pointer went.
pub trait Tap: Send + Sync {
    fn frame(&self, image: &Image);
    fn pointer(&self, kind: Mouse, x: f64, y: f64);
}

/// An open page of a State, for demos.
pub trait DemoFrame: PlayFrame {
    /// The inspector's view of this frame (component source of an element), when there is one.
    fn probe(&self) -> Option<&dyn SourceProbe> {
        None
    }
    /// Starts (or with `None` stops) copying every picture and pointer event to `tap`.
    fn set_tap(&self, _tap: Option<Arc<dyn Tap>>) {}
}

/// Where demo frames come from.
pub trait DemoHost: Send + Sync {
    /// Opens State `state` at the size in frame `frame`; the page has painted when it returns.
    fn open(&self, state: &str, width: u32, height: u32, scale: f64, frame: FrameId) -> Result<Box<dyn DemoFrame>, String>;
    /// The State's current content hash (a State that is built), for staleness.
    fn state_hash(&self, _state: &str) -> Option<String> {
        None
    }
    /// The ids of the States that exist.
    fn states(&self) -> BTreeSet<String> {
        BTreeSet::new()
    }
}

// ───────────────────────────── a StatesCore as a host ─────────────────────────────

/// A frame's sink: keeps the latest picture and copies each to a tap when one is set.
struct TapSink {
    cap: Capturer,
    tap: Arc<Mutex<Option<Arc<dyn Tap>>>>,
}

impl Sink for TapSink {
    fn frame(&self, u: &FrameUpdate, rgba: &[u8]) {
        self.cap.frame(u, rgba);
        let tap = self.tap.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(t) = tap {
            let n = (u.width as usize * u.height as usize * 4).min(rgba.len());
            t.frame(&Image { width: u.width, height: u.height, rgba: rgba[..n].to_vec() });
        }
    }
    fn loaded(&self, frame: FrameId, ok: bool) {
        self.cap.loaded(frame, ok);
    }
}

/// `FrameHost` over one State frame: only `query` is real (what the inspector's source lookup uses).
struct LiveHost(Arc<LiveFrame>);

impl FrameHost for LiveHost {
    fn query(&self, _: FrameId, source: String) -> Result<String, String> {
        self.0.query_json(&source)
    }
    fn eval(&self, _: FrameId, _: String) -> Result<String, String> {
        Err("a demo does not edit".into())
    }
    fn eval_many(&self, frames: Vec<FrameId>, _: String) -> Vec<Result<String, String>> {
        frames.iter().map(|_| Err("a demo does not edit".to_owned())).collect()
    }
    fn hit_test(&self, _: FrameId, _: f64, _: f64) -> Option<Hit> {
        None
    }
    fn rect(&self, _: FrameId, _: Vec<u32>) -> Option<RectTuple> {
        None
    }
    fn generation(&self, _: FrameId) -> Option<u64> {
        None
    }
    fn force(&self, _: FrameId, _: Vec<u32>, _: Forced) -> bool {
        false
    }
    fn set_scheme(&self, _: FrameId, _: bool) {}
    fn render_stats(&self, _: FrameId) -> Option<RenderStats> {
        None
    }
    fn flush(&self, _: FrameId) {}
}

/// Component source of an element, through the inspector, as `file:line` relative to the workspace.
struct InspectProbe {
    host: LiveHost,
    root: PathBuf,
}

impl SourceProbe for InspectProbe {
    fn source_of(&self, path: &[u32]) -> Option<String> {
        let ins = crate::inspect::inspect(&self.host, 0, path).ok()?;
        let s = ins.component.source?;
        let file = PathBuf::from(&s.file);
        let rel = file.strip_prefix(&self.root).map(|p| p.to_path_buf()).unwrap_or(file);
        Some(format!("{}:{}", rel.to_string_lossy(), s.line))
    }
}

struct CoreFrame {
    frame: Arc<LiveFrame>,
    cap: Capturer,
    tap: Arc<Mutex<Option<Arc<dyn Tap>>>>,
    probe: InspectProbe,
}

impl PageIo for CoreFrame {
    fn eval(&self, e: &str) -> Result<Value, String> {
        PageIo::eval(&*self.frame, e)
    }
    fn mouse(&self, kind: Mouse, x: f64, y: f64, dx: f64, dy: f64) -> Result<(), String> {
        let tap = self.tap.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(t) = tap {
            t.pointer(kind, x, y);
        }
        PageIo::mouse(&*self.frame, kind, x, y, dx, dy)
    }
    fn text(&self, t: &str) -> Result<(), String> {
        PageIo::text(&*self.frame, t)
    }
    fn key(&self, k: &str) -> Result<(), String> {
        PageIo::key(&*self.frame, k)
    }
}

impl PlayFrame for CoreFrame {
    fn frame_id(&self) -> FrameId {
        self.frame.frame()
    }
    fn settled(&self, quiet: Duration, max: Duration) -> Option<Image> {
        self.cap.settled(quiet, max)
    }
}

impl DemoFrame for CoreFrame {
    fn probe(&self) -> Option<&dyn SourceProbe> {
        Some(&self.probe)
    }
    fn set_tap(&self, tap: Option<Arc<dyn Tap>>) {
        *self.tap.lock().unwrap_or_else(|e| e.into_inner()) = tap;
    }
}

/// Frames of a [`StatesCore`] in this process, captured by a [`Capturer`].
pub struct CoreDemoHost {
    pub core: Arc<StatesCore>,
}

impl CoreDemoHost {
    pub fn new(core: Arc<StatesCore>) -> CoreDemoHost {
        CoreDemoHost { core }
    }
}

impl DemoHost for CoreDemoHost {
    fn open(&self, state: &str, width: u32, height: u32, scale: f64, frame: FrameId) -> Result<Box<dyn DemoFrame>, String> {
        let cap = Capturer::new();
        let tap: Arc<Mutex<Option<Arc<dyn Tap>>>> = Arc::default();
        let spec = FrameSpec { url: String::new(), width, height, scale, mobile: false };
        let live = Arc::new(self.core.open(state, spec, frame, 0.0, Box::new(TapSink { cap: cap.clone(), tap: tap.clone() }))?);
        if !cap.wait_after(0, Duration::from_secs(20)) {
            return Err(format!("State {state:?} did not paint"));
        }
        let probe = InspectProbe { host: LiveHost(live.clone()), root: self.core.worktree().to_path_buf() };
        Ok(Box::new(CoreFrame { frame: live, cap, tap, probe }))
    }

    fn state_hash(&self, state: &str) -> Option<String> {
        self.core.status(state).filter(|s| s.phase == crate::states::Phase::Ready).map(|s| s.hash)
    }

    fn states(&self) -> BTreeSet<String> {
        self.core.list().into_iter().map(|s| s.id).collect()
    }
}

// ───────────────────────────── replay ─────────────────────────────

/// Frame ids from here up are the demos' (and closed again).
pub const FIRST_FRAME: FrameId = 0x5000_0000;

/// Walks a demo's steps over frames. One frame is open at a time.
pub struct Replayer {
    pub host: Arc<dyn DemoHost>,
    pub demo: Arc<Demo>,
    pub scale: f64,
    next: AtomicU32,
    open: Option<Open>,
}

struct Open {
    frame: Box<dyn DemoFrame>,
    state: String,
    size: Size,
}

/// What entering a step did.
#[derive(Clone, Debug, PartialEq)]
pub struct Entered {
    pub frame: FrameId,
    /// A new page was opened (the State or size changed, or a fresh start was asked for).
    pub new_frame: bool,
}

impl Replayer {
    pub fn new(host: Arc<dyn DemoHost>, demo: Arc<Demo>, scale: f64, first_frame: FrameId) -> Replayer {
        Replayer { host, demo, scale, next: AtomicU32::new(first_frame), open: None }
    }

    /// Makes the page of `step` the current one: kept when it is the same State and size as the
    /// current page and `fresh` is false, else a new frame of the State.
    pub fn enter(&mut self, step: &DemoStep, fresh: bool) -> Result<Entered, String> {
        let size = self.demo.size_of(step);
        if let Some(o) = &self.open {
            if !fresh && o.state == step.state && o.size == size {
                return Ok(Entered { frame: o.frame.frame_id(), new_frame: false });
            }
        }
        self.open = None; // closes the old page first
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let frame = self.host.open(&step.state, size.width, size.height, self.scale, id)?;
        let _ = crate::flows::record::ask(frame.as_ref(), "install()");
        wait_idle(frame.as_ref(), Duration::from_secs(3));
        let entered = Entered { frame: frame.frame_id(), new_frame: true };
        self.open = Some(Open { frame, state: step.state.clone(), size });
        Ok(entered)
    }

    pub fn frame(&self) -> Result<&dyn DemoFrame, String> {
        self.open.as_ref().map(|o| o.frame.as_ref()).ok_or_else(|| "no page is open".to_owned())
    }

    /// Runs the step's action, in order, waiting for the page to go quiet after each; `each` hears
    /// of every one (index, description). The first failure stops it.
    pub fn run_action(&self, step: &DemoStep, each: &mut dyn FnMut(usize, &str)) -> Result<(), String> {
        let f = self.frame()?;
        for (i, a) in step.action.iter().enumerate() {
            run_step(f, a).map_err(|e| format!("{}: {e}", a.describe()))?;
            each(i, &a.describe());
            wait_idle(f, Duration::from_secs(3));
        }
        Ok(())
    }

    /// The page once it is still: a short quiet, then the latest picture (`None`: this host cannot capture).
    pub fn picture(&self) -> Result<Option<Image>, String> {
        let f = self.frame()?;
        std::thread::sleep(Duration::from_millis(80));
        wait_idle(f, Duration::from_secs(3));
        Ok(f.settled(Duration::from_millis(150), Duration::from_secs(4)))
    }

    pub fn resolve(&self, step: &DemoStep) -> Result<StepResolution, String> {
        let f = self.frame()?;
        Ok(resolve_step(f, f.probe(), step, self.scale))
    }

    pub fn close(&mut self) {
        self.open = None;
    }
}

// ───────────────────────────── live playback ─────────────────────────────

/// What a live demo tells its listener.
#[derive(Clone, Debug, PartialEq)]
pub enum DemoEvent {
    Started { demo: String, steps: u32 },
    /// A step is showing. `frame`: the page that shows it.
    StepEntered(Box<StepInfo>),
    /// One of the step's actions ran.
    ActionRun { index: u32, description: String },
    /// A focus target is not where it was, or is gone (`detail` says how it was found).
    FocusProblem { index: u32, target: u32, outcome: String, detail: String },
    Failed { index: u32, message: String },
    Finished,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StepInfo {
    pub index: u32,
    pub id: String,
    pub label: String,
    pub state: String,
    pub frame: FrameId,
    pub new_frame: bool,
    pub page: String,
    /// The focus boxes found, CSS px of the page: `[x, y, w, h]`.
    pub boxes: Vec<CssBox>,
    pub resolutions: Vec<TargetResolution>,
    /// The overlay to draw (none by default).
    pub overlay: Overlay,
    /// The narration in the playing language.
    pub narration: String,
    /// The designer's notes: speaker notes.
    pub notes: String,
    /// How long autoplay stays on this step.
    pub seconds: f64,
    pub width: u32,
    pub height: u32,
}

pub trait DemoListener: Send + Sync {
    fn event(&self, event: DemoEvent);
}

impl<F: Fn(DemoEvent) + Send + Sync> DemoListener for F {
    fn event(&self, event: DemoEvent) {
        self(event)
    }
}

#[derive(Clone, Debug)]
pub struct PlayerOptions {
    /// The narration language shown.
    pub lang: String,
    pub scale: f64,
    /// Every step on a fresh page (the presenter's changes are dropped on a step change).
    pub reset_on_step: bool,
    pub first_frame: FrameId,
    pub wpm: f64,
}

impl Default for PlayerOptions {
    fn default() -> Self {
        PlayerOptions { lang: String::new(), scale: 1.0, reset_on_step: false, first_frame: FIRST_FRAME, wpm: DEFAULT_WPM }
    }
}

/// How long autoplay stays on a step: its `seconds`, else its narration read at `wpm` (at least 2 s).
pub fn step_seconds(step: &DemoStep, lang: &str, wpm: f64) -> f64 {
    step.seconds.unwrap_or_else(|| (step.narration.get(lang).map_or(0, |t| count_words(t)) as f64 / wpm * 60.0).max(2.0))
}

struct Cursor {
    index: Option<usize>,
    replayer: Option<Replayer>,
}

/// A demo playing live. Not `Sync` on its own: methods take `&self` and lock inside, so a UI thread
/// can call `next` while `autoplay` runs on another (it stops at once).
pub struct Player {
    demo: Arc<Demo>,
    host: Arc<dyn DemoHost>,
    opts: PlayerOptions,
    listener: Arc<dyn DemoListener>,
    cursor: Mutex<Cursor>,
    stop: AtomicBool,
    skip: AtomicBool,
}

impl Player {
    pub fn new(host: Arc<dyn DemoHost>, demo: Demo, mut opts: PlayerOptions, listener: Arc<dyn DemoListener>) -> Player {
        if opts.lang.is_empty() {
            opts.lang = demo.primary().to_owned();
        }
        Player { demo: Arc::new(demo), host, opts, listener, cursor: Mutex::new(Cursor { index: None, replayer: None }), stop: AtomicBool::new(false), skip: AtomicBool::new(false) }
    }

    pub fn demo(&self) -> &Demo {
        &self.demo
    }

    pub fn current(&self) -> Option<usize> {
        self.cursor.lock().unwrap().index
    }

    fn emit(&self, e: DemoEvent) {
        self.listener.event(e);
    }

    /// Goes to step `index`: opens its State (or keeps the page when the presenter is still on the
    /// same State at the next step), runs its action, finds its focus and announces it.
    pub fn jump(&self, index: usize) -> Result<StepInfo, String> {
        let step = self.demo.steps.get(index).ok_or_else(|| format!("there is no step {}", index + 1))?.clone();
        let mut cur = self.cursor.lock().unwrap();
        if cur.replayer.is_none() {
            cur.replayer = Some(Replayer::new(self.host.clone(), self.demo.clone(), self.opts.scale, self.opts.first_frame));
        }
        let forward_one = cur.index.is_some_and(|i| i + 1 == index);
        let fresh = self.opts.reset_on_step || !forward_one;
        let r = cur.replayer.as_mut().unwrap();
        let entered = match r.enter(&step, fresh) {
            Ok(e) => e,
            Err(m) => {
                self.emit(DemoEvent::Failed { index: index as u32, message: m.clone() });
                return Err(m);
            }
        };
        let mut ran = Vec::new();
        let action = r.run_action(&step, &mut |i, d| ran.push((i, d.to_owned())));
        for (i, d) in ran {
            self.emit(DemoEvent::ActionRun { index: i as u32, description: d });
        }
        if let Err(m) = action {
            self.emit(DemoEvent::Failed { index: index as u32, message: m.clone() });
            return Err(m);
        }
        let res = r.resolve(&step).unwrap_or_default();
        cur.index = Some(index);
        drop(cur);
        for t in res.problems() {
            self.emit(DemoEvent::FocusProblem { index: index as u32, target: t.index as u32, outcome: t.outcome.name().into(), detail: t.detail.clone() });
        }
        let size = self.demo.size_of(&step);
        let info = StepInfo {
            index: index as u32,
            id: step.id.clone(),
            label: step.label.clone(),
            state: step.state.clone(),
            frame: entered.frame,
            new_frame: entered.new_frame,
            page: self.demo.page_of(&step),
            boxes: res.boxes_css.clone(),
            resolutions: res.targets,
            overlay: self.demo.overlay_of(&step),
            narration: step.narration.get(&self.opts.lang).cloned().unwrap_or_default(),
            notes: step.notes.clone(),
            seconds: step_seconds(&step, &self.opts.lang, self.opts.wpm),
            width: size.width,
            height: size.height,
        };
        self.emit(DemoEvent::StepEntered(Box::new(info.clone())));
        Ok(info)
    }

    /// Step 1.
    pub fn start(&self) -> Result<StepInfo, String> {
        self.stop.store(false, Ordering::SeqCst);
        self.emit(DemoEvent::Started { demo: self.demo.id.clone(), steps: self.demo.steps.len() as u32 });
        self.jump(0)
    }

    /// The next step; at the last one, `Finished` and `Ok(None)`.
    pub fn next(&self) -> Result<Option<StepInfo>, String> {
        self.skip.store(true, Ordering::SeqCst);
        self.advance()
    }

    fn advance(&self) -> Result<Option<StepInfo>, String> {
        let at = self.current().map_or(0, |i| i + 1);
        if at >= self.demo.steps.len() {
            self.emit(DemoEvent::Finished);
            return Ok(None);
        }
        self.jump(at).map(Some)
    }

    pub fn previous(&self) -> Result<Option<StepInfo>, String> {
        match self.current() {
            Some(i) if i > 0 => {
                self.skip.store(true, Ordering::SeqCst);
                self.jump(i - 1).map(Some)
            }
            _ => Ok(None),
        }
    }

    /// Finds the focus again on the page as it is now (after the presenter used it) and announces
    /// the step again, without running its action.
    pub fn refocus(&self) -> Result<Option<StepInfo>, String> {
        let cur = self.cursor.lock().unwrap();
        let Some(i) = cur.index else { return Ok(None) };
        let step = self.demo.steps[i].clone();
        let r = cur.replayer.as_ref().ok_or("no page is open")?;
        let res = r.resolve(&step)?;
        let frame = r.frame()?.frame_id();
        drop(cur);
        let size = self.demo.size_of(&step);
        let info = StepInfo {
            index: i as u32,
            id: step.id.clone(),
            label: step.label.clone(),
            state: step.state.clone(),
            frame,
            new_frame: false,
            page: self.demo.page_of(&step),
            boxes: res.boxes_css,
            resolutions: res.targets,
            overlay: self.demo.overlay_of(&step),
            narration: step.narration.get(&self.opts.lang).cloned().unwrap_or_default(),
            notes: step.notes.clone(),
            seconds: step_seconds(&step, &self.opts.lang, self.opts.wpm),
            width: size.width,
            height: size.height,
        };
        self.emit(DemoEvent::StepEntered(Box::new(info.clone())));
        Ok(Some(info))
    }

    /// Plays from the current step (or the first) to the end, staying on each for its duration.
    /// Blocks; `stop` (or `next`/`previous`/`jump` from another thread) ends the wait early.
    pub fn autoplay(&self) -> Result<(), String> {
        self.stop.store(false, Ordering::SeqCst);
        let mut info = match self.current() {
            Some(i) => self.jump(i)?,
            None => self.start()?,
        };
        loop {
            self.skip.store(false, Ordering::SeqCst);
            let until = Instant::now() + Duration::from_secs_f64(info.seconds.max(0.0));
            while Instant::now() < until && !self.stop.load(Ordering::SeqCst) && !self.skip.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(25));
            }
            if self.stop.load(Ordering::SeqCst) {
                return Ok(());
            }
            if self.skip.swap(false, Ordering::SeqCst) {
                // The presenter moved on: follow where they are.
                match self.current().and_then(|i| self.demo.steps.get(i)) {
                    Some(s) => {
                        info.seconds = step_seconds(s, &self.opts.lang, self.opts.wpm);
                        continue;
                    }
                    None => return Ok(()),
                }
            }
            match self.advance()? {
                Some(i) => info = i,
                None => return Ok(()),
            }
        }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// Closes the page.
    pub fn close(&self) {
        self.stop();
        let mut cur = self.cursor.lock().unwrap();
        cur.replayer = None;
        cur.index = None;
    }
}
