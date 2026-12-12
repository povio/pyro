//! States (phase 6): named situations of the app a screen can be shown in, stored in the
//! worktree, materialized as fork-mode profiles and opened in live frames.
//!
//! * [`model`]: the State record, base + overrides, copy/paste text. Pure data.
//! * [`store`]: one JSON file per State under `<worktree>/.pyro-studio/states/`.
//! * [`server`]: the workspace's `pyro serve --fork` process.
//! * [`materialize`]: States as profiles (root = the app loaded once), cached by content hash.
//! * [`StatesCore`]: the four together, plus [`LiveFrame`]: an open frame of a State that takes
//!   input, counts interactions and can **Reset to state**.
//!
//! The UniFFI object over this is `states_ffi::States`.

pub mod materialize;
pub mod model;
pub mod server;
pub mod store;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::Value;

use crate::engine::{FrameId, FrameSpec, FrameUpdate, Mouse, Sink};
use crate::remote::RemoteFrame;

pub use materialize::{Materializer, Phase, StateStatus};
pub use model::{Part, State};
pub use server::{ForkServer, ServerPhase, ServerStatus};
pub use store::{Store, StoreError};

/// Who hears about changes. Called on the core's threads: hop to the main thread before
/// touching views, and do not call back into the object from inside a callback.
#[cfg_attr(target_os = "macos", uniffi::export(with_foreign))]
pub trait StatesListener: Send + Sync {
    /// States were added, changed or removed on disk (by this object or by git or an agent).
    fn states_changed(&self, ids: Vec<String>);
    /// A State started building, became ready or failed.
    fn status_changed(&self, status: StateStatus);
    /// The fork server started, stopped or died.
    fn server_changed(&self, status: ServerStatus);
}

/// A sink the frame keeps across resets: the canvas's surface does not change.
#[derive(Clone)]
struct SharedSink(Arc<Mutex<Box<dyn Sink>>>);

impl Sink for SharedSink {
    fn frame(&self, update: &FrameUpdate, rgba: &[u8]) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).frame(update, rgba);
    }
    fn loaded(&self, frame: FrameId, ok: bool) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).loaded(frame, ok);
    }
}

/// A State's fork profile on the running fork server (see [`StatesCore::fork_start`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForkStart {
    /// The server's WebSocket endpoint.
    pub endpoint: String,
    /// The State's profile id on it.
    pub profile: u64,
}

/// The States of one workspace.
pub struct StatesCore {
    worktree: PathBuf,
    store: Store,
    server: ForkServer,
    mat: Materializer,
    generation: AtomicU64,
    listener: Mutex<Option<Arc<dyn StatesListener>>>,
}

impl StatesCore {
    /// `worktree`: the workspace's folder (States live in its `.pyro-studio/states`). `pyro`:
    /// the binary to serve with; `None` finds it (`PYRO_BIN`, next to the app, this repository's build).
    pub fn new(worktree: &Path, pyro: Option<PathBuf>) -> Arc<StatesCore> {
        Arc::new(StatesCore {
            worktree: worktree.to_owned(),
            store: Store::open(worktree),
            server: ForkServer::new(pyro),
            mat: Materializer::new(),
            generation: AtomicU64::new(1),
            listener: Mutex::new(None),
        })
    }

    pub fn set_listener(&self, listener: Option<Arc<dyn StatesListener>>) {
        *self.listener.lock().unwrap() = listener;
    }

    fn listener(&self) -> Option<Arc<dyn StatesListener>> {
        self.listener.lock().unwrap().clone()
    }

    fn changed(&self, ids: Vec<String>) {
        if let (Some(l), false) = (self.listener(), ids.is_empty()) {
            l.states_changed(ids);
        }
    }

    pub fn worktree(&self) -> &Path {
        &self.worktree
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    // ───────────────────────────── States ─────────────────────────────

    pub fn list(&self) -> Vec<State> {
        self.store.list()
    }

    pub fn get(&self, id: &str) -> Option<State> {
        self.store.get(id)
    }

    pub fn resolve(&self, id: &str) -> Result<State, StoreError> {
        self.store.resolve(id)
    }

    pub fn create(&self, name: &str, base: Option<&str>) -> Result<State, StoreError> {
        let s = self.store.create(name, base)?;
        self.changed(vec![s.id.clone()]);
        Ok(s)
    }

    pub fn update(&self, state: State) -> Result<State, StoreError> {
        let s = self.store.update(state)?;
        let mut ids = vec![s.id.clone()];
        ids.extend(self.store.descendants(&s.id));
        self.changed(ids);
        Ok(s)
    }

    pub fn rename(&self, id: &str, name: &str) -> Result<State, StoreError> {
        let s = self.store.rename(id, name)?;
        self.changed(vec![s.id.clone()]);
        Ok(s)
    }

    pub fn duplicate(&self, id: &str, name: &str) -> Result<State, StoreError> {
        let s = self.store.duplicate(id, name)?;
        self.changed(vec![s.id.clone()]);
        Ok(s)
    }

    pub fn delete(&self, id: &str) -> Result<(), StoreError> {
        let children = self.store.descendants(id);
        self.store.delete(id)?;
        self.mat.forget(id);
        let mut ids = vec![id.to_owned()];
        ids.extend(children);
        self.changed(ids);
        Ok(())
    }

    pub fn export(&self, id: &str, parts: Option<&[Part]>, resolved: bool) -> Result<String, StoreError> {
        self.store.export(id, parts, resolved)
    }

    pub fn import(&self, text: &str, onto: Option<&str>, name: Option<&str>) -> Result<State, StoreError> {
        let s = self.store.import(text, onto, name)?;
        let mut ids = vec![s.id.clone()];
        ids.extend(self.store.descendants(&s.id));
        self.changed(ids);
        Ok(s)
    }

    /// Looks for States changed on disk; tells the listener. The app calls it on a timer or
    /// when it comes to the front.
    pub fn rescan(&self) -> Vec<String> {
        let ids = self.store.rescan();
        self.changed(ids.clone());
        ids
    }

    // ───────────────────────────── the app and the server ─────────────────────────────

    /// The workspace's dev server URL (`None`: it stopped). A different URL restarts the fork server.
    pub fn set_app_url(&self, url: Option<&str>) {
        if self.server.set_app_url(url) || url.is_none() {
            if let Some(l) = self.listener() {
                l.server_changed(self.server.status());
            }
        }
    }

    /// The app changed under the States (it reloaded, HMR applied an edit, the branch moved):
    /// the next [`StatesCore::materialize`] boots the root again and rebuilds every State.
    pub fn bump_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn server_status(&self) -> ServerStatus {
        self.server.status()
    }

    pub fn server_logs(&self) -> Vec<String> {
        self.server.logs()
    }

    /// Stops the fork server and every frame forked from it.
    pub fn shutdown(&self) {
        self.server.stop();
        if let Some(l) = self.listener() {
            l.server_changed(self.server.status());
        }
    }

    // ───────────────────────────── materialize and open ─────────────────────────────

    /// Builds the States `ids` (all when `None`) that are not built or changed since: bases
    /// before their derived States, unchanged ones skipped (content hash). Blocks until done;
    /// `status_changed` reports each State on the way.
    pub fn materialize(&self, ids: Option<&[String]>) -> Vec<StateStatus> {
        let listener = self.listener();
        let before = self.server.status();
        let report = |s: &StateStatus| {
            if let Some(l) = &listener {
                l.status_changed(s.clone());
            }
        };
        let out = self.mat.materialize(&self.store, &self.server, &self.worktree, self.generation.load(Ordering::SeqCst), ids, &report);
        let after = self.server.status();
        if let (Some(l), true) = (&listener, before != after) {
            l.server_changed(after);
        }
        out
    }

    pub fn status(&self, id: &str) -> Option<StateStatus> {
        self.mat.status(id)
    }

    /// The workspace's dev server URL the States load (`set_app_url`).
    pub fn app_url(&self) -> Option<String> {
        self.server.app_url()
    }

    /// Where a client forks State `id`: the running fork server's endpoint and the State's profile
    /// id, when the State is built (`materialize`) on the server that is running now. A client
    /// connects to `endpoint?profile=<profile>` and takes the page (`Pyro.acquirePreparedPage`).
    pub fn fork_start(&self, id: &str) -> Option<ForkStart> {
        let profile = self.mat.profile(id)?;
        let (server, epoch) = self.server.server().ok()?;
        (self.mat.built_epoch() == Some(epoch)).then(|| ForkStart { endpoint: server.ws_url(), profile })
    }

    /// Opens a frame of State `id`: a fork of its profile at `spec`'s size (`spec.url` is
    /// unused: the State has it), its pixels delivered to `sink` as `frame`, the first at once.
    /// `min_interval_ms` caps the frame rate (0: as fast as they are acked).
    pub fn open(self: &Arc<Self>, id: &str, spec: FrameSpec, frame: FrameId, min_interval_ms: f64, sink: Box<dyn Sink>) -> Result<LiveFrame, String> {
        self.open_with_capacity(id, spec, frame, min_interval_ms, sink, None)
    }

    /// As [`StatesCore::open`], with the frame's shared file sized for `capacity_px` pixels (a
    /// test of the file growing when the page lays out larger than it).
    pub fn open_with_capacity(self: &Arc<Self>, id: &str, spec: FrameSpec, frame: FrameId, min_interval_ms: f64, sink: Box<dyn Sink>, capacity_px: Option<usize>) -> Result<LiveFrame, String> {
        let live = LiveFrame {
            core: self.clone(),
            state: id.to_owned(),
            spec,
            frame,
            interval: min_interval_ms,
            capacity_px,
            sink: SharedSink(Arc::new(Mutex::new(sink))),
            remote: Mutex::new(None),
            interactions: AtomicU64::new(0),
            pressed: AtomicBool::new(false),
        };
        let remote = live.connect()?;
        *live.remote.lock().unwrap() = Some(remote);
        Ok(live)
    }
}

/// An open frame of a State: input in, pixels out to the sink it was opened with.
pub struct LiveFrame {
    core: Arc<StatesCore>,
    state: String,
    spec: FrameSpec,
    frame: FrameId,
    interval: f64,
    capacity_px: Option<usize>,
    sink: SharedSink,
    remote: Mutex<Option<RemoteFrame>>,
    interactions: AtomicU64,
    /// A forced `Active` state holds the pointer button down.
    pub(crate) pressed: AtomicBool,
}

impl LiveFrame {
    fn connect(&self) -> Result<RemoteFrame, String> {
        // The fork server died (or was stopped) since the States were built: it starts again
        // here, and its profiles are built again before the frame asks for one.
        let (server, epoch) = self.core.server.server()?;
        if self.core.mat.built_epoch().is_some_and(|e| e != epoch) {
            self.core.materialize(None);
        }
        let profile = self.core.mat.profile(&self.state).ok_or_else(|| {
            match self.core.mat.status(&self.state) {
                Some(s) if s.phase == Phase::Failed => format!("State {:?} failed to build: {}", self.state, s.message),
                Some(s) if s.phase == Phase::Building => format!("State {:?} is still building", self.state),
                _ => format!("State {:?} is not materialized", self.state),
            }
        })?;
        let mut spec = self.spec.clone();
        if let Ok(e) = self.core.store.resolve(&self.state) {
            if let Some(dpr) = e.environment.dpr {
                spec.scale = dpr;
            }
        }
        server.open_with_capacity(profile, self.frame, &spec, self.interval, Box::new(self.sink.clone()), self.capacity_px)
    }

    fn with<T>(&self, f: impl FnOnce(&RemoteFrame) -> Result<T, String>) -> Result<T, String> {
        let g = self.remote.lock().unwrap();
        f(g.as_ref().ok_or("the frame is closed")?)
    }

    pub fn state(&self) -> &str {
        &self.state
    }

    pub fn frame(&self) -> FrameId {
        self.frame
    }

    /// A pointer event at `(x, y)` CSS px (`dx`, `dy`: a wheel's deltas). Moves do not count as interactions.
    pub fn mouse(&self, kind: Mouse, x: f64, y: f64, dx: f64, dy: f64) -> Result<(), String> {
        if !matches!(kind, Mouse::Move) {
            self.interactions.fetch_add(1, Ordering::Relaxed);
        }
        self.with(|r| r.mouse(kind, x, y, dx, dy))
    }

    pub fn text(&self, text: &str) -> Result<(), String> {
        self.interactions.fetch_add(1, Ordering::Relaxed);
        self.with(|r| r.insert_text(text))
    }

    /// A key or chord (`Enter`, `Tab`, `Shift+Tab`, `ArrowDown`, `Control+a`).
    pub fn key(&self, key: &str) -> Result<(), String> {
        self.interactions.fetch_add(1, Ordering::Relaxed);
        self.with(|r| r.press(key))
    }

    /// Evaluates a script in the page (not an interaction: it is for reading, and for tests).
    pub fn eval(&self, expression: &str) -> Result<Value, String> {
        self.with(|r| r.eval(expression))
    }

    /// The frame's viewport in CSS px.
    pub fn viewport(&self) -> (u32, u32) {
        (self.spec.width, self.spec.height)
    }

    /// A read-only script (inspection): its value as JSON text, as `Engine::query` gives it. What an
    /// earlier edit changed is painted first (waits for that frame, at most 100 ms).
    pub fn query_json(&self, source: &str) -> Result<String, String> {
        self.with(|r| {
            r.flush();
            r.evaluate_json(source, false)
        })
    }

    /// As [`LiveFrame::query_json`] without waiting for pending paints (for what does not lay out).
    pub fn query_json_now(&self, source: &str) -> Result<String, String> {
        self.with(|r| r.evaluate_json(source, false))
    }

    /// A script that may change the page (an edit): the frame that follows is its effect.
    pub fn edit_json(&self, source: &str) -> Result<String, String> {
        self.with(|r| r.evaluate_json(source, true))
    }

    /// A pointer event that is not the user's (forced states): not an interaction.
    pub(crate) fn pointer(&self, kind: Mouse, x: f64, y: f64) -> Result<(), String> {
        self.with(|r| r.mouse(kind, x, y, 0.0, 0.0))
    }

    pub fn set_scheme(&self, dark: bool) -> Result<(), String> {
        self.with(|r| r.set_scheme(dark))
    }

    /// Waits until the frame an earlier edit caused is painted (at most 100 ms).
    pub fn flush(&self) {
        let _ = self.with(|r| {
            r.flush();
            Ok(())
        });
    }

    /// Dirty tiles against whole viewports since the frame was opened or reset.
    pub fn render_stats(&self) -> Option<crate::engine::RenderStats> {
        self.remote.lock().unwrap().as_ref().map(|r| r.stats())
    }

    /// How many clicks, key presses, texts and wheel events the page took since it was opened
    /// or reset. Above zero, the frame has drifted from its State: show "Reset to state".
    pub fn interactions(&self) -> u64 {
        self.interactions.load(Ordering::Relaxed)
    }

    /// Reset to state: drops the page and opens a fresh fork of the State's profile into the
    /// same sink and frame id. The first pixels of the new page arrive as for an open. Fails
    /// (the old page is gone) when the State is not ready any more.
    pub fn reset(&self) -> Result<(), String> {
        drop(self.remote.lock().unwrap().take());
        let remote = self.connect()?;
        *self.remote.lock().unwrap() = Some(remote);
        self.interactions.store(0, Ordering::Relaxed);
        Ok(())
    }

    /// Closes the page (dropping the frame does the same).
    pub fn close(&self) {
        drop(self.remote.lock().unwrap().take());
    }
}

/// Milliseconds since `t`.
pub fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}
