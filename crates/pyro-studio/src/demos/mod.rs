//! Demos and videos (phase 14): guided walkthroughs on top of States, played live in the tool or
//! exported as narrated videos through the `feature-video` skill.
//!
//! * [`model`]: the Demo, its steps, focus tags, languages, length estimates. Pure data.
//! * [`store`]: one JSON file per demo under `<worktree>/.pyro-studio/demos/<folder>/`, the
//!   library (folders, search, status, length).
//! * [`resolve`]: focus targets that survive code changes (source tag + accessible fallback).
//! * [`play`]: live playback over frames, and the replay everything else uses.
//! * [`check`]: staleness against the last render.
//! * [`export`]: `script.json` + captures for the skill, byte-stable.
//! * [`render`]: export + the skill's `render.mjs`, pluggable narration.
//! * [`record`]: live motion recordings with a visible pointer.
//!
//! The UniFFI object over this is `demos_ffi::Demos`; `src/bin/studio-demos.rs` runs `check`,
//! `export` and `render` without the app (CI).

pub mod model;
pub mod store;

pub mod check;
pub mod export;
pub mod play;
pub mod record;
pub mod render;
pub mod resolve;

pub use model::{Demo, DemoStatus, DemoStep, FocusTarget, Overlay};
pub use store::{DemoError, DemoStore};
