//! What the inspector, the edit session, structure edits and write-back's round trip need of a
//! frame, whichever kind it is: a **Live** frame (a page in this process, driven by
//! [`Engine`](crate::engine::Engine)) or a **State** frame (a fork in a `pyro serve --fork`
//! process, driven over CDP: see `frames`).
//!
//! One trait, exactly the capabilities those modules use. Frames are named by [`FrameId`]; the
//! implementation decides where a frame lives (see `frames::Host`, which routes by id).

use crate::engine::{Engine, FrameId, Forced, Hit, RenderStats};

/// A rectangle's `(x, y, width, height)` in CSS px of the frame's viewport.
pub type RectTuple = (f64, f64, f64, f64);

pub trait FrameHost: Send + Sync {
    /// Runs a script that only reads (inspection) and returns its value as JSON text; it causes no
    /// frame, and what earlier edits changed is painted first, so that the layout it asks for
    /// cannot turn a dirty-tile paint into a full one.
    fn query(&self, frame: FrameId, source: String) -> Result<String, String>;

    /// Runs a script that may change the page (an edit, a scheme switch): the next frame is its
    /// effect. The value as JSON text.
    fn eval(&self, frame: FrameId, source: String) -> Result<String, String>;

    /// The same edit script in each of `frames`, one answer per frame in order. Live frames
    /// change in one command, so one paint pass follows; State frames each paint on their own.
    /// A frame that is gone answers `Err`.
    fn eval_many(&self, frames: Vec<FrameId>, source: String) -> Vec<Result<String, String>>;

    /// The element at `(x, y)` CSS px of the viewport.
    fn hit_test(&self, frame: FrameId, x: f64, y: f64) -> Option<Hit>;

    /// Where the element `path` names is now.
    fn rect(&self, frame: FrameId, path: Vec<u32>) -> Option<RectTuple>;

    /// A number that changes whenever the frame's DOM or styles do.
    fn generation(&self, frame: FrameId) -> Option<u64>;

    /// Forces an interaction state on the element `path` names, with real input (a pointer move
    /// for hover, a held button for active) or `focus()`; whether the frame had the element.
    fn force(&self, frame: FrameId, path: Vec<u32>, state: Forced) -> bool;

    /// Dark (or light) colour scheme: `prefers-color-scheme` and `light-dark()`.
    fn set_scheme(&self, frame: FrameId, dark: bool);

    /// How the frame's renders went so far: dirty tiles against whole viewports.
    fn render_stats(&self, frame: FrameId) -> Option<RenderStats>;

    /// Paints what earlier edits changed before returning (every question does this itself;
    /// this is for a caller that wants the pixels now).
    fn flush(&self, frame: FrameId);

    /// Loads `url` in the frame again (a reload after write-back when nothing reloads the page
    /// itself). `false` for a frame that cannot (State frames run in another process).
    fn navigate(&self, _frame: FrameId, _url: String) -> bool {
        false
    }
}

impl FrameHost for Engine {
    fn query(&self, frame: FrameId, source: String) -> Result<String, String> {
        Engine::query(self, frame, source)
    }
    fn eval(&self, frame: FrameId, source: String) -> Result<String, String> {
        Engine::eval(self, frame, source)
    }
    fn eval_many(&self, frames: Vec<FrameId>, source: String) -> Vec<Result<String, String>> {
        Engine::eval_many(self, frames, source)
    }
    fn hit_test(&self, frame: FrameId, x: f64, y: f64) -> Option<Hit> {
        Engine::hit_test(self, frame, x, y)
    }
    fn rect(&self, frame: FrameId, path: Vec<u32>) -> Option<RectTuple> {
        Engine::rect(self, frame, path)
    }
    fn generation(&self, frame: FrameId) -> Option<u64> {
        Engine::generation(self, frame)
    }
    fn force(&self, frame: FrameId, path: Vec<u32>, state: Forced) -> bool {
        Engine::force(self, frame, path, state)
    }
    fn set_scheme(&self, frame: FrameId, dark: bool) {
        Engine::set_scheme(self, frame, dark);
    }
    fn render_stats(&self, frame: FrameId) -> Option<RenderStats> {
        Engine::render_stats(self, frame)
    }
    fn flush(&self, _frame: FrameId) {
        Engine::flush(self);
    }
    fn navigate(&self, frame: FrameId, url: String) -> bool {
        Engine::navigate(self, frame, url);
        true
    }
}
