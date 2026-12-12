//! What the Swift shell sees of States (UniFFI): the list of a workspace's States, editing and
//! copy/paste as JSON text, building them as fork profiles, and live frames of them. Thin:
//! every call goes to `states::StatesCore`.
//!
//! Threading: every method blocks until it is done. `materialize` takes seconds (the app boots
//! once, each State after it), `open_frame` and `reset_frame` tens to hundreds of milliseconds:
//! call them off the main thread. The object is safe to call from several threads. Listener
//! callbacks come from the core's threads.
//!
//! Select, inspect and edit: a frame opened here is also known to `Studio` (the same frame id
//! works in `Studio.hit_test`, `layers`, `inspect`, `rects`, `edit_*`, `edit_force`, `edit_dark`,
//! `edit_before` ...), through one registry both objects use (`frames::Remotes::shared`), or
//! the explicit `States.new_attached(.., studio)`. An edit session spans the Live frames and the
//! State frames; `reset_frame` and `open_frame` mark the frame for `Studio.edit_maintain`, which
//! puts the pending overrides back on the fresh fork.
//!
//! Frames: a frame of a State delivers its pixels to the same `FrameListener` as `Studio`'s
//! in-process frames (an `IOSurface` per update), so the canvas draws both alike. Frame ids
//! are the caller's: pick them from the same counter as `Studio.open` so they never collide.
//!
//! States cross the boundary as JSON text in the file format of `states::model` (see its
//! module documentation for the format, the merge rules and one example): `get_state`,
//! `update_state` and `resolve_state` carry whole States, the lists carry `StateInfo`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::engine::{FrameSpec, Mouse};
use crate::ffi::{FrameListener, MouseEvent, SinkOf, Studio, Surfaces};
use crate::frames::{Holder, Remotes};
use crate::states::model::{Part, State};
use crate::states::{LiveFrame, ServerStatus, StateStatus, StatesCore, StatesListener};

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

/// The States of one workspace: stored in its worktree, built as fork profiles, opened as frames.
/// Make one per workspace; `shutdown` it (or drop it) when the workspace closes.
#[derive(uniffi::Object)]
pub struct States {
    core: Arc<StatesCore>,
    surfaces: Arc<Surfaces>,
    frames: Mutex<std::collections::HashMap<u32, Arc<LiveFrame>>>,
    /// Where `Studio` finds this object's frames (select, inspect and edit work on them).
    remotes: Arc<Remotes>,
}

impl States {
    /// The workspace's States, for the objects built on them (`E2e.attach_states`).
    pub(crate) fn core(&self) -> Arc<StatesCore> {
        self.core.clone()
    }

    fn build(worktree: String, pyro: Option<String>, frames: Arc<dyn FrameListener>, remotes: Arc<Remotes>) -> Arc<States> {
        Arc::new(States {
            core: StatesCore::new(&PathBuf::from(worktree), pyro.map(PathBuf::from)),
            surfaces: Surfaces::new(frames),
            frames: Mutex::default(),
            remotes,
        })
    }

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
        States::build(worktree, pyro, frames, Remotes::shared())
    }

    /// As `new`, with the frames made known to `studio` explicitly (its registry): for an app that
    /// has more than one `Studio`. `new` uses the process-wide registry `Studio::new` uses too, so
    /// an app with one of each needs no call to this.
    #[uniffi::constructor]
    pub fn new_attached(worktree: String, pyro: Option<String>, frames: Arc<dyn FrameListener>, studio: Arc<Studio>) -> Arc<States> {
        States::build(worktree, pyro, frames, studio.remotes().clone())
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
        for (f, _) in self.frames.lock().unwrap().drain() {
            self.remotes.unregister(f);
        }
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
        let live = Arc::new(live);
        self.frames.lock().unwrap().insert(frame, live.clone());
        self.remotes.register(frame, live, Some(self.surfaces.clone() as Arc<dyn Holder>));
        Ok(())
    }

    /// Reset to state: a fresh fork of the frame's State in the same frame; the interaction
    /// count goes to zero.
    pub fn reset_frame(&self, frame: u32) -> Result<(), StatesError> {
        self.frame(frame)?.reset().map_err(failed)?;
        // A fresh fork has none of the edit session's overrides: `Studio.edit_maintain` puts them back.
        self.remotes.mark_fresh(frame);
        Ok(())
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
            self.remotes.unregister(frame);
            f.close();
        }
    }
}
