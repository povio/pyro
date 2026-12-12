//! The vocabulary of threads: ids, commands (what a person or a script asks for), events (the
//! facts that get stored) and the projection (what a screen shows, rebuilt from the facts).
//!
//! Everything here is plain data with stable JSON: tagged by `"type"` in snake_case. Events are
//! forward compatible: a type this build does not know reads as [`Event::Unknown`] and is
//! counted, not an error.

use serde::{Deserialize, Serialize};

pub type ThreadId = String;
pub type WorkspaceId = String;
pub type RunId = String;
pub type ItemId = String;
pub type MessageId = String;
pub type RequestId = String;
/// Chosen by the caller; the same id sent twice is one command.
pub type CommandId = String;
/// Position in one thread's log, starting at 1.
pub type Sequence = u64;

/// A command with the id that makes sending it twice harmless.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    pub id: CommandId,
    pub thread: ThreadId,
    pub command: Command,
}

impl Envelope {
    pub fn new(id: impl Into<String>, thread: impl Into<String>, command: Command) -> Envelope {
        Envelope { id: id.into(), thread: thread.into(), command }
    }
}

/// How much the agent may do without asking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeMode {
    /// Every request asks.
    #[default]
    ApprovalRequired,
    /// File changes are accepted; the rest asks.
    AutoAcceptEdits,
    /// File changes and commands are accepted.
    Auto,
    /// Everything but questions is accepted.
    FullAccess,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    CreateThread { workspace: WorkspaceId, cwd: String, provider: String, title: Option<String>, model: Option<String>, effort: Option<String>, mode: RuntimeMode },
    /// Starts a run when the thread is idle, otherwise joins the queue.
    SendMessage { message_id: MessageId, text: String },
    /// Goes into the run in progress; on an idle thread it is a plain send.
    Steer { message_id: MessageId, text: String },
    /// Always joins the queue, even on an idle thread (it stays until `RunNext` or a send).
    QueueMessage { message_id: MessageId, text: String },
    UnqueueMessage { message_id: MessageId },
    ReorderQueue { order: Vec<MessageId> },
    /// Starts the first queued message on an idle thread. The orchestrator sends it itself when a run completes.
    RunNext,
    InterruptRun,
    RespondToRequest { request_id: RequestId, response: RequestResponse },
    SetModel { model: Option<String> },
    SetEffort { effort: Option<String> },
    SetRuntimeMode { mode: RuntimeMode },
    Rename { title: String },
    Archive { archived: bool },
    Delete,
    /// Restores the files as they were when run `checkpoint` started and drops that run and later ones.
    RollBack { checkpoint: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Accept,
    AcceptForSession,
    Decline,
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RequestResponse {
    Decision { decision: Decision },
    Answers { answers: Vec<String> },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RuntimeRequestKind {
    CommandApproval { command: String },
    FileChangeApproval { path: String, summary: String },
    Permission { what: String },
    UserQuestion { question: String, options: Vec<String> },
}

impl RuntimeRequestKind {
    /// The name an "accept for session" grant is kept under.
    pub fn grant_key(&self) -> &'static str {
        match self {
            RuntimeRequestKind::CommandApproval { .. } => "command",
            RuntimeRequestKind::FileChangeApproval { .. } => "file_change",
            RuntimeRequestKind::Permission { .. } => "permission",
            RuntimeRequestKind::UserQuestion { .. } => "question",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    Running,
    Completed,
    Failed,
}

/// What an item is when it starts (events) ...
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ItemKind {
    AssistantText,
    Reasoning,
    ToolCall { name: String, input: String },
    FileChange { path: String, summary: String },
    Subagent { name: String },
    Error { message: String },
}

/// ... and what it has become (projection).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ItemBody {
    UserMessage { text: String, steer: bool },
    AssistantText { text: String, done: bool },
    Reasoning { text: String, done: bool },
    ToolCall { name: String, input: String, status: ItemStatus, output: String },
    FileChange { path: String, summary: String },
    Subagent { name: String, status: ItemStatus, items: Vec<Item> },
    Request { request_id: RequestId, request: RuntimeRequestKind, response: Option<RequestResponse>, auto: bool },
    Error { message: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: ItemId,
    pub run: RunId,
    pub body: ItemBody,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptReason {
    User,
    Restart,
}

/// The stored facts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    ThreadCreated { workspace: WorkspaceId, cwd: String, provider: String, title: Option<String>, model: Option<String>, effort: Option<String>, mode: RuntimeMode },
    UserMessage { message_id: MessageId, text: String, run: RunId, steer: bool },
    MessageQueued { message_id: MessageId, text: String },
    MessageUnqueued { message_id: MessageId },
    QueueReordered { order: Vec<MessageId> },
    RunStarted { run: RunId, message_id: MessageId },
    CheckpointRecorded { run: RunId, number: u32, git_ref: String },
    ProviderSessionStarted { session_id: String },
    ItemStarted { run: RunId, item: ItemId, parent: Option<ItemId>, kind: ItemKind },
    ItemDelta { item: ItemId, text: String },
    ItemCompleted { item: ItemId, status: ItemStatus, output: Option<String> },
    RuntimeRequestOpened { run: RunId, request_id: RequestId, request: RuntimeRequestKind },
    RuntimeRequestResolved { request_id: RequestId, response: RequestResponse, auto: bool },
    RunCompleted { run: RunId, usage: Usage },
    RunFailed { run: RunId, message: String },
    RunInterrupted { run: RunId, reason: InterruptReason },
    ModelSet { model: Option<String> },
    EffortSet { effort: Option<String> },
    RuntimeModeSet { mode: RuntimeMode },
    Renamed { title: String },
    Archived { archived: bool },
    RolledBack { checkpoint: u32, run: RunId },
    ThreadDeleted,
    /// An event type a newer build wrote.
    #[serde(other)]
    Unknown,
}

/// One line of the log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stored {
    pub seq: Sequence,
    /// Milliseconds since the Unix epoch.
    pub at: u64,
    /// The command that caused it, if a person or script sent one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd: Option<CommandId>,
    pub event: Event,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Completed,
    Failed,
    Interrupted,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub id: RunId,
    pub message_id: MessageId,
    pub status: RunStatus,
    pub error: Option<String>,
    pub usage: Option<Usage>,
    pub checkpoint: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueuedMessage {
    pub message_id: MessageId,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PendingRequest {
    pub request_id: RequestId,
    pub run: RunId,
    pub request: RuntimeRequestKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckpointInfo {
    pub number: u32,
    pub run: RunId,
    pub git_ref: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    #[default]
    Idle,
    Running,
    WaitingForUser,
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ThreadProjection {
    pub id: ThreadId,
    pub exists: bool,
    pub deleted: bool,
    pub title: String,
    /// True once the title was given or taken from the first message; later messages leave it.
    pub title_locked: bool,
    pub workspace: WorkspaceId,
    pub cwd: String,
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: RuntimeMode,
    pub archived: bool,
    pub status: ThreadStatus,
    pub runs: Vec<Run>,
    pub items: Vec<Item>,
    pub queue: Vec<QueuedMessage>,
    pub pending: Vec<PendingRequest>,
    pub checkpoints: Vec<CheckpointInfo>,
    /// Kinds of request the person accepted "for the session"; they are accepted without asking.
    pub grants: Vec<String>,
    /// The provider's own id for the conversation, to resume it after a restart.
    pub provider_session_id: Option<String>,
    pub last_seq: Sequence,
    pub updated_at: u64,
    /// Events of a type this build does not know.
    pub skipped_events: u64,
}

impl ThreadProjection {
    pub fn new(id: &str) -> ThreadProjection {
        ThreadProjection { id: id.to_string(), ..Default::default() }
    }

    pub fn active_run(&self) -> Option<&Run> {
        self.runs.iter().rev().find(|r| r.status == RunStatus::Running)
    }

    pub fn next_run_id(&self) -> RunId {
        format!("run-{}", self.runs.len() + 1)
    }

    pub fn summary(&self) -> ThreadSummary {
        ThreadSummary {
            id: self.id.clone(),
            title: self.title.clone(),
            workspace: self.workspace.clone(),
            provider: self.provider.clone(),
            status: self.status,
            pending_requests: self.pending.len() as u32,
            queued: self.queue.len() as u32,
            archived: self.archived,
            updated_at: self.updated_at,
        }
    }
}

/// One row of the thread list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThreadSummary {
    pub id: ThreadId,
    pub title: String,
    pub workspace: WorkspaceId,
    pub provider: String,
    pub status: ThreadStatus,
    pub pending_requests: u32,
    pub queued: u32,
    pub archived: bool,
    pub updated_at: u64,
}

/// Why a command was not carried out, in words for a person.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub message: String,
}

impl Refusal {
    pub fn new(message: impl Into<String>) -> Refusal {
        Refusal { message: message.into() }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Refusal {}
