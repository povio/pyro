//! Flows (phase 10): States connected into a graph of "this element, this action, leads to that
//! State"; recorded from the canvas, played through real frames, exported as Playwright tests.
//!
//! * [`model`]: the Flow, its nodes and links, validation. Pure data.
//! * [`store`]: one JSON file per flow under `<worktree>/.pyro-studio/flows/`.
//! * [`record`]: input on a frame to semantic [`Step`](crate::states::model::Step)s; "Save as State".
//! * [`play`]: walks a flow through frames, compares each page reached with its State.
//! * [`export`]: Playwright tests (TypeScript) and visual baselines.
//!
//! The UniFFI object over this is `flows_ffi::Flows`.

pub mod export;
pub mod model;
#[cfg(unix)]
pub mod play;
#[cfg(unix)]
pub mod record;
pub mod script;
pub mod store;

pub use model::{Action, Flow, Issue, IssueKind, Link, Node};
pub use store::{FlowError, FlowStore};
