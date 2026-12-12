//! Povio Boards in Studio: the client, a local cache, and cards that move with the buttons.
//!
//! # What is verified and what is assumed
//!
//! Verified against documentation (the tool list and JSON schemas the Boards MCP server
//! publishes, plus the Boards notes in the project memory): the server is
//! `https://boards.povio.dev/mcp` (MCP over HTTP, OAuth with PKCE, scopes `boards:read` and
//! `boards:write`, dynamic client registration, no device flow); tool names and argument names
//! used by `client.rs`; ticket keys are accepted wherever a card id is; descriptions and
//! comments are HTML; columns have `statusGroup` todo | in_progress | done; agent run status
//! values; plan approval needs the `version` (plan revision) the person reviewed; sign-off needs
//! `revision`; `update_card` moves with `columnId`; assignees are added by id, email or name.
//!
//! Assumed (could not be checked without calling the service, which Studio's tests never do):
//! the JSON shape of results (camelCase fields as in `model.rs`, wrapped under the keys
//! `client.rs` unwraps), how a card carries its branch and pull request (custom properties
//! named "Branch" and "Pull request"; without them Studio comments instead), how "no run yet"
//! is reported by `get_agent_run`, the timestamp format (milliseconds), and who "me" is (the
//! host supplies it: the MCP has no whoami).

pub mod api;
pub mod client;
pub mod fake;
pub mod model;
pub mod moves;
pub mod sync;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::assistant::actions::{ActionBus, ActionError, ActionHandler, ActionInfo, Actor, Ctx};
use crate::workspace::Manager;
use api::{BoardsApi, BoardsError};
use model::*;
use moves::{apply_plan, plan_move, undo_plan, MoveConfig, MoveContext, MovePlan, MoveRecord, Trigger};
use sync::BoardCache;

/// A project's board, as it is stored in `.pyro-studio/project.json` (shared through git) and
/// in Studio's own data.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectLink {
    pub id: String,
    pub key: String,
    pub title: String,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn read_json<T: for<'a> Deserialize<'a> + Default>(file: &Path) -> T {
    std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn write_json(file: &Path, v: &impl Serialize) {
    if let Some(d) = file.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(file, serde_json::to_string_pretty(v).unwrap_or_default() + "\n");
}

/// Everything Boards-related that is not a pure function: the API, the caches, the per-board
/// move settings, the move records.
pub struct BoardsHub {
    pub api: Arc<dyn BoardsApi>,
    pub manager: Arc<Manager>,
    dir: PathBuf,
    caches: Mutex<HashMap<String, Arc<BoardCache>>>,
    config: Mutex<BTreeMap<String, MoveConfig>>,
    records: Mutex<Vec<MoveRecord>>,
    pending: Mutex<Vec<MovePlan>>,
    next: AtomicU64,
}

impl BoardsHub {
    /// `dir` is Studio's data directory; Boards state lives in `<dir>/boards`.
    pub fn new(api: Arc<dyn BoardsApi>, manager: Arc<Manager>, dir: &Path) -> Arc<BoardsHub> {
        let dir = dir.join("boards");
        let config = read_json(&dir.join("moves.json"));
        Arc::new(BoardsHub { api, manager, dir, caches: Mutex::default(), config: Mutex::new(config), records: Mutex::default(), pending: Mutex::default(), next: AtomicU64::new(1) })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    // ───────── linking ─────────

    /// Links a project to one board (stored in the project's Studio metadata and shared in
    /// `.pyro-studio/project.json`).
    pub fn link_project(&self, project: &str, board: &Board) -> Result<ProjectLink, ActionError> {
        let p = self.manager.project(project.to_string())?;
        let link = ProjectLink { id: board.id.clone(), key: board.key.clone(), title: board.title.clone() };
        let mut links: BTreeMap<String, ProjectLink> = read_json(&self.dir.join("links.json"));
        links.insert(p.id.clone(), link.clone());
        write_json(&self.dir.join("links.json"), &links);
        let file = Path::new(&p.path).join(".pyro-studio").join("project.json");
        let mut meta: Value = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| json!({}));
        meta["boards"] = json!({"board": link.key, "id": link.id, "title": link.title});
        write_json(&file, &meta);
        Ok(link)
    }

    /// The project's board: the shared file first (a teammate's link works at once), then Studio's own.
    pub fn linked_board(&self, project: &str) -> Option<ProjectLink> {
        let p = self.manager.project(project.to_string()).ok()?;
        let file = Path::new(&p.path).join(".pyro-studio").join("project.json");
        if let Some(b) = std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|v| v.get("boards").cloned()) {
            let g = |k: &str| b.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
            if !g("board").is_empty() {
                return Some(ProjectLink { id: g("id"), key: g("board"), title: g("title") });
            }
        }
        let links: BTreeMap<String, ProjectLink> = read_json(&self.dir.join("links.json"));
        links.get(&p.id).cloned()
    }

    pub fn unlink_project(&self, project: &str) -> Result<(), ActionError> {
        let p = self.manager.project(project.to_string())?;
        let mut links: BTreeMap<String, ProjectLink> = read_json(&self.dir.join("links.json"));
        links.remove(&p.id);
        write_json(&self.dir.join("links.json"), &links);
        let file = Path::new(&p.path).join(".pyro-studio").join("project.json");
        if let Some(mut v) = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            if let Some(o) = v.as_object_mut() {
                o.remove("boards");
            }
            write_json(&file, &v);
        }
        Ok(())
    }

    pub fn cache(&self, board: &str) -> Arc<BoardCache> {
        let mut caches = self.caches.lock().unwrap_or_else(|e| e.into_inner());
        caches.entry(board.to_string()).or_insert_with(|| Arc::new(BoardCache::open(&self.dir.join("cache"), board, self.api.clone()))).clone()
    }

    // ───────── moves ─────────

    pub fn move_config(&self, board: &str) -> MoveConfig {
        self.config.lock().unwrap_or_else(|e| e.into_inner()).get(board).cloned().unwrap_or_default()
    }

    pub fn set_move_config(&self, board: &str, config: MoveConfig) {
        let mut all = self.config.lock().unwrap_or_else(|e| e.into_inner());
        all.insert(board.to_string(), config);
        write_json(&self.dir.join("moves.json"), &*all);
    }

    pub fn move_records(&self) -> Vec<MoveRecord> {
        self.records.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn pending_moves(&self) -> Vec<MovePlan> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Sends the moves that were queued while Boards was unreachable.
    pub fn flush_pending(&self) -> usize {
        let queued = std::mem::take(&mut *self.pending.lock().unwrap_or_else(|e| e.into_inner()));
        let mut done = 0;
        for plan in queued {
            match apply_plan(self.api.as_ref(), &plan) {
                Ok(()) => {
                    self.record(plan);
                    done += 1;
                }
                Err(e) if e.is_offline() => self.pending.lock().unwrap_or_else(|e| e.into_inner()).push(plan),
                Err(_) => {}
            }
        }
        done
    }

    fn record(&self, plan: MovePlan) -> MoveRecord {
        let rec = MoveRecord { id: self.next.fetch_add(1, Ordering::SeqCst), plan, at_ms: now_ms(), undone: false, not_undoable: vec![] };
        self.records.lock().unwrap_or_else(|e| e.into_inner()).push(rec.clone());
        rec
    }

    /// The plan for a workspace's card on `trigger`: what a dry run returns.
    pub fn plan_for_workspace(&self, project: &str, workspace: &str, trigger: Trigger, card: Option<String>) -> Result<Option<(ProjectLink, MovePlan)>, ActionError> {
        let ws = self.manager.workspace(project.to_string(), workspace.to_string())?;
        let Some(key) = card.or(ws.ticket.clone()) else { return Ok(None) };
        let link = self.linked_board(project).ok_or_else(|| ActionError::Failed { code: "NoBoard".into(), message: "This project is not linked to a Boards board yet.".into() })?;
        let overview = self.api.board_overview(&link.key).map_err(boards_err)?;
        let card = overview.card(&key).ok_or_else(|| ActionError::Failed { code: "NotFound".into(), message: format!("{key} is not on the board {}.", link.title) })?.clone();
        let me = self.api.current_user().unwrap_or_default();
        let ctx = MoveContext { me, branch: Some(ws.branch.clone()).filter(|_| ws.published || ws.ahead > 0 || trigger == Trigger::StartWork), pr_url: ws.pull_request.as_ref().map(|p| p.url.clone()) };
        let plan = plan_move(&self.move_config(&link.key), &overview, &card, trigger, &ctx);
        Ok(Some((link, plan)))
    }

    /// The hook the buttons call (through the bus as `boards.move_card`).
    pub fn move_for_workspace(&self, project: &str, workspace: &str, trigger: Trigger, card: Option<String>, dry_run: bool, user_confirmed: bool) -> Result<Value, ActionError> {
        let Some((link, plan)) = self.plan_for_workspace(project, workspace, trigger, card)? else {
            return Ok(json!({"skipped": true, "reason": "This workspace has no card."}));
        };
        let mut config = self.move_config(&link.key);
        let described = plan.describe();
        if !config.enabled {
            return Ok(json!({"skipped": true, "reason": format!("Card moves are off for {}.", link.title), "would": described}));
        }
        if dry_run {
            return Ok(json!({"dry_run": true, "plan": plan, "would": described}));
        }
        if !config.consent {
            if !user_confirmed {
                return Err(ActionError::Failed { code: "ConsentNeeded".into(), message: format!("Studio will move cards on {} when you use these buttons.", link.title) });
            }
            config.consent = true;
            self.set_move_config(&link.key, config);
        }
        if plan.is_empty() {
            return Ok(json!({"moved": false, "reason": "The card is already where it should be.", "would": described}));
        }
        match apply_plan(self.api.as_ref(), &plan) {
            Ok(()) => {
                let rec = self.record(plan.clone());
                let _ = self.cache(&link.key).refresh_card(&plan.card);
                Ok(json!({"moved": true, "record": rec.id, "changes": described, "plan": plan}))
            }
            Err(e) if e.is_offline() => {
                self.pending.lock().unwrap_or_else(|e| e.into_inner()).push(plan.clone());
                Ok(json!({"moved": false, "queued": true, "reason": "Boards cannot be reached; the move is queued.", "changes": described}))
            }
            Err(e) => Err(boards_err(e)),
        }
    }

    pub fn undo_move(&self, record: u64) -> Result<Value, ActionError> {
        let rec = self.move_records().into_iter().find(|r| r.id == record).ok_or_else(|| ActionError::Unknown { message: format!("There is no move {record}.") })?;
        if rec.undone {
            return Err(ActionError::Invalid { message: "That move was undone already.".into() });
        }
        let left = undo_plan(self.api.as_ref(), &rec.plan).map_err(boards_err)?;
        for r in self.records.lock().unwrap_or_else(|e| e.into_inner()).iter_mut().filter(|r| r.id == record) {
            r.undone = true;
            r.not_undoable = left.clone();
        }
        Ok(json!({"undone": true, "left": left}))
    }

    // ───────── the bus ─────────

    /// Registers `boards.*` on the assistant's action bus.
    pub fn register_actions(self: &Arc<Self>, bus: &ActionBus) {
        let handler: Arc<dyn ActionHandler> = Arc::new(HubActions { hub: self.clone() });
        let s = |props: &[(&str, &str)], required: &[&str]| {
            let p: serde_json::Map<String, Value> = props.iter().map(|(k, d)| (k.to_string(), json!({"type": if *k == "dry_run" || *k == "confirm" || *k == "allow" || *k == "enabled" { "boolean" } else { "string" }, "description": d}))).collect();
            json!({"type": "object", "properties": p, "required": required})
        };
        let declare = |name: &str, description: &str, schema: Value, confirm: bool, read_only: bool| {
            bus.register(ActionInfo { name: name.into(), description: description.into(), params_schema_json: schema.to_string(), destructive: false, needs_confirmation: confirm, read_only, host: false }, schema, handler.clone());
        };
        declare(
            "boards.move_card",
            "Moves the workspace's Boards card the way the button does (start_work, share, sign_off, park, resume, discard). The first time on a board the person must allow it.",
            s(&[("project", "Project id"), ("workspace", "Workspace id"), ("trigger", "start_work | share | sign_off | park | resume | discard"), ("card", "Card key; defaults to the workspace's ticket"), ("dry_run", "Only say what would change"), ("confirm", "The person confirmed the first-time question")], &["trigger"]),
            true,
            false,
        );
        declare("boards.allow_moves", "Allows or forbids Studio to move cards on a board.", s(&[("board", "Board key"), ("allow", "true to allow")], &["board", "allow"]), false, false);
        declare("boards.set_moves_enabled", "The off switch for card moves on a board.", s(&[("board", "Board key"), ("enabled", "false turns moves off")], &["board", "enabled"]), false, false);
        declare("boards.undo_move", "Takes back a card move (column and links; assignment stays).", s(&[("record", "The record id `boards.move_card` returned")], &["record"]), false, false);
        declare("boards.comment", "Comments on a card (HTML or plain text).", s(&[("card", "Card key"), ("text", "The comment")], &["card", "text"]), true, false);
        declare(
            "boards.agent",
            "Drives the Robodev agent on a card: start, approve_plan, request_changes, answer, cancel, sign_off, send_back.",
            s(&[("card", "Card key"), ("op", "start | approve_plan | request_changes | answer | cancel | sign_off | send_back"), ("text", "Feedback or answer")], &["card", "op"]),
            true,
            false,
        );
    }

    /// Robodev operations on a card by name; `text` is feedback or an answer.
    pub fn agent_op(&self, card: &str, op: &str, text: Option<&str>) -> Result<Value, ActionError> {
        let key = card.to_string();
        if op == "start" {
            let r = self.api.start_agent_run(&key).map_err(boards_err)?;
            return Ok(json!({"run": r.id, "status": r.status_text}));
        }
        let run = self.api.agent_run(&key).map_err(boards_err)?.ok_or_else(|| ActionError::Failed { code: "NoRun".into(), message: format!("Robodev has not run on {key}.") })?;
        let need = || text.filter(|t| !t.trim().is_empty()).ok_or_else(|| ActionError::Invalid { message: "This needs some text.".into() });
        match op {
            "approve_plan" => self.api.approve_plan(&run.id, run.plan_revision),
            "request_changes" => self.api.request_plan_changes(&run.id, need()?),
            "answer" => self.api.answer_agent_question(&run.id, need()?),
            "cancel" => self.api.cancel_agent_run(&run.id),
            "sign_off" => match &run.wait {
                Some(AgentWait::SignOff { revision, .. }) => self.api.sign_off(&run.id, revision),
                _ => return Err(ActionError::Failed { code: "NotWaiting".into(), message: "Robodev is not waiting for a sign-off.".into() }),
            },
            "send_back" => self.api.send_back(&run.id, need()?),
            other => return Err(ActionError::Invalid { message: format!("\"{other}\" is not an agent operation.") }),
        }
        .map_err(boards_err)?;
        let key = run.card_key.clone();
        for link in self.caches.lock().unwrap_or_else(|e| e.into_inner()).values() {
            let _ = link.refresh_card(&key);
        }
        Ok(json!({"ok": true}))
    }
}

pub fn boards_err(e: BoardsError) -> ActionError {
    let code = match &e {
        BoardsError::Offline { .. } => "Offline",
        BoardsError::Unauthorized { .. } => "Unauthorized",
        BoardsError::RateLimited { .. } => "RateLimited",
        BoardsError::NotFound { .. } => "NotFound",
        BoardsError::Forbidden { .. } => "Forbidden",
        BoardsError::Invalid { .. } => "Invalid",
        BoardsError::Server { .. } => "Server",
        BoardsError::Protocol { .. } => "Protocol",
    };
    ActionError::Failed { code: code.into(), message: e.message() }
}

struct HubActions {
    hub: Arc<BoardsHub>,
}

impl ActionHandler for HubActions {
    fn perform(&self, name: &str, p: &Value, ctx: &Ctx) -> Result<Value, ActionError> {
        let opt = |k: &str| p.get(k).and_then(|v| v.as_str()).map(String::from).filter(|s| !s.is_empty());
        let req = |k: &str| opt(k).ok_or_else(|| ActionError::Invalid { message: format!("Missing \"{k}\".") });
        let flag = |k: &str| p.get(k).and_then(|v| v.as_bool());
        match name {
            "boards.move_card" => {
                let project = opt("project").or_else(|| ctx.defaults.as_ref().map(|d| d.0.clone())).ok_or_else(|| ActionError::Invalid { message: "Missing \"project\".".into() })?;
                let ws = opt("workspace").or_else(|| ctx.defaults.as_ref().map(|d| d.1.clone())).ok_or_else(|| ActionError::Invalid { message: "Missing \"workspace\".".into() })?;
                let trig = req("trigger")?;
                let trigger = Trigger::parse(&trig).ok_or_else(|| ActionError::Invalid { message: format!("\"{trig}\" is not a trigger.") })?;
                // Only a person's own `confirm` answers the first-time question; an approved agent call does not.
                let confirmed = flag("confirm").unwrap_or(false) && ctx.actor == Actor::User;
                self.hub.move_for_workspace(&project, &ws, trigger, opt("card"), flag("dry_run").unwrap_or(false), confirmed)
            }
            "boards.allow_moves" => {
                if ctx.actor != Actor::User {
                    return Err(ActionError::Denied { message: "Only the person can allow card moves.".into() });
                }
                let board = req("board")?;
                let mut c = self.hub.move_config(&board);
                c.consent = flag("allow").unwrap_or(false);
                self.hub.set_move_config(&board, c.clone());
                Ok(json!({"board": board, "consent": c.consent}))
            }
            "boards.set_moves_enabled" => {
                let board = req("board")?;
                let mut c = self.hub.move_config(&board);
                c.enabled = flag("enabled").unwrap_or(true);
                self.hub.set_move_config(&board, c.clone());
                Ok(json!({"board": board, "enabled": c.enabled}))
            }
            "boards.undo_move" => self.hub.undo_move(req("record")?.parse().map_err(|_| ActionError::Invalid { message: "\"record\" is a number.".into() })?),
            "boards.comment" => {
                let text = req("text")?;
                let html = if text.trim_start().starts_with('<') { text } else { format!("<p>{}</p>", text.replace('&', "&amp;").replace('<', "&lt;")) };
                let c = self.hub.api.create_comment(&req("card")?, &html, None).map_err(boards_err)?;
                Ok(json!({"comment": c.id}))
            }
            "boards.agent" => self.hub.agent_op(&req("card")?, &req("op")?, opt("text").as_deref()),
            other => Err(ActionError::Unknown { message: format!("There is no action \"{other}\".") }),
        }
    }
}
