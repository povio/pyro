//! What Povio Boards says, as Studio keeps it. Field names follow the tool descriptions of the
//! Boards MCP server (`ticketKey`, `columnId`, `statusGroup` ...); the exact response shapes are
//! ASSUMED (see `boards/mod.rs`): every struct reads leniently (`default`, aliases) so a field
//! the server does not send is empty rather than an error.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Board {
    pub id: String,
    /// The board key (`PYRO`): the front of ticket keys.
    pub key: String,
    pub title: String,
}

/// Verified: columns carry `statusGroup` todo | in_progress | done (the Boards model notes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusGroup {
    #[default]
    Todo,
    InProgress,
    Done,
}

impl StatusGroup {
    pub fn label(self) -> &'static str {
        match self {
            StatusGroup::Todo => "To do",
            StatusGroup::InProgress => "In progress",
            StatusGroup::Done => "Done",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Column {
    pub id: String,
    #[serde(alias = "name")]
    pub title: String,
    pub position: u32,
    pub color: Option<String>,
    #[serde(alias = "status_group")]
    pub status_group: StatusGroup,
    pub card_count: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Member {
    pub id: String,
    pub name: String,
    pub email: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FieldDef {
    pub id: String,
    pub name: String,
    /// `text`, `person`, `select`, `url` ...
    pub kind: String,
}

/// The status of the latest agent (Robodev) run on a card. Verified: these are the values the
/// `agent_status` filter of `search_cards` accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    /// The run waits for the reader.
    WaitingOnMe,
    /// The run waits for someone else.
    Waiting,
    Working,
    Pending,
    Completed,
    Problem,
    Stopped,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Card {
    pub id: String,
    /// `PYRO-12`.
    #[serde(alias = "ticketKey", alias = "ticket_key")]
    pub key: String,
    pub title: String,
    /// HTML, as Boards stores it.
    #[serde(alias = "description")]
    pub description_html: String,
    pub column_id: String,
    pub priority: Option<String>,
    pub workflow_type: Option<String>,
    pub assignees: Vec<Member>,
    pub custom_fields: BTreeMap<String, Value>,
    pub agent_status: Option<AgentStatus>,
    pub pr_url: Option<String>,
    pub branch: Option<String>,
    /// Milliseconds since 1970.
    pub updated_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Comment {
    pub id: String,
    pub card_key: String,
    pub author: Member,
    pub html: String,
    pub parent_id: Option<String>,
    pub created_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Attachment {
    pub id: String,
    pub name: String,
    pub content_type: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CardDetail {
    pub card: Card,
    pub comments: Vec<Comment>,
    pub attachments: Vec<Attachment>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BoardOverview {
    pub board: Board,
    pub columns: Vec<Column>,
    pub cards: Vec<Card>,
    pub members: Vec<Member>,
    pub fields: Vec<FieldDef>,
}

impl BoardOverview {
    pub fn column(&self, id: &str) -> Option<&Column> {
        self.columns.iter().find(|c| c.id == id)
    }
    pub fn card(&self, key: &str) -> Option<&Card> {
        self.cards.iter().find(|c| c.key.eq_ignore_ascii_case(key) || c.id == key)
    }
    pub fn group_of(&self, card: &Card) -> Option<StatusGroup> {
        self.column(&card.column_id).map(|c| c.status_group)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Environment {
    pub id: String,
    pub name: String,
    pub branch: Option<String>,
}

// ───────────────────────────── the agent (Robodev) ─────────────────────────────

/// What a run waits for. Verified in kind (plan approval, question answer, sign-off with
/// `mode.wait` and `mode.revision`); the encoding is assumed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentWait {
    PlanApproval { revision: u32 },
    Question { text: String },
    SignOff { what: String, revision: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentMessageKind {
    Plan,
    Question,
    Answer,
    Result,
    Review,
    Status,
    /// What a person said to the agent (feedback on a plan).
    Feedback,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentMessage {
    pub id: String,
    pub kind: AgentMessageKind,
    pub text: String,
    pub at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRun {
    pub id: String,
    pub card_key: String,
    pub status: AgentStatus,
    /// "Robodev is planning", in plain words.
    pub status_text: String,
    pub plan_revision: u32,
    pub pr_url: Option<String>,
    pub wait: Option<AgentWait>,
    pub messages: Vec<AgentMessage>,
}

// ───────────────────────────── inputs ─────────────────────────────

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CardQuery {
    pub search: Option<String>,
    /// A person id, email or name.
    pub assignee: Option<String>,
    pub agent_status: Option<AgentStatus>,
    pub page: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NewCard {
    pub title: String,
    pub description_html: Option<String>,
    pub column_id: Option<String>,
    pub assignees: Vec<String>,
    pub priority: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CardUpdate {
    pub title: Option<String>,
    pub description_html: Option<String>,
    pub column_id: Option<String>,
    /// Replaces nothing but the listed people (Boards: "only the person properties listed change").
    pub assignees: Option<Vec<String>>,
    pub priority: Option<String>,
}

impl CardUpdate {
    pub fn is_empty(&self) -> bool {
        self == &CardUpdate::default()
    }
}
