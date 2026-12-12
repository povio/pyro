//! The action bus: every user action is a named, typed command, and the agents get the same
//! commands as tools. The UI calls `perform` as `Actor::User`; the MCP server calls it as
//! `Actor::Agent { thread }`. Every call is logged with its actor, so the UI can show what an
//! agent did and when.
//!
//! Two kinds of action:
//! - **core** actions, served by the core itself: every `Workspaces` button;
//! - **host** actions, declared here (name, description, JSON schema) and performed by the
//!   app through the `ActionHost` callback: select an element, apply edit intents, undo, ...
//!
//! An action flagged `needs_confirmation` is parked when an agent calls it: the call blocks
//! until the UI answers `approve(id)` or `deny(id)`. A user call is never parked (the UI asks
//! the person itself before calling).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::workspace::{
    Conflict, DevServer, Manager, PullRequest, Resolution, SaveResult, StartWork, UnsavedChoice, UpdateResult, Workspace, WorkspaceError,
};

// ───────────────────────────── records ─────────────────────────────

/// Who performs an action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum Actor {
    User,
    /// An agent working in this thread.
    Agent { thread: String },
}

impl Actor {
    pub fn label(&self) -> String {
        match self {
            Actor::User => "user".into(),
            Actor::Agent { thread } => format!("agent:{thread}"),
        }
    }
}

/// One action the bus knows.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct ActionInfo {
    /// `snake_case`; the MCP tool name too.
    pub name: String,
    pub description: String,
    /// JSON schema (an object schema) of the parameters, as JSON text.
    pub params_schema_json: String,
    /// Loses work or cannot be undone.
    pub destructive: bool,
    /// An agent's call waits for `approve`/`deny`.
    pub needs_confirmation: bool,
    /// Changes nothing.
    pub read_only: bool,
    /// Performed by the app (`ActionHost`), not by the core.
    pub host: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum ActionStatus {
    Done,
    Failed,
    /// An agent asked; the UI has not answered.
    WaitingForApproval,
    Denied,
}

/// One line of the action log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct ActionLogEntry {
    pub id: u64,
    pub at_ms: u64,
    pub actor: Actor,
    pub action: String,
    pub params_json: String,
    pub status: ActionStatus,
    pub result_json: Option<String>,
    pub error: Option<String>,
}

/// An agent's call that waits for the person.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct Approval {
    pub id: String,
    pub thread: String,
    pub action: String,
    pub description: String,
    pub params_json: String,
    pub destructive: bool,
}

/// Why an action did not happen. `message` is always a sentence to show; `code` (on `Failed`)
/// is the name of the `WorkspaceError` variant when there was one (`ConfirmationNeeded`,
/// `Conflicts`, ...).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Error))]
pub enum ActionError {
    Unknown { message: String },
    Invalid { message: String },
    Failed { code: String, message: String },
    /// The person said no (or did not answer in time).
    Denied { message: String },
    /// A host action with no host connected.
    HostUnavailable { message: String },
}

impl ActionError {
    pub fn message(&self) -> &str {
        match self {
            ActionError::Unknown { message }
            | ActionError::Invalid { message }
            | ActionError::Failed { message, .. }
            | ActionError::Denied { message }
            | ActionError::HostUnavailable { message } => message,
        }
    }
}

impl std::fmt::Display for ActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for ActionError {}

#[cfg(target_os = "macos")]
impl From<uniffi::UnexpectedUniFFICallbackError> for ActionError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        ActionError::HostUnavailable { message: format!("The app did not answer: {}", e.reason) }
    }
}

impl From<WorkspaceError> for ActionError {
    fn from(e: WorkspaceError) -> Self {
        let code = match &e {
            WorkspaceError::NotFound { .. } => "NotFound",
            WorkspaceError::NotARepository { .. } => "NotARepository",
            WorkspaceError::AlreadyExists { .. } => "AlreadyExists",
            WorkspaceError::BaseIsReadOnly { .. } => "BaseIsReadOnly",
            WorkspaceError::Parked { .. } => "Parked",
            WorkspaceError::UnsavedChanges { .. } => "UnsavedChanges",
            WorkspaceError::ConfirmationNeeded { .. } => "ConfirmationNeeded",
            WorkspaceError::Conflicts { .. } => "Conflicts",
            WorkspaceError::PullFirst { .. } => "PullFirst",
            WorkspaceError::NoRemote { .. } => "NoRemote",
            WorkspaceError::NoPullRequest { .. } => "NoPullRequest",
            WorkspaceError::GitHubUnavailable { .. } => "GitHubUnavailable",
            WorkspaceError::GitHub { .. } => "GitHub",
            WorkspaceError::Git { .. } => "Git",
            WorkspaceError::DevServer { .. } => "DevServer",
            WorkspaceError::Storage { .. } => "Storage",
            WorkspaceError::Invalid { .. } => "Invalid",
        };
        ActionError::Failed { code: code.into(), message: e.message().to_string() }
    }
}

/// The app's side of the UI-bound actions. Called on a background thread, and an agent may
/// call several at once: answer from whatever thread you like, but expect concurrency. The
/// parameters and the answer are JSON text.
#[cfg_attr(target_os = "macos", uniffi::export(with_foreign))]
pub trait ActionHost: Send + Sync {
    fn perform(&self, name: String, params_json: String, actor: Actor) -> Result<String, ActionError>;
}

// ───────────────────────────── the bus ─────────────────────────────

/// What a handler is given besides the parameters.
#[derive(Clone, Debug)]
pub struct Ctx {
    pub actor: Actor,
    /// The thread's project and workspace: what `project` and `workspace` default to when an
    /// agent leaves them out.
    pub defaults: Option<(String, String)>,
    /// A person approved this call: `confirm` parameters are taken as true.
    pub approved: bool,
}

/// Performs actions by name.
pub trait ActionHandler: Send + Sync {
    fn perform(&self, name: &str, params: &Value, ctx: &Ctx) -> Result<Value, ActionError>;
}

/// What the bus tells whoever listens (the assistant forwards it to the app's listener).
#[derive(Clone, Debug)]
pub enum BusEvent {
    Logged(ActionLogEntry),
    ApprovalNeeded(Approval),
    ApprovalResolved { id: String, approved: bool },
}

#[derive(Clone)]
struct Entry {
    info: ActionInfo,
    schema: Value,
    handler: Arc<dyn ActionHandler>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Decision {
    Waiting,
    Approved,
    Denied,
}

struct Pending {
    approval: Approval,
    decision: Decision,
}

type Sink = Arc<dyn Fn(BusEvent) + Send + Sync>;
type Defaults = Arc<dyn Fn(&str) -> Option<(String, String)> + Send + Sync>;

const LOG_CAP: usize = 1000;

/// The registry, the log and the approvals. One per app.
pub struct ActionBus {
    entries: RwLock<Vec<Entry>>,
    log: Mutex<VecDeque<ActionLogEntry>>,
    next: AtomicU64,
    approvals: Mutex<HashMap<String, Pending>>,
    answered: Condvar,
    sink: RwLock<Option<Sink>>,
    defaults: RwLock<Option<Defaults>>,
    approval_timeout: Mutex<Duration>,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

impl Default for ActionBus {
    fn default() -> Self {
        Self::new()
    }
}

impl ActionBus {
    pub fn new() -> ActionBus {
        ActionBus {
            entries: RwLock::new(Vec::new()),
            log: Mutex::new(VecDeque::new()),
            next: AtomicU64::new(1),
            approvals: Mutex::new(HashMap::new()),
            answered: Condvar::new(),
            sink: RwLock::new(None),
            defaults: RwLock::new(None),
            approval_timeout: Mutex::new(Duration::from_secs(15 * 60)),
        }
    }

    /// A bus with the core's actions registered; `host` serves the UI-bound ones.
    pub fn with_workspaces(manager: Arc<Manager>, host: Option<Arc<dyn ActionHost>>) -> ActionBus {
        let bus = ActionBus::new();
        register_workspace_actions(&bus, manager);
        register_host_actions(&bus, host);
        bus
    }

    pub fn set_sink(&self, sink: Option<Sink>) {
        *self.sink.write().unwrap_or_else(|e| e.into_inner()) = sink;
    }

    /// Adds a second source of defaults: asked when the one already set knows nothing about the
    /// thread (the threads of `crate::threads` are not in the assistant's own store).
    pub fn chain_defaults(&self, extra: Defaults) {
        let mut slot = self.defaults.write().unwrap_or_else(|e| e.into_inner());
        let first = slot.take();
        *slot = Some(Arc::new(move |thread| first.as_ref().and_then(|f| f(thread)).or_else(|| extra(thread))));
    }

    /// Where an agent's `project` and `workspace` default to, by thread id.
    pub fn set_defaults(&self, defaults: Option<Defaults>) {
        *self.defaults.write().unwrap_or_else(|e| e.into_inner()) = defaults;
    }

    pub fn set_approval_timeout(&self, timeout: Duration) {
        *self.approval_timeout.lock().unwrap_or_else(|e| e.into_inner()) = timeout;
    }

    fn emit(&self, event: BusEvent) {
        let sink = self.sink.read().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(sink) = sink {
            sink(event);
        }
    }

    /// Adds (or replaces, by name) an action.
    pub fn register(&self, info: ActionInfo, schema: Value, handler: Arc<dyn ActionHandler>) {
        let mut entries = self.entries.write().unwrap_or_else(|e| e.into_inner());
        entries.retain(|e| e.info.name != info.name);
        entries.push(Entry { info, schema, handler });
    }

    /// Every action, in registration order.
    pub fn list(&self) -> Vec<ActionInfo> {
        self.entries.read().unwrap_or_else(|e| e.into_inner()).iter().map(|e| e.info.clone()).collect()
    }

    pub fn info(&self, name: &str) -> Option<ActionInfo> {
        self.entries.read().unwrap_or_else(|e| e.into_inner()).iter().find(|e| e.info.name == name).map(|e| e.info.clone())
    }

    /// The newest `limit` log entries, oldest first.
    pub fn log(&self, limit: usize) -> Vec<ActionLogEntry> {
        let log = self.log.lock().unwrap_or_else(|e| e.into_inner());
        let skip = log.len().saturating_sub(limit);
        log.iter().skip(skip).cloned().collect()
    }

    fn log_new(&self, actor: &Actor, name: &str, params: &Value, status: ActionStatus) -> u64 {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let entry = ActionLogEntry { id, at_ms: now_ms(), actor: actor.clone(), action: name.into(), params_json: params.to_string(), status, result_json: None, error: None };
        {
            let mut log = self.log.lock().unwrap_or_else(|e| e.into_inner());
            log.push_back(entry.clone());
            while log.len() > LOG_CAP {
                log.pop_front();
            }
        }
        self.emit(BusEvent::Logged(entry));
        id
    }

    fn log_update(&self, id: u64, status: ActionStatus, result: Option<&Value>, error: Option<&ActionError>) {
        let updated = {
            let mut log = self.log.lock().unwrap_or_else(|e| e.into_inner());
            log.iter_mut().find(|e| e.id == id).map(|e| {
                e.status = status;
                e.result_json = result.map(|r| r.to_string());
                e.error = error.map(|er| er.message().to_string());
                e.clone()
            })
        };
        if let Some(entry) = updated {
            self.emit(BusEvent::Logged(entry));
        }
    }

    /// Performs an action as `actor`. Blocks until it is done; an agent's call to an action
    /// that needs confirmation blocks until the UI answers. Params and result are JSON text.
    pub fn perform(&self, name: &str, params_json: &str, actor: Actor) -> Result<String, ActionError> {
        let params: Value = if params_json.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(params_json).map_err(|e| ActionError::Invalid { message: format!("The parameters are not JSON: {e}") })?
        };
        self.perform_value(name, params, actor).map(|v| v.to_string())
    }

    pub fn perform_value(&self, name: &str, params: Value, actor: Actor) -> Result<Value, ActionError> {
        let entry = self
            .entries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|e| e.info.name == name)
            .cloned()
            .ok_or_else(|| ActionError::Unknown { message: format!("There is no action \"{name}\".") })?;
        let params = if params.is_null() { json!({}) } else { params };
        if !params.is_object() {
            return Err(ActionError::Invalid { message: "The parameters must be a JSON object.".into() });
        }
        let required_missing: Vec<String> = entry
            .schema
            .get("required")
            .and_then(|r| r.as_array())
            .into_iter()
            .flatten()
            .filter_map(|k| k.as_str())
            .filter(|k| params.get(*k).is_none_or(|v| v.is_null()))
            .map(str::to_string)
            .collect();
        if !required_missing.is_empty() {
            let err = ActionError::Invalid { message: format!("{name} needs {}.", required_missing.iter().map(|k| format!("\"{k}\"")).collect::<Vec<_>>().join(", ")) };
            let id = self.log_new(&actor, name, &params, ActionStatus::Failed);
            self.log_update(id, ActionStatus::Failed, None, Some(&err));
            return Err(err);
        }
        let defaults = match &actor {
            Actor::Agent { thread } => self.defaults.read().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|d| d(thread)),
            Actor::User => None,
        };
        let mut ctx = Ctx { actor: actor.clone(), defaults, approved: false };
        let log_id = self.log_new(&actor, name, &params, if entry.info.needs_confirmation && matches!(actor, Actor::Agent { .. }) { ActionStatus::WaitingForApproval } else { ActionStatus::Done });
        if let (true, Actor::Agent { thread }) = (entry.info.needs_confirmation, &actor) {
            if !self.wait_for_approval(thread, &entry.info, &params) {
                let err = ActionError::Denied { message: format!("The person did not allow \"{name}\".") };
                self.log_update(log_id, ActionStatus::Denied, None, Some(&err));
                return Err(err);
            }
            ctx.approved = true;
        }
        match entry.handler.perform(name, &params, &ctx) {
            Ok(v) => {
                self.log_update(log_id, ActionStatus::Done, Some(&v), None);
                Ok(v)
            }
            Err(e) => {
                self.log_update(log_id, ActionStatus::Failed, None, Some(&e));
                Err(e)
            }
        }
    }

    fn wait_for_approval(&self, thread: &str, info: &ActionInfo, params: &Value) -> bool {
        let id = format!("ap-{}", self.next.fetch_add(1, Ordering::SeqCst));
        let approval = Approval { id: id.clone(), thread: thread.into(), action: info.name.clone(), description: info.description.clone(), params_json: params.to_string(), destructive: info.destructive };
        self.approvals.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), Pending { approval: approval.clone(), decision: Decision::Waiting });
        self.emit(BusEvent::ApprovalNeeded(approval));
        let timeout = *self.approval_timeout.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = std::time::Instant::now() + timeout;
        let mut guard = self.approvals.lock().unwrap_or_else(|e| e.into_inner());
        let approved = loop {
            match guard.get(&id).map(|p| p.decision) {
                Some(Decision::Approved) => break true,
                Some(Decision::Denied) | None => break false,
                Some(Decision::Waiting) => {}
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break false;
            }
            guard = self.answered.wait_timeout(guard, left).unwrap_or_else(|e| e.into_inner()).0;
        };
        guard.remove(&id);
        drop(guard);
        self.emit(BusEvent::ApprovalResolved { id, approved });
        approved
    }

    /// Calls waiting for the person.
    pub fn pending_approvals(&self) -> Vec<Approval> {
        let mut v: Vec<Approval> = self.approvals.lock().unwrap_or_else(|e| e.into_inner()).values().filter(|p| p.decision == Decision::Waiting).map(|p| p.approval.clone()).collect();
        v.sort_by(|a, b| a.id.len().cmp(&b.id.len()).then(a.id.cmp(&b.id)));
        v
    }

    fn answer(&self, id: &str, decision: Decision) -> Result<(), ActionError> {
        let mut guard = self.approvals.lock().unwrap_or_else(|e| e.into_inner());
        match guard.get_mut(id) {
            Some(p) if p.decision == Decision::Waiting => {
                p.decision = decision;
                drop(guard);
                self.answered.notify_all();
                Ok(())
            }
            _ => Err(ActionError::Unknown { message: format!("There is no approval \"{id}\" waiting.") }),
        }
    }

    pub fn approve(&self, id: &str) -> Result<(), ActionError> {
        self.answer(id, Decision::Approved)
    }

    pub fn deny(&self, id: &str) -> Result<(), ActionError> {
        self.answer(id, Decision::Denied)
    }

    /// Denies every call a thread is waiting on (when it is stopped or deleted).
    pub fn deny_thread(&self, thread: &str) {
        let ids: Vec<String> = self.approvals.lock().unwrap_or_else(|e| e.into_inner()).values().filter(|p| p.approval.thread == thread && p.decision == Decision::Waiting).map(|p| p.approval.id.clone()).collect();
        for id in ids {
            let _ = self.deny(&id);
        }
    }

    /// The MCP view: name, description, input schema and hints, per action.
    pub fn tools_json(&self) -> Vec<Value> {
        self.entries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|e| {
                json!({
                    "name": e.info.name,
                    "description": e.info.description,
                    "inputSchema": e.schema,
                    "annotations": { "readOnlyHint": e.info.read_only, "destructiveHint": e.info.destructive },
                })
            })
            .collect()
    }
}

// ───────────────────────────── declaring actions ─────────────────────────────

struct Flags {
    destructive: bool,
    confirm: bool,
    read_only: bool,
}

const READ: Flags = Flags { destructive: false, confirm: false, read_only: true };
const WRITE: Flags = Flags { destructive: false, confirm: false, read_only: false };
const ASK: Flags = Flags { destructive: false, confirm: true, read_only: false };
const LOSES: Flags = Flags { destructive: true, confirm: true, read_only: false };

/// An object schema. `props` is `(name, type, description)`; `required` names are listed in
/// the schema.
fn schema(props: &[(&str, &str, &str)], required: &[&str]) -> Value {
    let mut p = serde_json::Map::new();
    for (name, ty, desc) in props {
        let mut prop = serde_json::Map::new();
        match *ty {
            "strings" => {
                prop.insert("type".into(), json!("array"));
                prop.insert("items".into(), json!({"type": "string"}));
            }
            "json" => {}
            other => {
                prop.insert("type".into(), json!(other));
            }
        }
        prop.insert("description".into(), json!(desc));
        p.insert((*name).into(), Value::Object(prop));
    }
    json!({ "type": "object", "properties": p, "required": required })
}

const PW: (&str, &str, &str) = ("project", "string", "The project id. Defaults to this thread's project.");
const WS: (&str, &str, &str) = ("workspace", "string", "The workspace id. Defaults to this thread's workspace.");

fn declare(bus: &ActionBus, name: &str, description: &str, params: Value, flags: Flags, host: bool, handler: Arc<dyn ActionHandler>) {
    bus.register(
        ActionInfo {
            name: name.into(),
            description: description.into(),
            params_schema_json: params.to_string(),
            destructive: flags.destructive,
            needs_confirmation: flags.confirm,
            read_only: flags.read_only,
            host,
        },
        params,
        handler,
    );
}

// ───────────────────────────── the core's actions ─────────────────────────────

struct WorkspaceActions {
    manager: Arc<Manager>,
}

struct Args<'a> {
    v: &'a Value,
    ctx: &'a Ctx,
}

impl Args<'_> {
    fn opt(&self, key: &str) -> Option<String> {
        self.v.get(key).and_then(|x| x.as_str()).map(str::to_string).filter(|s| !s.is_empty())
    }

    fn str(&self, key: &str) -> Result<String, ActionError> {
        self.opt(key).ok_or_else(|| ActionError::Invalid { message: format!("Missing \"{key}\".") })
    }

    fn flag(&self, key: &str) -> bool {
        self.v.get(key).and_then(|x| x.as_bool()).unwrap_or(false)
    }

    /// `confirm`, or an approved call.
    fn confirm(&self) -> bool {
        self.flag("confirm") || self.ctx.approved
    }

    fn project(&self) -> Result<String, ActionError> {
        self.opt("project").or_else(|| self.ctx.defaults.as_ref().map(|d| d.0.clone())).ok_or_else(|| ActionError::Invalid { message: "Missing \"project\".".into() })
    }

    fn workspace(&self) -> Result<String, ActionError> {
        self.opt("workspace").or_else(|| self.ctx.defaults.as_ref().map(|d| d.1.clone())).ok_or_else(|| ActionError::Invalid { message: "Missing \"workspace\".".into() })
    }
}

pub(crate) fn ws_json(w: &Workspace) -> Value {
    json!({
        "id": w.id, "project": w.project, "kind": format!("{:?}", w.kind), "title": w.title, "ticket": w.ticket, "parent": w.parent,
        "branch": w.branch, "base": w.base, "status": format!("{:?}", w.status), "path": w.path, "head": w.head,
        "ahead": w.ahead, "behind": w.behind, "published": w.published, "unpushed": w.unpushed, "incoming": w.incoming,
        "changed_files": w.changed_files.iter().map(|f| json!({"path": f.path, "status": format!("{:?}", f.status)})).collect::<Vec<_>>(),
        "update_in_progress": w.update_in_progress,
        "conflicts": w.conflicts.iter().map(conflict_json).collect::<Vec<_>>(),
        "pull_request": w.pull_request.as_ref().map(pr_json),
        "dev_server": dev_json(&w.dev_server),
        "current": w.current,
    })
}

fn conflict_json(c: &Conflict) -> Value {
    json!({"path": c.path, "kind": format!("{:?}", c.kind), "description": c.description, "places": c.places})
}

fn pr_json(p: &PullRequest) -> Value {
    json!({"number": p.number, "url": p.url, "title": p.title, "state": format!("{:?}", p.state), "draft": p.draft, "checks": format!("{:?}", p.checks), "review": format!("{:?}", p.review)})
}

fn dev_json(d: &DevServer) -> Value {
    json!({"status": format!("{:?}", d.status), "port": d.port, "url": d.url, "message": d.message, "command": d.command})
}

pub(crate) fn update_json(u: &UpdateResult) -> Value {
    json!({"outcome": format!("{:?}", u.outcome), "commits": u.commits, "conflicts": u.conflicts.iter().map(conflict_json).collect::<Vec<_>>(), "pushed": u.pushed})
}

fn save_json(s: &SaveResult) -> Value {
    json!({"commit": s.commit, "message": s.message, "files": s.files, "push": format!("{:?}", s.push), "push_message": s.push_message})
}

impl ActionHandler for WorkspaceActions {
    fn perform(&self, name: &str, params: &Value, ctx: &Ctx) -> Result<Value, ActionError> {
        let a = Args { v: params, ctx };
        let m = &self.manager;
        let ok = |v: Value| -> Result<Value, ActionError> { Ok(v) };
        match name {
            "list_projects" => ok(json!(m.list_projects().iter().map(project_json).collect::<Vec<_>>())),
            "open_project" => ok(project_json(&m.open_project(a.str("folder")?)?)),
            "clone_project" => ok(project_json(&m.clone_project(a.str("repo")?, a.opt("into"))?)),
            "remove_project" => {
                m.remove_project(a.project()?)?;
                ok(json!({"removed": true}))
            }
            "set_dev_command" => ok(project_json(&m.set_dev_command(a.project()?, a.opt("command"))?)),
            "list_workspaces" => ok(json!(m.list_workspaces(a.project()?)?.iter().map(ws_json).collect::<Vec<_>>())),
            "get_workspace" => ok(ws_json(&m.workspace(a.project()?, a.workspace()?)?)),
            "select_workspace" => ok(ws_json(&m.select_workspace(a.project()?, a.workspace()?)?)),
            "refresh_project" => {
                let r = m.refresh(a.project()?)?;
                ok(json!({"workspaces": r.workspaces.iter().map(ws_json).collect::<Vec<_>>(), "problems": r.problems}))
            }
            "remote_branches" => ok(json!(m.remote_branches(a.project()?)?)),
            "start_work" => {
                let input = StartWork {
                    title: a.str("title")?,
                    ticket: a.opt("ticket"),
                    parent: a.opt("parent"),
                    carry_base_edits: a.flag("carry_base_edits"),
                    start_dev_server: a.flag("start_dev_server"),
                };
                ok(ws_json(&m.start_work(a.project()?, input)?))
            }
            "save" => ok(save_json(&m.save(a.project()?, a.workspace()?, a.opt("message"))?)),
            "share" => ok(pr_json(&m.share(a.project()?, a.workspace()?, a.opt("title"), a.opt("body"), a.flag("draft"))?)),
            "sign_off" => ok(pr_json(&m.sign_off(a.project()?, a.workspace()?, a.confirm())?)),
            "update_from_base" => ok(update_json(&m.update_from_base(a.project()?, a.workspace()?)?)),
            "pull" => ok(update_json(&m.pull(a.project()?, a.workspace()?)?)),
            "resolve_conflict" => {
                let resolution = match a.str("resolution")?.as_str() {
                    "keep_mine" => Resolution::KeepMine,
                    "take_theirs" => Resolution::TakeTheirs,
                    "as_edited" => Resolution::AsEdited,
                    other => return Err(ActionError::Invalid { message: format!("\"{other}\" is not a resolution: use keep_mine, take_theirs or as_edited.") }),
                };
                let left = m.resolve_conflict(a.project()?, a.workspace()?, a.str("path")?, resolution)?;
                ok(json!(left.iter().map(conflict_json).collect::<Vec<_>>()))
            }
            "continue_update" => ok(update_json(&m.continue_update(a.project()?, a.workspace()?)?)),
            "abort_update" => ok(ws_json(&m.abort_update(a.project()?, a.workspace()?)?)),
            "keep_variant" => ok(update_json(&m.keep_variant(a.project()?, a.str("variant")?)?)),
            "park" => {
                let unsaved = match a.opt("unsaved").as_deref() {
                    None | Some("ask") => UnsavedChoice::Ask,
                    Some("save") => UnsavedChoice::Save,
                    Some("discard") => UnsavedChoice::Discard,
                    Some(other) => return Err(ActionError::Invalid { message: format!("\"{other}\" is not a choice: use ask, save or discard.") }),
                };
                ok(ws_json(&m.park(a.project()?, a.workspace()?, unsaved)?))
            }
            "resume" => ok(ws_json(&m.resume(a.project()?, a.workspace()?, a.flag("start_dev_server"))?)),
            "open_locally" => ok(ws_json(&m.open_locally(a.project()?, a.str("branch")?, a.flag("start_dev_server"))?)),
            "set_ticket" => ok(ws_json(&m.set_ticket(a.project()?, a.workspace()?, a.opt("ticket"), a.opt("title"))?)),
            "discard" => {
                m.discard(a.project()?, a.workspace()?, a.confirm())?;
                ok(json!({"discarded": true}))
            }
            "discard_changes" => {
                let paths = params.get("paths").and_then(|p| p.as_array()).map(|p| p.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
                ok(ws_json(&m.discard_changes(a.project()?, a.workspace()?, paths, a.confirm())?))
            }
            "start_dev_server" => ok(dev_json(&m.start_dev_server(a.project()?, a.workspace()?)?)),
            "stop_dev_server" => ok(dev_json(&m.stop_dev_server(a.project()?, a.workspace()?)?)),
            "restart_dev_server" => ok(dev_json(&m.restart_dev_server(a.project()?, a.workspace()?)?)),
            "dev_server_status" => ok(dev_json(&m.dev_server(a.project()?, a.workspace()?)?)),
            "dev_server_output" => {
                let n = params.get("max_lines").and_then(|x| x.as_u64()).unwrap_or(50) as u32;
                ok(json!(m.dev_server_output(a.project()?, a.workspace()?, n)?))
            }
            other => Err(ActionError::Unknown { message: format!("There is no action \"{other}\".") }),
        }
    }
}

fn project_json(p: &crate::workspace::Project) -> Value {
    json!({"id": p.id, "name": p.name, "path": p.path, "base_branch": p.base_branch, "github": p.github, "dev_command": p.dev_command, "current_workspace": p.current_workspace})
}

/// Registers every `Workspaces` method (and Keep) as an action.
pub fn register_workspace_actions(bus: &ActionBus, manager: Arc<Manager>) {
    let h: Arc<dyn ActionHandler> = Arc::new(WorkspaceActions { manager });
    let d = |name: &str, desc: &str, params: Value, flags: Flags| declare(bus, name, desc, params, flags, false, h.clone());
    d("list_projects", "List the projects open in Studio.", schema(&[], &[]), READ);
    d("open_project", "Open a git repository folder as a project.", schema(&[("folder", "string", "Absolute path of a folder inside a git repository.")], &["folder"]), WRITE);
    d("clone_project", "Clone a GitHub repository (owner/name or URL) with gh and open it.", schema(&[("repo", "string", "owner/name or a URL."), ("into", "string", "Folder to clone into.")], &["repo"]), WRITE);
    d("remove_project", "Take a project off the list and stop its dev servers. Nothing on disk is deleted.", schema(&[PW], &[]), ASK);
    d("set_dev_command", "Set the command dev servers start with ({port} stands for the port); omit to use the detected one.", schema(&[PW, ("command", "string", "The command.")], &[]), WRITE);
    d("list_workspaces", "List the project's workspaces (one branch, one worktree, one dev server each) with their live state: unsaved files, ahead/behind, pull request, dev server.", schema(&[PW], &[]), READ);
    d("get_workspace", "One workspace with its live state.", schema(&[PW, WS], &[]), READ);
    d("select_workspace", "Make a workspace the one that is open.", schema(&[PW, WS], &[]), WRITE);
    d("refresh_project", "Fetch from GitHub and refresh each workspace's pull request. Slow.", schema(&[PW], &[]), READ);
    d("remote_branches", "Branches on GitHub that have no workspace here.", schema(&[PW], &[]), READ);
    d(
        "start_work",
        "Start work: a new branch and worktree. With `parent` it is a variant (a child workspace) of that workspace. Returns the new workspace; its `path` is the folder to work in.",
        schema(
            &[PW, ("title", "string", "What the work is called."), ("ticket", "string", "Ticket key, e.g. ACME-151."), ("parent", "string", "Workspace id to make a variant of."), ("carry_base_edits", "boolean", "Move unsaved changes of the project folder into the new workspace."), ("start_dev_server", "boolean", "Also start its dev server.")],
            &["title"],
        ),
        WRITE,
    );
    d("save", "Save: save all unsaved changes of the workspace and put them online.", schema(&[PW, WS, ("message", "string", "Name of this save; written from the changed files when omitted.")], &[]), WRITE);
    d("share", "Share: push the branch and open (or return) a pull request.", schema(&[PW, WS, ("title", "string", "Pull request title."), ("body", "string", "Pull request description."), ("draft", "boolean", "Open as a draft.")], &[]), ASK);
    d(
        "sign_off",
        "Sign off: approve and squash-merge the pull request into base, then remove the workspace.",
        schema(&[PW, WS, ("confirm", "boolean", "Go ahead even though checks are pending/failing.")], &[]),
        Flags { destructive: true, confirm: true, read_only: false },
    );
    d("update_from_base", "Merge base's (or the parent's) new commits into the workspace. May stop on conflicts.", schema(&[PW, WS], &[]), WRITE);
    d("pull", "Bring a teammate's commits on this branch into the workspace.", schema(&[PW, WS], &[]), WRITE);
    d(
        "resolve_conflict",
        "Decide one conflicted file of a stopped update. Returns the conflicts that remain.",
        schema(&[PW, WS, ("path", "string", "The conflicted file."), ("resolution", "string", "keep_mine, take_theirs or as_edited (the file as it is now, without conflict markers).")], &["path", "resolution"]),
        WRITE,
    );
    d("continue_update", "Finish a stopped update once every conflict is resolved.", schema(&[PW, WS], &[]), WRITE);
    d("abort_update", "Give up a stopped update; the workspace is as it was before.", schema(&[PW, WS], &[]), WRITE);
    d(
        "keep_variant",
        "Keep a variant: commit its unsaved changes, merge its branch into its parent workspace, then discard the variant. A conflict stops in the parent like update_from_base.",
        schema(&[PW, ("variant", "string", "The variant's workspace id.")], &["variant"]),
        LOSES,
    );
    d("park", "Park: keep the branch, stop the dev server, free the worktree.", schema(&[PW, WS, ("unsaved", "string", "ask (default), save or discard what is unsaved.")], &[]), WRITE);
    d("resume", "Resume a parked workspace.", schema(&[PW, WS, ("start_dev_server", "boolean", "Start the dev server too.")], &[]), WRITE);
    d("open_locally", "Open a workspace for an existing branch (a teammate's or a cloud agent's).", schema(&[PW, ("branch", "string", "The branch name."), ("start_dev_server", "boolean", "Start its dev server.")], &["branch"]), WRITE);
    d("set_ticket", "Attach the workspace to a ticket (omit to detach) and optionally rename it.", schema(&[PW, WS, ("ticket", "string", "Ticket key."), ("title", "string", "New title.")], &[]), WRITE);
    d(
        "discard",
        "Discard the workspace: stop its dev server, delete its worktree and local branch. Loses unsaved work.",
        schema(&[PW, WS, ("confirm", "boolean", "Go ahead although unsaved changes or unpushed commits would be lost.")], &[]),
        LOSES,
    );
    d(
        "discard_changes",
        "Discard unsaved changes of the workspace (all, or the listed paths), keeping the workspace.",
        schema(&[PW, WS, ("paths", "strings", "Paths to discard; empty means all."), ("confirm", "boolean", "Required.")], &[]),
        LOSES,
    );
    d("start_dev_server", "Start the workspace's dev server; returns at once.", schema(&[PW, WS], &[]), WRITE);
    d("stop_dev_server", "Stop the workspace's dev server.", schema(&[PW, WS], &[]), WRITE);
    d("restart_dev_server", "Stop and start the dev server, on a new port.", schema(&[PW, WS], &[]), WRITE);
    d("dev_server_status", "The dev server's state: status, port, url.", schema(&[PW, WS], &[]), READ);
    d("dev_server_output", "The last lines the dev server printed.", schema(&[PW, WS, ("max_lines", "integer", "How many lines (default 50).")], &[]), READ);
}

// ───────────────────────────── the app's actions ─────────────────────────────

struct HostActions {
    host: Option<Arc<dyn ActionHost>>,
}

impl ActionHandler for HostActions {
    fn perform(&self, name: &str, params: &Value, ctx: &Ctx) -> Result<Value, ActionError> {
        let host = self.host.as_ref().ok_or_else(|| ActionError::HostUnavailable { message: "The Studio app is not connected to answer this.".into() })?;
        let mut params = params.clone();
        // The thread's project and workspace travel with the call, so the app can tell frames apart.
        if let (Some((p, w)), Some(obj)) = (&ctx.defaults, params.as_object_mut()) {
            obj.entry("project").or_insert(json!(p));
            obj.entry("workspace").or_insert(json!(w));
        }
        let text = host.perform(name.to_string(), params.to_string(), ctx.actor.clone())?;
        if text.trim().is_empty() {
            return Ok(json!({}));
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }
}

/// Declares the UI-bound actions; `host` performs them.
pub fn register_host_actions(bus: &ActionBus, host: Option<Arc<dyn ActionHost>>) {
    let h: Arc<dyn ActionHandler> = Arc::new(HostActions { host });
    let d = |name: &str, desc: &str, params: Value, flags: Flags| declare(bus, name, desc, params, flags, true, h.clone());
    let frame = ("frame", "string", "Frame id (a screen, state or viewport on the canvas); the selected frame when omitted.");
    d(
        "select_element",
        "Select an element on the canvas, as a click would. Returns the selection (see get_selection).",
        schema(&[frame, ("selector", "string", "CSS selector in the frame's page."), ("node_id", "integer", "A node id from an earlier selection."), ("x", "number", "Or a point in the frame, CSS px."), ("y", "number", "")], &[]),
        WRITE,
    );
    d(
        "get_selection",
        "The current selection: element (tag, id, classes, text), the component source `file:line` from data-pyro-src, matched CSS rules and computed styles, and the frame.",
        schema(&[], &[]),
        READ,
    );
    d(
        "apply_edit_intents",
        "Apply EditIntents (style, text, token edits) to the live page; they are one undo step, shown on the canvas, and written to code at Save. `intents` is the EditIntent JSON array.",
        schema(&[frame, ("intents", "json", "Array of EditIntent objects, as the edit session accepts them.")], &["intents"]),
        WRITE,
    );
    d("undo", "Undo the last edit of the workspace (a user's or an agent's).", schema(&[], &[]), WRITE);
    d("redo", "Redo the edit that was undone.", schema(&[], &[]), WRITE);
    d("set_mode", "Switch the app's mode.", schema(&[("mode", "string", "One of: overview, build, design, projects.")], &["mode"]), WRITE);
    d("open_frame", "Open a frame on the canvas for a route of the workspace's dev server (optionally in a State).", schema(&[("route", "string", "Path such as /pricing, or a full URL."), ("viewport", "string", "phone, tablet or desktop."), ("state", "string", "A State name to apply.")], &["route"]), WRITE);
    d("open_state", "Apply a named State (overrides, pre-fill) to a frame.", schema(&[frame, ("state", "string", "The State's name.")], &["state"]), WRITE);
    d("screenshot_frame", "Take a screenshot of a frame (or of the selection). Returns the path of a PNG file and its size.", schema(&[frame, ("selection_only", "boolean", "Crop to the selected element.")], &[]), READ);
}

// ───────────────────────────── tests ─────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    struct Echo;
    impl ActionHandler for Echo {
        fn perform(&self, name: &str, params: &Value, ctx: &Ctx) -> Result<Value, ActionError> {
            Ok(json!({"name": name, "params": params, "approved": ctx.approved, "defaults": ctx.defaults}))
        }
    }

    fn bus() -> Arc<ActionBus> {
        let bus = Arc::new(ActionBus::new());
        let h: Arc<dyn ActionHandler> = Arc::new(Echo);
        declare(&bus, "read", "reads", schema(&[("x", "string", "x")], &["x"]), READ, false, h.clone());
        declare(&bus, "wipe", "wipes", schema(&[], &[]), LOSES, false, h);
        bus.set_defaults(Some(Arc::new(|t| (t == "t1").then(|| ("proj".to_string(), "ws".to_string())))));
        bus
    }

    #[test]
    fn registry_lists_and_validates() {
        let bus = bus();
        let names: Vec<String> = bus.list().into_iter().map(|a| a.name).collect();
        assert_eq!(names, ["read", "wipe"]);
        assert!(matches!(bus.perform("nope", "{}", Actor::User), Err(ActionError::Unknown { .. })));
        assert!(matches!(bus.perform("read", "{}", Actor::User), Err(ActionError::Invalid { .. })));
        assert!(matches!(bus.perform("read", "[1]", Actor::User), Err(ActionError::Invalid { .. })));
        assert!(matches!(bus.perform("read", "not json", Actor::User), Err(ActionError::Invalid { .. })));
        let out: Value = serde_json::from_str(&bus.perform("read", r#"{"x":"1"}"#, Actor::User).unwrap()).unwrap();
        assert_eq!(out["params"]["x"], "1");
        assert_eq!(out["defaults"], Value::Null);
    }

    #[test]
    fn every_call_is_logged_with_its_actor() {
        let bus = bus();
        bus.perform("read", r#"{"x":"a"}"#, Actor::User).unwrap();
        let out: Value = serde_json::from_str(&bus.perform("read", r#"{"x":"b"}"#, Actor::Agent { thread: "t1".into() }).unwrap()).unwrap();
        assert_eq!(out["defaults"], json!(["proj", "ws"]));
        let _ = bus.perform("read", "{}", Actor::User);
        let log = bus.log(10);
        assert_eq!(log.len(), 3);
        assert_eq!((log[0].actor.clone(), log[0].status), (Actor::User, ActionStatus::Done));
        assert_eq!(log[1].actor, Actor::Agent { thread: "t1".into() });
        assert_eq!(log[1].action, "read");
        assert!(log[1].result_json.as_deref().unwrap().contains("proj"));
        assert_eq!(log[2].status, ActionStatus::Failed);
        assert!(log[2].error.is_some());
        assert_eq!(bus.log(1).len(), 1);
    }

    #[test]
    fn a_user_call_to_a_destructive_action_is_not_parked() {
        let bus = bus();
        let out: Value = serde_json::from_str(&bus.perform("wipe", "{}", Actor::User).unwrap()).unwrap();
        assert_eq!(out["approved"], false);
    }

    fn wait_pending(bus: &ActionBus) -> Approval {
        for _ in 0..200 {
            if let Some(a) = bus.pending_approvals().into_iter().next() {
                return a;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no approval arrived");
    }

    #[test]
    fn an_agents_destructive_call_waits_for_approval() {
        let bus = bus();
        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let e = events.clone();
        bus.set_sink(Some(Arc::new(move |ev| {
            e.lock().unwrap().push(match ev {
                BusEvent::Logged(l) => format!("log:{:?}", l.status),
                BusEvent::ApprovalNeeded(a) => format!("needed:{}", a.action),
                BusEvent::ApprovalResolved { approved, .. } => format!("resolved:{approved}"),
            });
        })));
        let b = bus.clone();
        let call = std::thread::spawn(move || b.perform("wipe", "{}", Actor::Agent { thread: "t1".into() }));
        let ap = wait_pending(&bus);
        assert_eq!((ap.action.as_str(), ap.thread.as_str(), ap.destructive), ("wipe", "t1", true));
        assert_eq!(bus.log(1)[0].status, ActionStatus::WaitingForApproval);
        bus.approve(&ap.id).unwrap();
        let out: Value = serde_json::from_str(&call.join().unwrap().unwrap()).unwrap();
        assert_eq!(out["approved"], true);
        assert!(bus.pending_approvals().is_empty());
        assert_eq!(bus.log(1)[0].status, ActionStatus::Done);
        assert!(matches!(bus.approve(&ap.id), Err(ActionError::Unknown { .. })));
        let ev = events.lock().unwrap().clone();
        assert!(ev.contains(&"needed:wipe".to_string()) && ev.contains(&"resolved:true".to_string()), "{ev:?}");
    }

    #[test]
    fn a_denied_or_unanswered_call_does_not_run() {
        let bus = bus();
        let b = bus.clone();
        let call = std::thread::spawn(move || b.perform("wipe", "{}", Actor::Agent { thread: "t1".into() }));
        let ap = wait_pending(&bus);
        bus.deny(&ap.id).unwrap();
        assert!(matches!(call.join().unwrap(), Err(ActionError::Denied { .. })));
        assert_eq!(bus.log(1)[0].status, ActionStatus::Denied);
        // No answer in time counts as no.
        bus.set_approval_timeout(Duration::from_millis(50));
        assert!(matches!(bus.perform("wipe", "{}", Actor::Agent { thread: "t1".into() }), Err(ActionError::Denied { .. })));
        // Stopping a thread denies what it waits on.
        bus.set_approval_timeout(Duration::from_secs(30));
        let b = bus.clone();
        let call = std::thread::spawn(move || b.perform("wipe", "{}", Actor::Agent { thread: "t1".into() }));
        wait_pending(&bus);
        bus.deny_thread("t1");
        assert!(matches!(call.join().unwrap(), Err(ActionError::Denied { .. })));
    }

    #[test]
    fn host_actions_go_to_the_host_with_the_threads_workspace() {
        struct Host(Mutex<Vec<(String, String, Actor)>>);
        impl ActionHost for Host {
            fn perform(&self, name: String, params_json: String, actor: Actor) -> Result<String, ActionError> {
                self.0.lock().unwrap().push((name, params_json, actor));
                Ok(r#"{"file":"src/Card.tsx","line":12}"#.into())
            }
        }
        let host = Arc::new(Host(Mutex::new(Vec::new())));
        let bus = ActionBus::new();
        register_host_actions(&bus, Some(host.clone()));
        bus.set_defaults(Some(Arc::new(|_| Some(("proj".into(), "ws".into())))));
        let out: Value = serde_json::from_str(&bus.perform("get_selection", "{}", Actor::Agent { thread: "t1".into() }).unwrap()).unwrap();
        assert_eq!(out["line"], 12);
        let calls = host.0.lock().unwrap().clone();
        assert_eq!(calls[0].0, "get_selection");
        assert!(calls[0].1.contains(r#""workspace":"ws""#));
        assert_eq!(calls[0].2, Actor::Agent { thread: "t1".into() });
        assert!(matches!(bus.perform("apply_edit_intents", "{}", Actor::User), Err(ActionError::Invalid { .. })));
        let none = ActionBus::new();
        register_host_actions(&none, None);
        assert!(matches!(none.perform("undo", "{}", Actor::User), Err(ActionError::HostUnavailable { .. })));
        let names: Vec<String> = bus.list().into_iter().map(|a| a.name).collect();
        for n in ["select_element", "get_selection", "apply_edit_intents", "undo", "redo", "set_mode", "open_frame", "open_state", "screenshot_frame"] {
            assert!(names.iter().any(|x| x == n), "{n}");
        }
    }
}
