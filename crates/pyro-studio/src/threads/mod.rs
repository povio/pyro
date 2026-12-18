//! Agent threads as an event-sourced model (docs/plans/design-tool.md, phase 15).
//!
//! A thread is a conversation with an agent in one workspace. Everything that happens to it is
//! a stored fact ([`model::Event`]); what a screen shows is the projection of those facts
//! ([`model::ThreadProjection`]). Commands go through the pure [`decide`](decide::decide); the
//! [`orchestrator`] stores the result, runs provider sessions and answers their requests.
//! Provider adapters implement [`session::SessionFactory`]; [`fake`] is a scripted one.

pub mod checkpoint;
pub mod decide;
pub mod fake;
pub mod model;
pub mod orchestrator;
pub mod project;
pub mod providers;
pub mod session;
pub mod store;

pub use model::*;
pub use orchestrator::{McpBridge, Options, Orchestrator, ProviderModels, ShellChange, ShellEvent, ShellSubscription, ThreadSubscription};
pub use session::{Factory, McpServerConfig, ModelOption, ProviderEvent, ProviderSession, SessionContext, SessionFactory, SessionHandle};
