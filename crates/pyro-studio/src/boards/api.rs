//! The operations Studio needs from Boards. Everything else in Studio talks to this trait; the
//! MCP client (`client.rs`) and the fake (`fake.rs`) implement it.

use super::model::*;

/// Why a Boards call did not work. `message` is a sentence to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoardsError {
    /// No network, or the server did not answer: the cache is shown and the call may be retried.
    Offline { message: String },
    /// No token, or it was refused: the app signs in again.
    Unauthorized { message: String },
    RateLimited { retry_after_ms: u64 },
    NotFound { message: String },
    /// Viewer on the board, missing scope.
    Forbidden { message: String },
    Invalid { message: String },
    /// The server answered with an error.
    Server { message: String },
    /// The answer was not what the client expects.
    Protocol { message: String },
}

impl BoardsError {
    pub fn message(&self) -> String {
        match self {
            BoardsError::RateLimited { retry_after_ms } => format!("Boards asked Studio to slow down; trying again in {} s.", retry_after_ms.div_ceil(1000)),
            BoardsError::Offline { message }
            | BoardsError::Unauthorized { message }
            | BoardsError::NotFound { message }
            | BoardsError::Forbidden { message }
            | BoardsError::Invalid { message }
            | BoardsError::Server { message }
            | BoardsError::Protocol { message } => message.clone(),
        }
    }

    pub fn is_offline(&self) -> bool {
        matches!(self, BoardsError::Offline { .. })
    }
}

impl std::fmt::Display for BoardsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for BoardsError {}

pub type Result<T> = std::result::Result<T, BoardsError>;

/// Povio Boards. Cards are addressed by id or ticket key (`PYRO-12`); Boards takes both.
pub trait BoardsApi: Send + Sync {
    /// Who "me" is (for "assign me", "waiting for me"). Boards' MCP has no whoami tool, so the
    /// host supplies it.
    fn current_user(&self) -> Result<Member>;
    fn list_boards(&self, search: Option<&str>) -> Result<Vec<Board>>;
    fn board_overview(&self, board: &str) -> Result<BoardOverview>;
    fn get_card(&self, card: &str) -> Result<CardDetail>;
    fn search_cards(&self, board: &str, query: &CardQuery) -> Result<Vec<Card>>;
    fn create_card(&self, board: &str, card: &NewCard) -> Result<Card>;
    /// Title, description, column (a move), assignees, priority.
    fn update_card(&self, card: &str, update: &CardUpdate) -> Result<Card>;
    fn set_field_value(&self, card: &str, field: &str, value: serde_json::Value) -> Result<()>;
    fn list_comments(&self, card: &str) -> Result<Vec<Comment>>;
    fn create_comment(&self, card: &str, html: &str, parent: Option<&str>) -> Result<Comment>;
    fn list_members(&self, board: &str) -> Result<Vec<Member>>;
    fn list_environments(&self, board: &str) -> Result<Vec<Environment>>;
    fn card_environments(&self, card: &str) -> Result<Vec<Environment>>;

    /// The latest run on a card; None when Robodev never ran there.
    fn agent_run(&self, card: &str) -> Result<Option<AgentRun>>;
    fn start_agent_run(&self, card: &str) -> Result<AgentRun>;
    /// `version` is the `plan_revision` the person reviewed.
    fn approve_plan(&self, run: &str, version: u32) -> Result<()>;
    fn request_plan_changes(&self, run: &str, feedback: &str) -> Result<()>;
    fn answer_agent_question(&self, run: &str, text: &str) -> Result<()>;
    fn cancel_agent_run(&self, run: &str) -> Result<()>;
    fn sign_off(&self, run: &str, revision: &str) -> Result<()>;
    fn send_back(&self, run: &str, feedback: &str) -> Result<()>;
}
