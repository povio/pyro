//! Live frames of an app, in-process.
//!
//! One browser thread owns the JavaScript engine and every page (Pyro's pages are not `Send`).
//! Callers on other threads send commands; the thread answers them, runs the pages' loop and,
//! whenever a page would look different, paints and rasterizes it and hands the pixels to the
//! [`Sink`]. There is no frame callback in Pyro yet, so "would look different" is the same poll
//! of render stamps that the screencast uses.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pyro_browser::{Browser, BrowserThread, NavigateOpts, PageId};
use pyro_dom::media::Viewport;
use pyro_dom::NodeId;
use pyro_render::{Backend, LiveCapturePaint, Renderer};
use pyro_runtime::{LoopHandle, RunOutcome};
use pyro_webapi::input::{self, Modifiers, MouseButton, MouseInput, MouseKind};
use pyro_webapi::PageDom;

pub type FrameId = u32;

/// Stage timestamps of the latest edit (nanoseconds on the monotonic clock the app also reads
/// through [`trace::now_ns`]), for `--selftest`'s per-stage table. A few relaxed atomic stores.
pub mod trace {
    use std::sync::atomic::{AtomicU64, Ordering};
    pub const STAGES: usize = 10;
    pub const FFI_ENTER: usize = 0;
    pub const DEQUEUED: usize = 1;
    pub const SCRIPT_DONE: usize = 2;
    pub const FFI_RETURN: usize = 3;
    pub const RENDER_START: usize = 4;
    pub const PAINT_DONE: usize = 5;
    pub const RASTER_DONE: usize = 6;
    pub const SINK_START: usize = 7;
    pub const SINK_DONE: usize = 8;
    static MARKS: [AtomicU64; STAGES] = [const { AtomicU64::new(0) }; STAGES];

    unsafe extern "C" {
        fn clock_gettime_nsec_np(clock_id: u32) -> u64;
    }

    /// Nanoseconds on `CLOCK_UPTIME_RAW`, the clock `CACurrentMediaTime` reads.
    pub fn now_ns() -> u64 {
        // SAFETY: a plain libc call.
        unsafe { clock_gettime_nsec_np(8) }
    }
    pub fn mark(stage: usize) {
        MARKS[stage].store(now_ns(), Ordering::Relaxed);
    }
    /// Keeps the latest of a stage that happens once per frame.
    pub fn mark_max(stage: usize) {
        MARKS[stage].fetch_max(now_ns(), Ordering::Relaxed);
    }
    /// Keeps the first mark of a stage since the last edit command was taken.
    pub fn mark_first(stage: usize) {
        // After the command was taken (the stage's own earlier marks are older than that).
        let after = MARKS[DEQUEUED].load(Ordering::Relaxed);
        if MARKS[stage].load(Ordering::Relaxed) < after {
            mark(stage);
        }
    }
    pub fn marks() -> Vec<u64> {
        MARKS.iter().map(|m| m.load(Ordering::Relaxed)).collect()
    }
}

/// The browser thread's stack, as `pyro serve` gives its browser threads.
const STACK_BYTES: usize = 8 * 1024 * 1024;
/// Longest the loop runs before looking for frames to render.
const SLICE: Duration = Duration::from_millis(4);
/// How long a command may take to change its frame's pixels and still count as their cause.
const CAUSE_EXPIRES: Duration = Duration::from_millis(100);

#[derive(Clone, Debug)]
pub struct FrameSpec {
    pub url: String,
    /// CSS px.
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub mobile: bool,
}

/// A rendered frame. `rgba` given with it is straight RGBA8, `width * 4` bytes per row.
#[derive(Clone, Debug)]
pub struct FrameUpdate {
    pub frame: FrameId,
    pub seq: u64,
    /// Device px.
    pub width: u32,
    pub height: u32,
    /// `(x, y, width, height)` in device px that changed since the previous frame.
    pub damage: (u32, u32, u32, u32),
    /// The whole viewport was painted (not only a dirty tile).
    pub full: bool,
    pub paint_ms: f64,
    pub raster_ms: f64,
    /// From the command that caused this frame (an edit or an input) to its pixels, when one did.
    pub since_cause_ms: Option<f64>,
}

pub trait Sink: Send + 'static {
    /// On the browser thread: copy what you need, `rgba` is reused for the next frame.
    fn frame(&self, update: &FrameUpdate, rgba: &[u8]);
    fn loaded(&self, frame: FrameId, ok: bool);
    /// A render pass starts: the frames it delivers are one batch.
    fn pass_begin(&self) {}
    /// The pass delivered every frame it had.
    fn pass_end(&self) {}
}

/// What a frame's renders were so far: how often a dirty tile was enough.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RenderStats {
    /// Frames delivered to the sink.
    pub frames: u64,
    /// Of those, dirty tiles.
    pub tiles: u64,
    /// Of those, the whole viewport.
    pub fulls: u64,
    pub last_full: bool,
    pub last_paint_ms: f64,
    pub last_raster_ms: f64,
}

/// The render stats of every frame of one source (an engine, a States object).
#[derive(Default)]
pub struct StatsBook(Mutex<HashMap<FrameId, RenderStats>>);

impl StatsBook {
    pub fn record(&self, u: &FrameUpdate) {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let s = m.entry(u.frame).or_default();
        s.frames += 1;
        if u.full {
            s.fulls += 1;
        } else {
            s.tiles += 1;
        }
        s.last_full = u.full;
        s.last_paint_ms = u.paint_ms;
        s.last_raster_ms = u.raster_ms;
    }
    pub fn get(&self, frame: FrameId) -> Option<RenderStats> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).get(&frame).copied()
    }
    pub fn forget(&self, frame: FrameId) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&frame);
    }
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub tag: String,
    pub id: String,
    pub classes: String,
    /// `(x, y, width, height)` in CSS px of the viewport.
    pub rect: (f64, f64, f64, f64),
    /// Child-element indexes from the document element: names the same element in another
    /// frame of the same route.
    pub path: Vec<u32>,
    /// `data-pyro-src` of the element or its nearest ancestor that has one.
    pub source: Option<String>,
}

/// An interaction state of one element, produced by the engine's real input path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Forced {
    /// Releases whatever was forced.
    None,
    /// A pointer move to the element's centre (the pointer is then over it, as for the user).
    Hover,
    /// `focus()` as a pointer focus would leave it.
    Focus,
    /// `focus({focusVisible: true})`, as a key focus would leave it.
    FocusVisible,
    /// The pointer over the element with its button held down.
    Active,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mouse {
    Move,
    Down,
    Up,
    Wheel,
}

enum Cmd {
    Open(FrameSpec, Sender<Result<FrameId, String>>),
    Close(FrameId),
    Navigate(FrameId, String),
    Resize(FrameId, u32, u32, f64),
    Mouse { frame: FrameId, kind: Mouse, x: f64, y: f64, dx: f64, dy: f64 },
    Text(FrameId, String),
    HitTest(FrameId, f64, f64, Sender<Option<Hit>>),
    Rect(FrameId, Vec<u32>, Sender<Option<(f64, f64, f64, f64)>>),
    SetStyle { frames: Vec<FrameId>, path: Vec<u32>, property: String, value: String, reply: Sender<u32> },
    Eval(FrameId, String, Sender<Result<String, String>>),
    /// The same script in each of the frames, as one command: one paint pass follows.
    EvalMany { frames: Vec<FrameId>, source: String, reply: Sender<Vec<Result<String, String>>> },
    /// Forces an interaction state on the element `path` names, with the engine's own input.
    Force { frame: FrameId, path: Vec<u32>, state: Forced, reply: Sender<bool> },
    /// Emulates `prefers-color-scheme` (and `light-dark()`) in a frame.
    Scheme(FrameId, bool),
    /// A read-only script (inspection): paints what is pending first and causes no frame.
    Query(FrameId, String, Sender<Result<String, String>>),
    /// What a frame's render stamp is now: changes whenever its DOM or styles do.
    Stamp(FrameId, Sender<Option<u64>>),
    /// Paints what earlier commands changed (so that a question about the layout cannot make the
    /// paint a full one); answers when it has.
    Flush(Sender<()>),
    Shutdown,
}

/// A running engine. Dropping it stops the browser thread.
pub struct Engine {
    tx: Sender<Cmd>,
    wake: Arc<AtomicBool>,
    handle: LoopHandle<Browser>,
    thread: Option<JoinHandle<()>>,
    stats: Arc<StatsBook>,
}

impl Engine {
    pub fn start(sink: Box<dyn Sink>) -> Result<Engine, String> {
        static CONFIGURE: std::sync::Once = std::sync::Once::new();
        CONFIGURE.call_once(|| {
            // A canvas shows a few pages and waits on each frame: rasterize every frame on
            // threads, whatever its size (measured: 44 ms -> 8 ms for a 780x1688 frame).
            if std::env::var_os("PYRO_THREADED_RASTER_PIXELS").is_none() {
                // SAFETY: before any thread of the engine exists (`Once`), as
                // `configure_process` itself sets the engine's variables.
                unsafe { std::env::set_var("PYRO_THREADED_RASTER_PIXELS", "0") };
            }
            pyro_js::configure_process();
        });
        let (tx, rx) = mpsc::channel();
        let stats = Arc::new(StatsBook::default());
        let thread_stats = stats.clone();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let wake = Arc::new(AtomicBool::new(false));
        let thread_wake = wake.clone();
        let thread = std::thread::Builder::new()
            .name("pyro-studio-browser".into())
            .stack_size(STACK_BYTES)
            .spawn(move || run(rx, thread_wake, ready_tx, sink, thread_stats))
            .map_err(|e| e.to_string())?;
        let handle = ready_rx.recv().map_err(|_| "the browser thread stopped while starting".to_string())??;
        Ok(Engine { tx, wake, handle, thread: Some(thread), stats })
    }

    fn send(&self, cmd: Cmd) {
        if self.tx.send(cmd).is_ok() {
            self.wake.store(true, Ordering::Release);
            // An empty task: makes the loop leave its poll and see the flag.
            let _ = self.handle.post(|_| {});
        }
    }

    fn ask<T>(&self, make: impl FnOnce(Sender<T>) -> Cmd) -> Option<T> {
        let (tx, rx) = mpsc::channel();
        self.send(make(tx));
        rx.recv().ok()
    }

    pub fn open(&self, spec: FrameSpec) -> Result<FrameId, String> {
        self.ask(|r| Cmd::Open(spec, r)).unwrap_or_else(|| Err("the engine stopped".into()))
    }
    pub fn close(&self, frame: FrameId) {
        self.send(Cmd::Close(frame));
    }
    pub fn navigate(&self, frame: FrameId, url: String) {
        self.send(Cmd::Navigate(frame, url));
    }
    pub fn resize(&self, frame: FrameId, width: u32, height: u32, scale: f64) {
        self.send(Cmd::Resize(frame, width, height, scale));
    }
    /// `x`, `y` in CSS px of the frame's viewport; `dx`, `dy` only for a wheel.
    pub fn mouse(&self, frame: FrameId, kind: Mouse, x: f64, y: f64, dx: f64, dy: f64) {
        self.send(Cmd::Mouse { frame, kind, x, y, dx, dy });
    }
    pub fn text(&self, frame: FrameId, text: String) {
        self.send(Cmd::Text(frame, text));
    }
    pub fn hit_test(&self, frame: FrameId, x: f64, y: f64) -> Option<Hit> {
        self.ask(|r| Cmd::HitTest(frame, x, y, r)).flatten()
    }
    /// Where the element `path` names is in `frame` now.
    pub fn rect(&self, frame: FrameId, path: Vec<u32>) -> Option<(f64, f64, f64, f64)> {
        self.ask(|r| Cmd::Rect(frame, path, r)).flatten()
    }
    /// Sets an inline style on the element `path` names in each of `frames`; how many had it.
    pub fn set_style(&self, frames: Vec<FrameId>, path: Vec<u32>, property: String, value: String) -> u32 {
        self.ask(|reply| Cmd::SetStyle { frames, path, property, value, reply }).unwrap_or(0)
    }
    /// Runs a read-only script in `frame` (see `inspect`): the result is its value as JSON.
    pub fn query(&self, frame: FrameId, source: String) -> Result<String, String> {
        self.ask(|r| Cmd::Query(frame, source, r)).unwrap_or_else(|| Err("the engine stopped".into()))
    }
    /// A number that changes whenever `frame`'s DOM or styles do (the render stamp).
    pub fn generation(&self, frame: FrameId) -> Option<u64> {
        self.ask(|r| Cmd::Stamp(frame, r)).flatten()
    }
    /// Runs one script in each of `frames` as a single command (all frames change before the
    /// next paint pass); one answer per frame.
    pub fn eval_many(&self, frames: Vec<FrameId>, source: String) -> Vec<Result<String, String>> {
        self.ask(|reply| Cmd::EvalMany { frames, source, reply }).unwrap_or_default()
    }
    /// Forces `state` on the element `path` names in `frame`; whether the frame had it.
    pub fn force(&self, frame: FrameId, path: Vec<u32>, state: Forced) -> bool {
        self.ask(|reply| Cmd::Force { frame, path, state, reply }).unwrap_or(false)
    }
    /// Dark (or light) colour scheme in one frame.
    pub fn set_scheme(&self, frame: FrameId, dark: bool) {
        self.send(Cmd::Scheme(frame, dark));
    }
    pub fn eval(&self, frame: FrameId, source: String) -> Result<String, String> {
        self.ask(|r| Cmd::Eval(frame, source, r)).unwrap_or_else(|| Err("the engine stopped".into()))
    }
    /// How `frame`'s renders went (tiles against full viewports).
    pub fn render_stats(&self, frame: FrameId) -> Option<RenderStats> {
        self.stats.get(frame)
    }
    /// Paints what earlier commands changed and returns.
    pub fn flush(&self) {
        let _ = self.ask(Cmd::Flush);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.send(Cmd::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What a frame of a page would show, short of rendering it (as the screencast's `Look`).
#[derive(PartialEq)]
struct Look {
    stamp: (u64, u64, u64),
    view: (u32, u32, u64, bool),
    scroll: (u64, u64),
    element_scroll: Vec<(u64, (f64, f64))>,
    sticky_offsets: Vec<(u64, (f64, f64))>,
    hovered: Option<u64>,
    focused: Option<u64>,
    active: Option<u64>,
    bitmaps: Vec<(NodeId, usize)>,
    animations: u64,
}

fn look(dom: &PageDom) -> Look {
    let v = dom.render_view();
    Look {
        stamp: dom.render_stamp(),
        view: (v.width, v.height, v.device_scale_factor.to_bits(), v.dark),
        scroll: (v.scroll_x.to_bits(), v.scroll_y.to_bits()),
        element_scroll: v.element_scroll,
        sticky_offsets: v.sticky_offsets,
        hovered: v.hovered,
        focused: v.focused,
        active: v.active,
        bitmaps: v.canvases.iter().map(|(node, _, _, rgba, _)| (*node, Arc::as_ptr(rgba) as usize)).collect(),
        animations: dom.animation_stamp(),
    }
}

struct Frame {
    id: FrameId,
    page: PageId,
    /// One per page: a renderer caches one page's framebuffer for dirty tiles, and frames
    /// rasterize at the same time.
    raster: RasterThread,
    seen: Option<Look>,
    hash: Option<u64>,
    seq: u64,
    loaded: bool,
    /// When the oldest command that should change this frame's pixels ran.
    cause: Option<Instant>,
    buttons: u16,
    /// Width, height, scale, mobile of the frame's viewport; and its emulated colour scheme.
    dims: (u32, u32, f64, bool),
    dark: bool,
}

struct State {
    thread: BrowserThread,
    frames: Vec<Frame>,
    next: FrameId,
    sink: Box<dyn Sink>,
    stats: Arc<StatsBook>,
}

fn run(
    rx: Receiver<Cmd>,
    wake: Arc<AtomicBool>,
    ready: SyncSender<Result<LoopHandle<Browser>, String>>,
    sink: Box<dyn Sink>,
    stats: Arc<StatsBook>,
) {
    let thread = match pyro_cdp::engine::EngineHost::prepare_thread() {
        Ok(t) => t,
        Err(e) => {
            let _ = ready.send(Err(format!("{e:?}")));
            return;
        }
    };
    let _ = ready.send(Ok(thread.handle()));
    let mut s = State { thread, frames: Vec::new(), next: 1, sink, stats };
    loop {
        loop {
            match rx.try_recv() {
                Ok(Cmd::Shutdown) | Err(mpsc::TryRecvError::Disconnected) => return,
                Ok(cmd) => s.command(cmd),
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        s.render();
        let outcome = s.thread.run_until(Some(Instant::now() + SLICE), |_| wake.swap(false, Ordering::AcqRel));
        if outcome == RunOutcome::Idle {
            // Nothing can change a page until a command arrives.
            s.render();
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Cmd::Shutdown) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(cmd) => s.command(cmd),
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

impl State {
    fn frame(&mut self, id: FrameId) -> Option<&mut Frame> {
        self.frames.iter_mut().find(|f| f.id == id)
    }

    fn dom(&self, id: FrameId) -> Option<Rc<PageDom>> {
        let f = self.frames.iter().find(|f| f.id == id)?;
        self.thread.browser.page(f.page)?.main_frame.page_dom.clone()
    }

    fn caused(&mut self, id: FrameId) {
        if let Some(f) = self.frame(id) {
            f.cause.get_or_insert_with(Instant::now);
        }
    }

    fn command(&mut self, cmd: Cmd) {
        // A question about the layout syncs it, and a paint that finds the layout already synced
        // repaints the whole viewport: paint what an earlier command changed first.
        if matches!(cmd, Cmd::HitTest(..) | Cmd::Rect(..) | Cmd::Query(..) | Cmd::Flush(..)) && self.frames.iter().any(|f| f.cause.is_some()) {
            self.render();
        }
        match cmd {
            Cmd::Open(spec, reply) => {
                let _ = reply.send(self.open(spec));
            }
            Cmd::Close(id) => {
                if let Some(i) = self.frames.iter().position(|f| f.id == id) {
                    let f = self.frames.remove(i);
                    self.stats.forget(id);
                    self.thread.browser.close_page(f.page);
                }
            }
            Cmd::Navigate(id, url) => {
                if let Some(f) = self.frame(id) {
                    f.loaded = false;
                    let page = f.page;
                    let _ = self.thread.browser.navigate(page, NavigateOpts::address_bar(url));
                }
            }
            Cmd::Resize(id, width, height, scale) => {
                if let Some(page) = self.frame(id).map(|f| f.page) {
                    let dark = self.frame(id).is_some_and(|f| f.dark);
                    if let Some(f) = self.frame(id) {
                        f.dims = (width, height, scale, false);
                    }
                    let _ = self.thread.browser.set_viewport(page, with_scheme(viewport(width, height, scale, false), dark));
                    self.caused(id);
                }
            }
            Cmd::Mouse { frame, kind, x, y, dx, dy } => self.mouse(frame, kind, x, y, dx, dy),
            Cmd::Text(id, text) => {
                let focused = self.frame(id).map(|f| f.page).and_then(|p| self.thread.browser.focused_frame(p));
                if let Some(dom) = focused.and_then(|f| f.page_dom.clone()).or_else(|| self.dom(id)) {
                    input::insert_text(&dom, &text);
                    pyro_browser::note_client_activity();
                    self.caused(id);
                }
            }
            Cmd::HitTest(id, x, y, reply) => {
                let _ = reply.send(self.dom(id).and_then(|dom| hit_test(&dom, x, y)));
            }
            Cmd::Rect(id, path, reply) => {
                let rect = self.dom(id).and_then(|dom| {
                    let d = dom.dom.borrow();
                    let el = resolve(&d, dom.document(), &path)?;
                    let r = dom.layout().bounding_client_rect(&d, el);
                    Some((r.x, r.y, r.width, r.height))
                });
                let _ = reply.send(rect);
            }
            Cmd::SetStyle { frames, path, property, value, reply } => {
                trace::mark(trace::DEQUEUED);
                let source = set_style_script(&path, &property, &value);
                let mut n = 0;
                for id in frames {
                    if self.eval(id, &source).is_ok_and(|v| v == "1") {
                        n += 1;
                        self.caused(id);
                    }
                }
                trace::mark(trace::SCRIPT_DONE);
                let _ = reply.send(n);
            }
            Cmd::Eval(id, source, reply) => {
                let r = self.eval(id, &source);
                self.caused(id);
                let _ = reply.send(r);
            }
            Cmd::EvalMany { frames, source, reply } => {
                let mut out = Vec::with_capacity(frames.len());
                for id in frames {
                    out.push(self.eval(id, &source));
                    self.caused(id);
                }
                let _ = reply.send(out);
            }
            Cmd::Force { frame, path, state, reply } => {
                let _ = reply.send(self.force(frame, &path, state));
            }
            Cmd::Scheme(id, dark) => {
                if let Some(f) = self.frame(id) {
                    f.dark = dark;
                    let (page, (w, h, s, m)) = (f.page, f.dims);
                    let _ = self.thread.browser.set_viewport(page, with_scheme(viewport(w, h, s, m), dark));
                    self.caused(id);
                }
            }
            Cmd::Query(id, source, reply) => {
                let _ = reply.send(self.eval(id, &source));
            }
            Cmd::Stamp(id, reply) => {
                let _ = reply.send(self.dom(id).map(|dom| {
                    let (a, b, c) = dom.render_stamp();
                    a.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ b.wrapping_mul(0xC2B2_AE3D_27D4_EB4F) ^ c.rotate_left(17)
                }));
            }
            Cmd::Flush(reply) => {
                let _ = reply.send(());
            }
            Cmd::Shutdown => {}
        }
    }

    fn open(&mut self, spec: FrameSpec) -> Result<FrameId, String> {
        let b = &mut self.thread.browser;
        let page = b.create_page().map_err(|e| format!("{e:?}"))?;
        b.set_viewport(page, viewport(spec.width, spec.height, spec.scale, spec.mobile)).map_err(|e| format!("{e:?}"))?;
        b.navigate(page, NavigateOpts::address_bar(spec.url)).map_err(|e| format!("{e:?}"))?;
        let id = self.next;
        self.next += 1;
        self.frames.push(Frame {
            id,
            page,
            raster: RasterThread::start()?,
            seen: None,
            hash: None,
            seq: 0,
            loaded: false,
            cause: None,
            buttons: 0,
            dims: (spec.width, spec.height, spec.scale, spec.mobile),
            dark: false,
        });
        Ok(id)
    }

    fn eval(&mut self, id: FrameId, source: &str) -> Result<String, String> {
        let f = self.frames.iter().find(|f| f.id == id).ok_or("no such frame")?;
        let page = self.thread.browser.page(f.page).ok_or("no such page")?;
        let realm = page.main_frame.main_realm().ok_or("the page has no document yet")?;
        let scope = realm.scope().map_err(|e| format!("{e:?}"))?;
        let value = scope.eval(source, None, 1).map_err(|e| format!("{e:?}"))?;
        Ok(value.to_json(0).ok().flatten().unwrap_or_else(|| "undefined".into()))
    }

    fn force(&mut self, id: FrameId, path: &[u32], state: Forced) -> bool {
        let Some(dom) = self.dom(id) else { return false };
        let centre = {
            let d = dom.dom.borrow();
            resolve(&d, dom.document(), path).map(|el| {
                let r = dom.layout().bounding_client_rect(&d, el);
                (r.x + r.width / 2.0, r.y + r.height / 2.0)
            })
        };
        let focus = |visible: bool| {
            format!(
                "(function(p){{let e=document.documentElement;for(const i of p){{e=e&&e.children[i]}}if(!e||!e.focus)return 0;e.focus({{focusVisible:{visible}}});return document.activeElement===e?1:0}})({})",
                serde_json::to_string(path).unwrap_or_default()
            )
        };
        match state {
            Forced::None => {
                // The viewport's last pixel: outside the element, still inside the page.
                let (x, y) = self.frame(id).map_or((0.0, 0.0), |f| (f64::from(f.dims.0) - 1.0, f64::from(f.dims.1) - 1.0));
                if self.frame(id).is_some_and(|f| f.buttons != 0) {
                    self.mouse(id, Mouse::Up, x, y, 0.0, 0.0);
                }
                self.mouse(id, Mouse::Move, x, y, 0.0, 0.0);
                let _ = self.eval(id, "(function(){const a=document.activeElement;if(a&&a!==document.body&&a.blur)a.blur();return 1})()");
                self.caused(id);
                true
            }
            Forced::Hover | Forced::Active => {
                let Some((x, y)) = centre else { return false };
                self.mouse(id, Mouse::Move, x, y, 0.0, 0.0);
                if state == Forced::Active {
                    self.mouse(id, Mouse::Down, x, y, 0.0, 0.0);
                }
                true
            }
            Forced::Focus | Forced::FocusVisible => {
                let ok = self.eval(id, &focus(state == Forced::FocusVisible)).is_ok_and(|v| v == "1");
                self.caused(id);
                ok
            }
        }
    }

    fn mouse(&mut self, id: FrameId, kind: Mouse, x: f64, y: f64, dx: f64, dy: f64) {
        let Some(dom) = self.dom(id) else { return };
        let Some(f) = self.frame(id) else { return };
        let (kind, button) = match kind {
            Mouse::Move => (MouseKind::Moved, if f.buttons == 0 { MouseButton::None } else { MouseButton::Left }),
            Mouse::Down => {
                f.buttons = 1;
                (MouseKind::Pressed, MouseButton::Left)
            }
            Mouse::Up => {
                f.buttons = 0;
                (MouseKind::Released, MouseButton::Left)
            }
            Mouse::Wheel => (MouseKind::Wheel, MouseButton::None),
        };
        let m = MouseInput {
            x,
            y,
            button,
            buttons: f.buttons,
            click_count: u32::from(matches!(kind, MouseKind::Pressed | MouseKind::Released)),
            modifiers: Modifiers::default(),
            delta_x: dx,
            delta_y: dy,
            movement: (0.0, 0.0),
            pen: None,
        };
        let _ = input::dispatch_mouse(&dom, kind, &m);
        pyro_browser::note_client_activity();
        self.caused(id);
    }

    /// Renders every frame whose page would look different from its last frame: paints them
    /// here, one after another (a page's document lives on this thread), then rasterizes them at
    /// the same time, each on its frame's thread, so that an edit of every frame costs the
    /// slowest frame, not their sum.
    fn render(&mut self) {
        trace::mark_first(trace::RENDER_START);
        let mut jobs: Vec<Job> = Vec::new();
        for i in 0..self.frames.len() {
            let page = self.frames[i].page;
            let Some(p) = self.thread.browser.page(page) else { continue };
            let done = p.main_frame.loaded;
            let failed = p.main_frame.unreachable.is_some();
            let Some(dom) = p.main_frame.page_dom.clone() else { continue };
            if (done || failed) && !self.frames[i].loaded {
                self.frames[i].loaded = true;
                self.sink.loaded(self.frames[i].id, done && !failed);
            }
            // The stamp first: reading the view syncs the layout, and a paint that finds the
            // layout already synced cannot repaint only the dirty tile.
            let stamp = dom.render_stamp();
            if self.frames[i].seen.as_ref().is_some_and(|l| l.stamp == stamp) && self.frames[i].seen.as_ref() == Some(&look(&dom)) {
                // A command that changed nothing (a pointer move over plain text) causes no frame.
                if self.frames[i].cause.is_some_and(|c| c.elapsed() > CAUSE_EXPIRES) {
                    self.frames[i].cause = None;
                }
                continue;
            }
            let visited = self.thread.browser.visited_urls(page);
            let f = &mut self.frames[i];
            let t0 = Instant::now();
            let paint = pyro_layout::paint_viewport_capture(&dom.dom.borrow(), &dom.layout(), None, &visited, dom.document_now_ms());
            let paint_ms = ms(t0);
            trace::mark_max(trace::PAINT_DONE);
            let now = look(&dom);
            match paint {
                // No layout yet.
                None => continue,
                Some(Err(_)) => f.seen = Some(now),
                // The same display list: the same pixels.
                Some(Ok(LiveCapturePaint::Full { painted, .. })) if f.hash == Some(painted.hash) => f.seen = Some(now),
                Some(Ok(LiveCapturePaint::Tile(tile))) if tile.rect.2 == 0 || tile.rect.3 == 0 => f.seen = Some(now),
                Some(Ok(paint)) => {
                    f.seen = Some(now);
                    jobs.push(Job { index: i, paint: Some(paint), paint_ms, sent: false });
                }
            }
        }
        for job in &mut jobs {
            if let Some(paint) = job.paint.take() {
                job.sent = self.frames[job.index].raster.tx.send(paint).is_ok();
            }
        }
        let any = !jobs.is_empty();
        if any {
            self.sink.pass_begin();
        }
        for job in jobs {
            let f = &mut self.frames[job.index];
            let Some(Rastered { image, hash, damage, full, raster_ms }) =
                job.sent.then(|| f.raster.rx.recv().ok()).flatten().flatten()
            else {
                // The cached framebuffer is gone: paint the whole viewport next time.
                f.hash = None;
                f.seen = None;
                continue;
            };
            f.hash = Some(hash);
            f.seq += 1;
            let update = FrameUpdate {
                frame: f.id,
                seq: f.seq,
                width: image.width,
                height: image.height,
                damage,
                full,
                paint_ms: job.paint_ms,
                raster_ms,
                since_cause_ms: f.cause.take().map(ms),
            };
            trace::mark_max(trace::RASTER_DONE);
            trace::mark_first(trace::SINK_START);
            self.stats.record(&update);
            self.sink.frame(&update, &image.data);
            trace::mark_max(trace::SINK_DONE);
            let _ = f.raster.recycle.send(image.data);
        }
        if any {
            self.sink.pass_end();
        }
    }
}

/// A painted frame, to rasterize.
struct Job {
    /// Of its frame in `State::frames`.
    index: usize,
    paint: Option<LiveCapturePaint>,
    paint_ms: f64,
    sent: bool,
}

struct Rastered {
    image: pyro_render::RgbaImage,
    hash: u64,
    /// `(x, y, width, height)` in device px.
    damage: (u32, u32, u32, u32),
    full: bool,
    raster_ms: f64,
}

/// A frame's rasterizer on its own thread (a `Renderer` stays on the thread that made it).
/// The thread ends when its frame is dropped.
struct RasterThread {
    tx: Sender<LiveCapturePaint>,
    /// `None`: the tile had no framebuffer to go on.
    rx: Receiver<Option<Rastered>>,
    /// Pixel buffers the sink is done with.
    recycle: Sender<Vec<u8>>,
}

impl RasterThread {
    fn start() -> Result<RasterThread, String> {
        let (tx, jobs) = mpsc::channel::<LiveCapturePaint>();
        let (done, rx) = mpsc::channel();
        let (recycle, used) = mpsc::channel::<Vec<u8>>();
        std::thread::Builder::new()
            .name("pyro-studio-raster".into())
            .spawn(move || {
                let mut renderer = Renderer::new();
                for paint in jobs {
                    for buffer in used.try_iter() {
                        renderer.recycle_rgba(buffer);
                    }
                    let t = Instant::now();
                    let rastered = match paint {
                        LiveCapturePaint::Full { page, painted } => {
                            let (image, hash, _) = renderer.raster_live_capture(painted, Backend::Cpu, Some(page));
                            let damage = (0, 0, image.width, image.height);
                            Some(Rastered { image, hash, damage, full: true, raster_ms: ms(t) })
                        }
                        LiveCapturePaint::Tile(tile) => {
                            let damage = tile.rect;
                            renderer.raster_dirty_tile(tile).ok().map(|(image, hash, _)| Rastered {
                                image,
                                hash,
                                damage,
                                full: false,
                                raster_ms: ms(t),
                            })
                        }
                    };
                    if done.send(rastered).is_err() {
                        return;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(RasterThread { tx, rx, recycle })
    }
}

/// The script that sets an inline style on the element `path` names (1 when it did, 0 when not).
pub fn set_style_script(path: &[u32], property: &str, value: &str) -> String {
    format!(
        "(function(p,k,v){{let e=document.documentElement;for(const i of p){{e=e.children[i];if(!e)return 0}}e.style.setProperty(k,v);return 1}})({},{},{})",
        serde_json::to_string(path).unwrap_or_default(),
        serde_json::to_string(property).unwrap_or_default(),
        serde_json::to_string(value).unwrap_or_default(),
    )
}

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

fn with_scheme(mut v: Viewport, dark: bool) -> Viewport {
    if dark {
        v.color_scheme = pyro_dom::media::ColorScheme::Dark;
    }
    v
}

fn viewport(width: u32, height: u32, scale: f64, mobile: bool) -> Viewport {
    let mut v = Viewport::new(width.max(1), height.max(1));
    v.device_scale_factor = scale;
    v.mobile = mobile;
    v
}

/// The element `path` names (child-element indexes from the document element).
fn resolve(d: &pyro_dom::Dom, document: NodeId, path: &[u32]) -> Option<NodeId> {
    let mut el = d.document_element(document).ok()??;
    for &i in path {
        el = d.element_children(el).ok()?.nth(i as usize)?;
    }
    Some(el)
}

fn hit_test(dom: &PageDom, x: f64, y: f64) -> Option<Hit> {
    let d = dom.dom.borrow();
    let layout = dom.layout();
    let el = layout.element_from_point(&d, x, y)?;
    let r = layout.bounding_client_rect(&d, el);
    let attr = |node: NodeId, name: &str| d.get_attribute(node, name).ok().flatten().map(str::to_owned);
    let mut path = Vec::new();
    let mut source = None;
    let mut node = el;
    while let Ok(Some(parent)) = d.parent(node) {
        if source.is_none() {
            source = attr(node, "data-pyro-src");
        }
        let Ok(mut siblings) = d.element_children(parent) else { break };
        let Some(index) = siblings.position(|c| c == node) else { break };
        // The document element's own index under the document is not part of the path.
        if d.parent(parent).ok().flatten().is_some() {
            path.push(index as u32);
        }
        node = parent;
    }
    path.reverse();
    Some(Hit {
        tag: d.tag_name(el).unwrap_or_default().to_ascii_lowercase(),
        id: attr(el, "id").unwrap_or_default(),
        classes: attr(el, "class").unwrap_or_default(),
        rect: (r.x, r.y, r.width, r.height),
        path,
        source,
    })
}
