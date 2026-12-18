//! The vocabulary of threads: ids, commands (what a person or a script asks for), events (the
//! facts that get stored) and the projection (what a screen shows, rebuilt from the facts).
//!
//! Everything here is plain data with stable JSON: tagged by `"type"` in snake_case. Events are
//! forward compatible: a type this build does not know reads as [`Event::Unknown`] and is
//! counted, not an error.

use std::collections::BTreeMap;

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
    /// The answers by question id: one entry per question, several values for a multi-select
    /// question. Logs from before questions had ids hold a plain list; it reads as `q1`, `q2`, ...
    Answers {
        #[serde(deserialize_with = "answers_by_id")]
        answers: BTreeMap<String, Vec<String>>,
    },
}

impl RequestResponse {
    /// One answer to a single question with id `q1` (what most callers and tests mean).
    pub fn answer(text: impl Into<String>) -> RequestResponse {
        RequestResponse::Answers { answers: BTreeMap::from([("q1".to_string(), vec![text.into()])]) }
    }
}

fn answers_by_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<BTreeMap<String, Vec<String>>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Shape {
        ById(BTreeMap<String, Vec<String>>),
        Legacy(Vec<String>),
    }
    Ok(match Shape::deserialize(d)? {
        Shape::ById(m) => m,
        Shape::Legacy(list) => list.into_iter().enumerate().map(|(i, a)| (format!("q{}", i + 1), vec![a])).collect(),
    })
}

/// One choice of a question.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

/// One question of a [`RuntimeRequestKind::UserQuestion`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    /// A short heading ("Library"); may be empty.
    #[serde(default)]
    pub header: String,
    pub question: String,
    #[serde(default)]
    pub options: Vec<QuestionOption>,
    #[serde(default)]
    pub multi_select: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", from = "RawRequestKind")]
pub enum RuntimeRequestKind {
    CommandApproval { command: String },
    FileChangeApproval { path: String, summary: String },
    Permission { what: String },
    /// One or more questions asked together; answered together.
    UserQuestion { questions: Vec<Question> },
}

/// The stored shape, which also reads the single-question form older logs hold.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum RawRequestKind {
    CommandApproval { command: String },
    FileChangeApproval { path: String, summary: String },
    Permission { what: String },
    UserQuestion {
        #[serde(default)]
        questions: Vec<Question>,
        #[serde(default)]
        question: Option<String>,
        #[serde(default)]
        options: Vec<String>,
    },
}

impl From<RawRequestKind> for RuntimeRequestKind {
    fn from(raw: RawRequestKind) -> Self {
        match raw {
            RawRequestKind::CommandApproval { command } => RuntimeRequestKind::CommandApproval { command },
            RawRequestKind::FileChangeApproval { path, summary } => RuntimeRequestKind::FileChangeApproval { path, summary },
            RawRequestKind::Permission { what } => RuntimeRequestKind::Permission { what },
            RawRequestKind::UserQuestion { mut questions, question, options } => {
                if questions.is_empty() {
                    if let Some(question) = question {
                        questions.push(Question { id: "q1".into(), question, options: options.into_iter().map(|label| QuestionOption { label, description: String::new() }).collect(), ..Default::default() });
                    }
                }
                RuntimeRequestKind::UserQuestion { questions }
            }
        }
    }
}

impl RuntimeRequestKind {
    /// A single question with free options, id `q1`.
    pub fn question(text: impl Into<String>, options: &[&str]) -> RuntimeRequestKind {
        RuntimeRequestKind::UserQuestion { questions: vec![Question { id: "q1".into(), question: text.into(), options: options.iter().map(|l| QuestionOption { label: (*l).into(), description: String::new() }).collect(), ..Default::default() }] }
    }

    /// One line for a list: what is being asked.
    pub fn summary(&self) -> String {
        match self {
            RuntimeRequestKind::CommandApproval { command } => format!("Run: {command}"),
            RuntimeRequestKind::FileChangeApproval { path, summary } => if summary.is_empty() { format!("Change {path}") } else { format!("Change {path}: {}", summary.lines().next().unwrap_or("")) },
            RuntimeRequestKind::Permission { what } => what.clone(),
            RuntimeRequestKind::UserQuestion { questions } => questions.first().map(|q| q.question.clone()).unwrap_or_default(),
        }
    }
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
    /// The agent's plan; the text may grow with deltas.
    Plan { text: String },
    /// A small informational line (a refused steer, ...).
    Notice { text: String },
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
    Plan { text: String, done: bool },
    Notice { text: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: ItemId,
    pub run: RunId,
    pub body: ItemBody,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// What the run cost, when the provider says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// Tokens in the conversation's context window, and the window's size, when the provider says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_used: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_size: Option<u64>,
}

impl Usage {
    pub fn tokens(input_tokens: u64, output_tokens: u64) -> Usage {
        Usage { input_tokens, output_tokens, ..Default::default() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptReason {
    User,
    Restart,
    /// The agent cancelled the run itself.
    Agent,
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
    /// The provider named the conversation. Only taken while the person has not named the thread.
    ProviderTitle { title: String },
    Archived { archived: bool },
    RolledBack { checkpoint: u32, run: RunId },
    /// The provider session failed outside any run (could not start, died while idle) or took
    /// a run down with it. `resume_rejected`: the provider would not continue the earlier
    /// conversation, so its id is forgotten.
    SessionFailed {
        message: String,
        #[serde(default)]
        resume_rejected: bool,
    },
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
    /// The person named the thread (at creation or by renaming): the provider's title never replaces it.
    #[serde(default)]
    pub title_user: bool,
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
    /// The provider session failed and has not been restarted (the thread shows as failed).
    #[serde(default)]
    pub session_failed: bool,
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
            model: self.model.clone(),
            effort: self.effort.clone(),
            mode: self.mode,
            preview: self.preview(),
        }
    }

    /// The last finished message, flattened to one short line (a streaming reply is not shown
    /// until it is done, so the preview changes once per message, not once per word).
    pub fn preview(&self) -> String {
        for item in self.items.iter().rev() {
            if let ItemBody::UserMessage { text, .. } | ItemBody::AssistantText { text, done: true } = &item.body {
                let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
                if one.is_empty() {
                    continue;
                }
                let mut short: String = one.chars().take(120).collect();
                if one.chars().count() > 120 {
                    short.push('…');
                }
                return short;
            }
        }
        String::new()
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
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub mode: RuntimeMode,
    /// The last finished message on one line.
    #[serde(default)]
    pub preview: String,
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
