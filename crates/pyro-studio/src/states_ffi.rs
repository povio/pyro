//! What the Swift shell sees of States (UniFFI): the list of a workspace's States, editing and
//! copy/paste as JSON text, building them as fork profiles, and live frames of them. Thin:
//! every call goes to `states::StatesCore`.
//!
//! Threading: every method blocks until it is done. `materialize` takes seconds (the app boots
//! once, each State after it), `open_frame` and `reset_frame` tens to hundreds of milliseconds:
//! call them off the main thread. The object is safe to call from several threads. Listener
//! callbacks come from the core's threads.
//!
//! Frames: a frame of a State delivers its pixels to the same `FrameListener` as `Studio`'s
//! in-process frames (an `IOSurface` per update), so the canvas draws both alike. Frame ids
//! are the caller's: pick them from the same counter as `Studio.open` so they never collide.
//!
//! States cross the boundary as JSON text in the file format of `states::model` (see its
//! module documentation for the format, the merge rules and one example): `get_state`,
//! `update_state` and `resolve_state` carry whole States, the lists carry `StateInfo`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::engine::{FrameId, FrameSpec, FrameUpdate, Mouse, Sink};
use crate::ffi::{FrameInfo, FrameListener, MouseEvent};
use crate::states::model::{Part, State};
use crate::states::{LiveFrame, ServerStatus, StateStatus, StatesCore, StatesListener};
use crate::surface::Surface;

#[derive(Debug, uniffi::Error)]
pub enum StatesError {
    /// `message` is a sentence a person can read.
    Failed { message: String },
}

impl std::fmt::Display for StatesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StatesError::Failed { message } => f.write_str(message),
        }
    }
}

impl std::error::Error for StatesError {}

fn failed(e: impl ToString) -> StatesError {
    StatesError::Failed { message: e.to_string() }
}

/// A State in a list: enough to draw a row and to know what it changes.
#[derive(uniffi::Record)]
pub struct StateInfo {
    pub id: String,
    pub name: String,
    /// The State it is derived from.
    pub base: Option<String>,
    pub route: Option<String>,
    /// How many mocks, storage entries, form values, steps ... this State itself holds (its differences).
    pub mocks: u32,
    pub storage_entries: u32,
    pub has_auth: bool,
    pub has_environment: bool,
    pub form_values: u32,
    pub forced_pseudo_states: u32,
    pub steps: u32,
    pub notes: String,
}

fn info(s: &State) -> StateInfo {
    StateInfo {
        id: s.id.clone(),
        name: s.name.clone(),
        base: s.base.clone(),
        route: s.route.clone(),
        mocks: s.network.len() as u32,
        storage_entries: (s.storage.cookies.len() + s.storage.local_storage.len() + s.storage.session_storage.len()) as u32,
        has_auth: s.auth.is_some(),
        has_environment: s.environment != Default::default(),
        form_values: s.ui.forms.len() as u32,
        forced_pseudo_states: s.ui.pseudo.len() as u32,
        steps: s.steps.len() as u32,
        notes: s.notes.clone(),
    }
}

/// The parts of a State that can be exported alone: `route`, `network`, `storage`, `auth`,
/// `environment`, `ui`, `steps`, `notes`.
#[uniffi::export]
pub fn state_parts() -> Vec<String> {
    Part::ALL.iter().map(|p| p.name().to_owned()).collect()
}

const POOL: usize = 3;

/// Writes each frame into a rotating `IOSurface` and tells the canvas's `FrameListener`.
struct Surfaces {
    listener: Arc<dyn FrameListener>,
    pools: Mutex<HashMap<FrameId, (Vec<Surface>, usize)>>,
}

struct SinkOf(Arc<Surfaces>);

impl Sink for SinkOf {
    fn frame(&self, u: &FrameUpdate, rgba: &[u8]) {
        let t = Instant::now();
        let pointer = {
            let mut pools = self.0.pools.lock().unwrap_or_else(|e| e.into_inner());
            let (pool, next) = pools.entry(u.frame).or_default();
            if pool.first().is_some_and(|s| s.width != u.width || s.height != u.height) {
                pool.clear();
            }
            if pool.len() < POOL {
                let Some(s) = Surface::new(u.width, u.height) else { return };
                pool.push(s);
                *next = pool.len() - 1;
            } else {
                *next = (*next + 1) % POOL;
            }
            let s = &pool[*next];
            s.write_rgba(rgba);
            s.pointer()
        };
        let copy_ms = t.elapsed().as_secs_f64() * 1000.0;
        self.0.listener.frame(FrameInfo {
            frame: u.frame,
            seq: u.seq,
            width: u.width,
            height: u.height,
            surface: pointer,
            damage_x: u.damage.0,
            damage_y: u.damage.1,
            damage_width: u.damage.2,
            damage_height: u.damage.3,
            full: u.full,
            paint_ms: u.paint_ms,
            raster_ms: u.raster_ms,
            copy_ms,
            since_cause_ms: u.since_cause_ms.map(|ms| ms + copy_ms),
        });
    }
    fn loaded(&self, frame: FrameId, ok: bool) {
        self.0.listener.loaded(frame, ok);
    }
}

/// The States of one workspace: stored in its worktree, built as fork profiles, opened as frames.
/// Make one per workspace; `shutdown` it (or drop it) when the workspace closes.
#[derive(uniffi::Object)]
pub struct States {
    core: Arc<StatesCore>,
    surfaces: Arc<Surfaces>,
    frames: Mutex<HashMap<FrameId, Arc<LiveFrame>>>,
}

impl States {
    fn frame(&self, frame: u32) -> Result<Arc<LiveFrame>, StatesError> {
        self.frames.lock().unwrap().get(&frame).cloned().ok_or_else(|| failed(format!("no open frame {frame}")))
    }
}

#[uniffi::export]
impl States {
    /// `worktree`: the workspace's folder (the States are files in its `.pyro-studio/states`).
    /// `pyro`: the `pyro` binary to serve with; None finds it (`PYRO_BIN`, next to the app).
    /// `frames` hears the pixels of every frame this object opens.
    #[uniffi::constructor]
    pub fn new(worktree: String, pyro: Option<String>, frames: Arc<dyn FrameListener>) -> Arc<States> {
        Arc::new(States {
            core: StatesCore::new(&PathBuf::from(worktree), pyro.map(PathBuf::from)),
            surfaces: Arc::new(Surfaces { listener: frames, pools: Mutex::default() }),
            frames: Mutex::default(),
        })
    }

    /// Who hears about States changed on disk, build status and the fork server. None removes it.
    pub fn set_listener(&self, listener: Option<Arc<dyn StatesListener>>) {
        self.core.set_listener(listener);
    }

    // ───────────────────────────── States ─────────────────────────────

    /// Every State, by name.
    pub fn list_states(&self) -> Vec<StateInfo> {
        self.core.list().iter().map(info).collect()
    }

    /// The State as stored (its differences from its base), as JSON text.
    pub fn get_state(&self, id: String) -> Result<String, StatesError> {
        let s = self.core.get(&id).ok_or_else(|| failed(format!("no State {id:?}")))?;
        Ok(crate::states::model::to_file_text(&s))
    }

    /// The effective State (base chain folded in), as JSON text.
    pub fn resolve_state(&self, id: String) -> Result<String, StatesError> {
        let s = self.core.resolve(&id).map_err(failed)?;
        Ok(crate::states::model::to_file_text(&s))
    }

    /// Creates a State (its id is the name's slug), derived from `base` when given.
    pub fn create_state(&self, name: String, base: Option<String>) -> Result<StateInfo, StatesError> {
        self.core.create(&name, base.as_deref()).map(|s| info(&s)).map_err(failed)
    }

    /// Replaces a State with the JSON text (its `id` names which). Refuses a circle of bases.
    pub fn update_state(&self, json: String) -> Result<StateInfo, StatesError> {
        let s: State = serde_json::from_str(&json).map_err(|e| failed(format!("not a State: {e}")))?;
        self.core.update(s).map(|s| info(&s)).map_err(failed)
    }

    pub fn rename_state(&self, id: String, name: String) -> Result<StateInfo, StatesError> {
        self.core.rename(&id, &name).map(|s| info(&s)).map_err(failed)
    }

    pub fn duplicate_state(&self, id: String, name: String) -> Result<StateInfo, StatesError> {
        self.core.duplicate(&id, &name).map(|s| info(&s)).map_err(failed)
    }

    /// Deletes a State; States derived from it keep what they inherited and move to its base.
    pub fn delete_state(&self, id: String) -> Result<(), StatesError> {
        self.core.delete(&id).map_err(failed)
    }

    /// Clipboard text for a State: all of it (`parts` empty) or only the named parts (see
    /// `state_parts`). `resolved`: with the base folded in rather than only the differences.
    pub fn export_state(&self, id: String, parts: Vec<String>, resolved: bool) -> Result<String, StatesError> {
        let parts: Option<Vec<Part>> = if parts.is_empty() {
            None
        } else {
            Some(parts.iter().map(|p| Part::parse(p).ok_or_else(|| failed(format!("no part {p:?}")))).collect::<Result<_, _>>()?)
        };
        self.core.export(&id, parts.as_deref(), resolved).map_err(failed)
    }

    /// Pastes clipboard text: onto State `onto` (the parts merge in), or as a new State (`name`
    /// names it; a whole copy keeps its own).
    pub fn import_state(&self, text: String, onto: Option<String>, name: Option<String>) -> Result<StateInfo, StatesError> {
        self.core.import(&text, onto.as_deref(), name.as_deref()).map(|s| info(&s)).map_err(failed)
    }

    /// Looks for States changed on disk (git, agents); the listener hears of them too. Cheap:
    /// call it when the app comes to the front and on a timer.
    pub fn rescan(&self) -> Vec<String> {
        self.core.rescan()
    }

    // ───────────────────────────── the app and the server ─────────────────────────────

    /// The workspace's dev server URL; None when it is not running. A different one restarts the fork server.
    pub fn set_app_url(&self, url: Option<String>) {
        self.core.set_app_url(url.as_deref());
    }

    /// The app changed under the States (full reload, HMR applied an edit, the branch moved):
    /// the next `materialize` boots it again and rebuilds every State.
    pub fn bump_generation(&self) -> u64 {
        self.core.bump_generation()
    }

    pub fn server_status(&self) -> ServerStatus {
        self.core.server_status()
    }

    /// The fork server's recent stderr, oldest first.
    pub fn server_logs(&self) -> Vec<String> {
        self.core.server_logs()
    }

    /// Closes every frame and stops the fork server.
    pub fn shutdown(&self) {
        self.frames.lock().unwrap().clear();
        self.core.shutdown();
    }

    // ───────────────────────────── build ─────────────────────────────

    /// Builds the States named (all when empty) and the States they derive from, skipping those
    /// whose content did not change. `status_changed` reports on the way; the result has the final status of each.
    pub fn materialize(&self, ids: Vec<String>) -> Vec<StateStatus> {
        if ids.is_empty() { self.core.materialize(None) } else { self.core.materialize(Some(&ids)) }
    }

    pub fn state_status(&self, id: String) -> Option<StateStatus> {
        self.core.status(&id)
    }

    // ───────────────────────────── frames ─────────────────────────────

    /// Opens State `state` in frame number `frame` at `width` x `height` CSS px: the first
    /// pixels arrive on the `FrameListener`. `min_interval_ms` caps the frame rate (0: none).
    /// The State must be ready (`materialize`).
    pub fn open_frame(&self, frame: u32, state: String, width: u32, height: u32, scale: f64, mobile: bool, min_interval_ms: f64) -> Result<(), StatesError> {
        let spec = FrameSpec { url: String::new(), width, height, scale, mobile };
        let live = self.core.open(&state, spec, frame, min_interval_ms, Box::new(SinkOf(self.surfaces.clone()))).map_err(failed)?;
        self.frames.lock().unwrap().insert(frame, Arc::new(live));
        Ok(())
    }

    /// Reset to state: a fresh fork of the frame's State in the same frame; the interaction
    /// count goes to zero.
    pub fn reset_frame(&self, frame: u32) -> Result<(), StatesError> {
        self.frame(frame)?.reset().map_err(failed)
    }

    /// Clicks, key presses, texts and wheel events since the frame was opened or reset.
    pub fn frame_interactions(&self, frame: u32) -> u64 {
        self.frame(frame).map_or(0, |f| f.interactions())
    }

    pub fn frame_mouse(&self, frame: u32, event: MouseEvent, x: f64, y: f64, dx: f64, dy: f64) -> Result<(), StatesError> {
        let kind = match event {
            MouseEvent::Move => Mouse::Move,
            MouseEvent::Down => Mouse::Down,
            MouseEvent::Up => Mouse::Up,
            MouseEvent::Wheel => Mouse::Wheel,
        };
        self.frame(frame)?.mouse(kind, x, y, dx, dy).map_err(failed)
    }

    pub fn frame_text(&self, frame: u32, text: String) -> Result<(), StatesError> {
        self.frame(frame)?.text(&text).map_err(failed)
    }

    /// A key or chord (`Enter`, `Tab`, `Shift+Tab`, `ArrowDown`, `Control+a`).
    pub fn frame_key(&self, frame: u32, key: String) -> Result<(), StatesError> {
        self.frame(frame)?.key(&key).map_err(failed)
    }

    /// Evaluates a script in the frame's page; the value as JSON text.
    pub fn frame_eval(&self, frame: u32, source: String) -> Result<String, StatesError> {
        self.frame(frame)?.eval(&source).map(|v| v.to_string()).map_err(failed)
    }

    pub fn close_frame(&self, frame: u32) {
        if let Some(f) = self.frames.lock().unwrap().remove(&frame) {
            f.close();
        }
    }
}
