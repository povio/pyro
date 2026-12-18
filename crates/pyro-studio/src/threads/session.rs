//! What a provider adapter implements: a long-lived session per thread (not the one process
//! per turn of `assistant::provider`). The crate is sync + threads + channels, so is this.
//!
//! The rules of the contract:
//! - Methods of [`ProviderSession`] return quickly (they hand work to the provider's own
//!   threads, and never wait for the provider). The orchestrator calls them with its lock held.
//! - Everything the provider does comes back as [`ProviderEvent`]s on the channel in
//!   [`SessionHandle`]. A closed channel means the session is gone.
//! - Events carry the run they belong to; after an interrupt a late event of the old run is
//!   dropped by the orchestrator.

use std::collections::BTreeMap;
use std::sync::mpsc::Receiver;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::model::{ItemId, ItemKind, ItemStatus, RequestId, RequestResponse, RunId, RuntimeMode, RuntimeRequestKind, ThreadId, Usage};

/// An MCP server the session should start, as a stdio command.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// Everything a session needs to start.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionContext {
    pub thread: ThreadId,
    pub cwd: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: RuntimeMode,
    pub mcp_servers: Vec<McpServerConfig>,
    /// The provider's id from an earlier session of this thread: continue that conversation.
    pub resume_session_id: Option<String>,
}

/// One model a provider reports it can use (`id` is what `set_model` takes).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOption {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ProviderEvent {
    /// The provider's own id for the conversation (also sent after a resume).
    SessionStarted { session_id: String },
    ItemStarted { run: RunId, item: ItemId, parent: Option<ItemId>, kind: ItemKind },
    ItemDelta { run: RunId, item: ItemId, text: String },
    ItemCompleted { run: RunId, item: ItemId, status: ItemStatus, output: Option<String> },
    /// The agent wants something decided. It waits until `respond` (or an interrupt).
    RequestOpened { run: RunId, request_id: RequestId, request: RuntimeRequestKind },
    RunCompleted { run: RunId, usage: Usage },
    RunFailed { run: RunId, message: String },
    /// The user's interrupt or the agent's own cancel ended the run; not a failure.
    RunInterrupted { run: RunId },
    /// The session itself failed: it could not start (handshake, resume), or the process died.
    /// Not tied to a run; the orchestrator fails the run in progress, if any, and drops the
    /// session so the next message starts a fresh one. After this the channel closes.
    /// `resume_rejected`: the provider refused to continue the earlier conversation.
    SessionFailed { message: String, resume_rejected: bool },
    /// A small informational line for the thread (a steer the agent did not take, ...).
    Notice { run: Option<RunId>, text: String },
    /// What the provider says about its session, outside any run: a title for the thread (used
    /// while the person has not named it), and the models it offers (kept per provider, so the
    /// pickers can show them) with the one in use. Any part may be missing.
    SessionInfo { title: Option<String>, models: Option<Vec<ModelOption>>, current_model: Option<String> },
}

pub trait ProviderSession: Send {
    /// Starts a turn for `run` with the user's text.
    fn send_turn(&mut self, run: &RunId, text: &str) -> Result<(), String>;
    /// Adds the user's text to the turn in progress. Returns at once: an immediate refusal is the
    /// `Err`, a refusal that arrives later is reported as a [`ProviderEvent::Notice`].
    fn steer(&mut self, text: &str) -> Result<(), String>;
    /// Stops the turn in progress. The session stays usable.
    fn interrupt(&mut self);
    /// Answers a [`ProviderEvent::RequestOpened`].
    fn respond(&mut self, request_id: &RequestId, response: &RequestResponse);
    fn set_model(&mut self, model: Option<&str>, effort: Option<&str>);
    fn set_mode(&mut self, mode: RuntimeMode);
    /// Ends the session and its processes. Dropping the handle's events channel is part of it.
    fn shutdown(&mut self);
}

/// A started session and its event stream.
pub struct SessionHandle {
    pub session: Box<dyn ProviderSession>,
    pub events: Receiver<ProviderEvent>,
}

/// Starts sessions for one provider kind (`"claude_code"`, `"codex"`, ...).
pub trait SessionFactory: Send + Sync {
    fn start(&self, ctx: SessionContext) -> Result<SessionHandle, String>;
}

pub type Factory = Arc<dyn SessionFactory>;
