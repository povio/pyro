//! What the Swift shell sees of Boards and Overview (UniFFI). Records cross as JSON text in the
//! formats of `boards::model`, `boards::moves` and `overview`; the app owns the OAuth sign-in and
//! hands the token over through `BoardsTokens`.
//!
//! Calls that reach Boards block (a network round trip, at most): call them off the main thread.

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::assistant::actions::{ActionError, Actor};
use crate::assistant::AssistantCore;
use crate::assistant_ffi::Assistant;
use crate::boards::api::BoardsError;
use crate::boards::client::{McpClient, DEFAULT_URL};
use crate::boards::model::{Board, Member};
use crate::boards::moves::MoveConfig;
use crate::boards::sync::{BoardsListener, CardChange};
use crate::boards::BoardsHub;
use crate::overview::{build_overview, filter, group, Filter, GroupBy};
use crate::workspace_ffi::Workspaces;

#[derive(Debug, uniffi::Error)]
pub enum BoardsFfiError {
    /// `code`: `Offline`, `Unauthorized`, `NoBoard`, `ConsentNeeded`, `NotFound`, ...
    Failed { code: String, message: String },
}

impl std::fmt::Display for BoardsFfiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BoardsFfiError::Failed { message, .. } => f.write_str(message),
        }
    }
}
impl std::error::Error for BoardsFfiError {}

pub(crate) fn failed(code: &str, message: impl ToString) -> BoardsFfiError {
    BoardsFfiError::Failed { code: code.into(), message: message.to_string() }
}

pub(crate) fn from_boards(e: BoardsError) -> BoardsFfiError {
    match crate::boards::boards_err(e) {
        ActionError::Failed { code, message } => BoardsFfiError::Failed { code, message },
        other => failed("Failed", other),
    }
}

pub(crate) fn from_action(e: ActionError) -> BoardsFfiError {
    match e {
        ActionError::Failed { code, message } => BoardsFfiError::Failed { code, message },
        other => failed("Failed", other.message()),
    }
}

pub(crate) fn js(v: &impl serde::Serialize) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

/// The OAuth bearer token of the signed-in person, or None when signed out.
#[uniffi::export(with_foreign)]
pub trait BoardsTokens: Send + Sync {
    fn token(&self) -> Option<String>;
}

/// Hears about a board. Called on the thread that refreshed.
#[uniffi::export(with_foreign)]
pub trait BoardsEvents: Send + Sync {
    /// `changes_json`: `[{"key": "PYRO-3", "kind": "commented"}]` (`new`, `moved`, `edited`,
    /// `commented`, `agent_changed`, `removed`).
    fn board_changed(&self, board: String, changes_json: String);
    /// Boards became unreachable (the cache is shown) or reachable again.
    fn connection_changed(&self, online: bool, message: Option<String>);
}

struct Bridge(Arc<dyn BoardsEvents>);

impl BoardsListener for Bridge {
    fn board_changed(&self, board: &str, changes: &[CardChange]) {
        self.0.board_changed(board.to_string(), js(&changes));
    }
    fn connection_changed(&self, online: bool, message: Option<String>) {
        self.0.connection_changed(online, message);
    }
}

#[derive(uniffi::Object)]
pub struct Boards {
    pub(crate) hub: Arc<BoardsHub>,
    workspaces: Arc<Workspaces>,
    core: Mutex<Option<Arc<AssistantCore>>>,
    client: Arc<McpClient>,
    listener: Mutex<Option<Arc<dyn BoardsEvents>>>,
}

impl Boards {
    pub(crate) fn core(&self) -> Option<Arc<AssistantCore>> {
        self.core.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn workspaces(&self) -> &Arc<Workspaces> {
        &self.workspaces
    }

    fn perform(&self, name: &str, params: Value) -> Result<Value, BoardsFfiError> {
        match self.core() {
            Some(core) => core.bus().perform_value(name, params, Actor::User),
            None => Err(ActionError::HostUnavailable { message: "Connect the assistant first (Boards.attach).".into() }),
        }
        .map_err(from_action)
    }
}

#[uniffi::export]
impl Boards {
    /// `me_json`: `{"id": "...", "name": "...", "email": "..."}`, from the sign-in (Boards' MCP has no
    /// whoami). `url` defaults to `https://boards.povio.dev/mcp`.
    #[uniffi::constructor]
    pub fn new(workspaces: Arc<Workspaces>, tokens: Arc<dyn BoardsTokens>, url: Option<String>, me_json: String) -> Arc<Boards> {
        let client = Arc::new(McpClient::new(url.as_deref().unwrap_or(DEFAULT_URL), Box::new(move || tokens.token())));
        client.set_me(serde_json::from_str::<Member>(&me_json).ok());
        let manager = workspaces.manager();
        let hub = BoardsHub::new(client.clone(), manager.clone(), manager.data_dir());
        Arc::new(Boards { hub, workspaces, core: Mutex::new(None), client, listener: Mutex::new(None) })
    }

    /// Puts `boards.*` on the assistant's action bus, so card moves are named, logged actions.
    pub fn attach(&self, assistant: Arc<Assistant>) {
        let core = assistant.core_for_boards();
        self.hub.register_actions(core.bus());
        *self.core.lock().unwrap_or_else(|e| e.into_inner()) = Some(core);
    }

    pub fn set_listener(&self, listener: Option<Arc<dyn BoardsEvents>>) {
        *self.listener.lock().unwrap_or_else(|e| e.into_inner()) = listener;
    }

    pub fn set_me(&self, me_json: String) {
        self.client.set_me(serde_json::from_str::<Member>(&me_json).ok());
    }

    /// `[{id, key, title}]`.
    pub fn list_boards(&self) -> Result<String, BoardsFfiError> {
        Ok(js(&self.hub.api.list_boards(None).map_err(from_boards)?))
    }

    /// Links the project to one board (`board_json` is an element of `list_boards`). Shared with
    /// teammates through `.pyro-studio/project.json`.
    pub fn link_project(&self, project: String, board_json: String) -> Result<String, BoardsFfiError> {
        let board: Board = serde_json::from_str(&board_json).map_err(|e| failed("Invalid", e))?;
        Ok(js(&self.hub.link_project(&project, &board).map_err(from_action)?))
    }

    pub fn unlink_project(&self, project: String) -> Result<(), BoardsFfiError> {
        self.hub.unlink_project(&project).map_err(from_action)
    }

    /// `{id, key, title}` or None.
    pub fn linked_board(&self, project: String) -> Option<String> {
        self.hub.linked_board(&project).map(|l| js(&l))
    }

    /// Fetches what changed since the last refresh; never fails (the report says offline).
    /// `{changes, refetched, offline, error}`.
    pub fn refresh(&self, project: String) -> Result<String, BoardsFfiError> {
        let link = self.hub.linked_board(&project).ok_or_else(|| failed("NoBoard", "This project is not linked to a Boards board yet."))?;
        let cache = self.hub.cache(&link.key);
        if let Some(l) = self.listener.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            cache.set_listener(Some(Arc::new(Bridge(l))));
        }
        Ok(js(&cache.refresh()))
    }

    /// The Overview: `{board, cards, waiting, other_workspaces}` from the cached board, the
    /// workspaces and the assistant's threads. `filter_json`: `{search, mine, has_workspace, waiting_only, agent, column}`;
    /// `group_by`: `column`, `status_group`, `assignee` or none. With `group_by` the answer also has `groups`.
    pub fn overview(&self, project: String, filter_json: Option<String>, group_by: Option<String>) -> Result<String, BoardsFfiError> {
        let link = self.hub.linked_board(&project).ok_or_else(|| failed("NoBoard", "This project is not linked to a Boards board yet."))?;
        let snap = self.hub.cache(&link.key).snapshot().ok_or_else(|| failed("NotLoaded", "Refresh the board first."))?;
        let me = self.hub.api.current_user().unwrap_or_default();
        let wss = self.workspaces.manager().list_workspaces(project.clone()).map_err(|e| failed("Workspace", e.message()))?;
        let threads = self.core().map(|c| c.list_threads(Some(project.clone()))).unwrap_or_default();
        let o = build_overview(&snap, &wss, &threads, &me);
        let f: Filter = filter_json.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let kept = filter(&o, &f);
        let mut out = json!({"board": o.board, "cards": kept, "waiting": o.waiting, "other_workspaces": o.other_workspaces, "online": self.hub.cache(&link.key).is_online()});
        let by = match group_by.as_deref() {
            Some("column") => Some(GroupBy::Column),
            Some("status_group") => Some(GroupBy::StatusGroup),
            Some("assignee") => Some(GroupBy::Assignee),
            _ => None,
        };
        if let Some(by) = by {
            let groups: Vec<Value> = group(&kept, by, &snap.overview.columns).into_iter().map(|(name, cards)| json!({"name": name, "cards": cards.iter().map(|c| &c.key).collect::<Vec<_>>()})).collect();
            out["groups"] = json!(groups);
        }
        Ok(out.to_string())
    }

    /// The card moves of a board: `{enabled, consent, rules}`.
    pub fn move_config(&self, board: String) -> String {
        js(&self.hub.move_config(&board))
    }

    pub fn set_move_config(&self, board: String, config_json: String) -> Result<(), BoardsFfiError> {
        let c: MoveConfig = serde_json::from_str(&config_json).map_err(|e| failed("Invalid", e))?;
        self.hub.set_move_config(&board, c);
        Ok(())
    }

    /// The hook for the buttons (call after the action succeeded): `trigger` is `start_work`, `share`,
    /// `sign_off`, `park`, `resume` or `discard`. Through the action bus as `boards.move_card`.
    /// `confirm`: the person answered "Studio will move cards on <board> when you use these
    /// buttons" with yes. Fails with code `ConsentNeeded` (message = the question) until then.
    pub fn move_card(&self, project: String, workspace: String, trigger: String, dry_run: bool, confirm: bool) -> Result<String, BoardsFfiError> {
        Ok(self.perform("boards.move_card", json!({"project": project, "workspace": workspace, "trigger": trigger, "dry_run": dry_run, "confirm": confirm}))?.to_string())
    }

    pub fn undo_move(&self, record: u64) -> Result<String, BoardsFfiError> {
        Ok(self.perform("boards.undo_move", json!({"record": record.to_string()}))?.to_string())
    }

    pub fn flush_pending_moves(&self) -> u32 {
        self.hub.flush_pending() as u32
    }

    /// Robodev on a card: `start`, `approve_plan`, `request_changes`, `answer`, `cancel`, `sign_off`, `send_back`.
    pub fn agent(&self, card: String, op: String, text: Option<String>) -> Result<String, BoardsFfiError> {
        Ok(self.perform("boards.agent", json!({"card": card, "op": op, "text": text}))?.to_string())
    }
}

/// A fake Boards server on a free local port, for the app's `--boardstest` and the Overview/Build
/// screenshots. It accepts the token `test-token`, and its "teammate" and "Robodev" can be driven.
#[derive(uniffi::Object)]
pub struct FakeBoardsServer {
    fake: Arc<crate::boards::fake::FakeBoards>,
    server: Mutex<Option<crate::boards::fake::FakeServer>>,
    url: String,
}

#[uniffi::export]
impl FakeBoardsServer {
    #[uniffi::constructor]
    pub fn start() -> Arc<FakeBoardsServer> {
        let fake = Arc::new(crate::boards::fake::FakeBoards::new());
        let server = crate::boards::fake::FakeServer::start(fake.clone());
        let url = server.url();
        Arc::new(FakeBoardsServer { fake, server: Mutex::new(Some(server)), url })
    }
    pub fn url(&self) -> String {
        self.url.clone()
    }
    /// Takes the server down (connections are refused from then on): Boards "unreachable".
    pub fn stop(&self) {
        self.server.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
    pub fn token(&self) -> String {
        "test-token".into()
    }
    /// `{"id","name","email"}` of the signed-in person of the fake.
    pub fn me_json(&self) -> String {
        json!({"id": "u-me", "name": "Ana Novak", "email": "ana.novak@povio.com"}).to_string()
    }
    /// `{id,key,title}` of the board.
    pub fn board_json(&self) -> String {
        json!({"id": "board-pyro", "key": "PYRO", "title": "Pyro"}).to_string()
    }
    pub fn agent_posts_plan(&self, card: String, plan: String) {
        self.fake.agent_posts_plan(&card, &plan);
    }
    pub fn agent_asks(&self, card: String, question: String) {
        self.fake.agent_asks(&card, &question);
    }
    pub fn agent_opens_pr(&self, card: String, url: String) {
        self.fake.agent_opens_pr(&card, &url);
    }
    pub fn teammate_comments(&self, card: String, who: String, html: String) {
        self.fake.teammate_comments(&card, &who, &html);
    }
    pub fn teammate_edits_description(&self, card: String, html: String) {
        self.fake.teammate_edits_description(&card, &html);
    }
    pub fn set_offline(&self, offline: bool) {
        self.fake.set_offline(offline);
    }
    /// The column title the card is in now.
    pub fn column_of(&self, card: String) -> String {
        self.fake.column_of(&card)
    }
    pub fn card_json(&self, card: String) -> String {
        js(&self.fake.card_now(&card))
    }
    pub fn writes(&self) -> Vec<String> {
        self.fake.writes()
    }
}
