//! Antigravity provider adapter (phase 16): one long-lived `agy acp` per thread, spoken to as an
//! ACP client (Agent Client Protocol, JSON-RPC 2.0 over stdio, <https://agentclientprotocol.com>).
//!
//! How the pieces fit: [`AntigravityFactory::start`] spawns the process and one actor thread.
//! The actor is the only owner of the protocol state; it reads one inbox that the process's
//! stdout reader and the session's methods both feed, so nothing here needs a lock beyond the
//! two small shared flags. Everything the agent does comes out as [`ProviderEvent`]s.
//!
//! Choices, each with its source (the T3 Code adapter, MIT, read as reference only):
//! - Launch: `agy acp` (`agy --help` lists the `acp` subcommand; T3's
//!   `buildAntigravityAcpSpawnInput` starts `["acp", "--gemini-dir", .., "--app-data-dir", ..]`).
//!   We use the user's own agy profile, so there are no profile flags. Argv and program are
//!   configurable on the factory.
//! - Client capabilities: none. We declare no `fs` and no `terminal`, so the agent uses its own
//!   tools. T3 declares `fs.writeTextFile: false` on purpose: advertising writes swaps the
//!   agent's diff edits for whole-file edits (`AntigravityAcpSupport.ts`).
//! - Authentication: `authenticate` with `oauth-personal` when the agent lists it (T3 does it
//!   eagerly, `authMethodId`), and once more if `session/new` answers "auth required". A login
//!   that needs a person fails the run in plain words; this adapter never signs anyone in.
//! - Resume: `session/resume` when advertised (T3: `preferResumeSession: true`, because
//!   `session/load` replays the history), else `session/load`; if the agent refuses to resume,
//!   a fresh session is started and its id is reported (the orchestrator stores the new id).
//! - Steer: another `session/prompt` while one runs. `agy acp` >= 1.5.0 answers the running
//!   prompt `end_turn` and carries the turn on under the new one
//!   (`antigravitySteersWithPrompt`, `steersWithPrompt` in provider-acp `adapter.ts`), so the
//!   run ends when the newest prompt has answered.
//! - Mode: `session/set_mode` (or the `mode` config option). Only `default` and `auto` exist in
//!   agy; the CLI rejects `yolo` and `auto_edit` (`antigravitySessionMode`), so Auto maps to
//!   `auto` when the agent offers it and every other mode to `default`: the orchestrator already
//!   answers requests by the thread's runtime mode.

mod acp;

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use self::acp::{Incoming, Process, RpcError, SpawnSpec};
use crate::threads::model::*;
use crate::threads::session::*;

/// ACP protocol version this client speaks.
const PROTOCOL_VERSION: i64 = 1;
const METHOD_NOT_FOUND: i64 = -32601;
const AUTH_REQUIRED: i64 = -32000;

/// Starts `agy acp` sessions.
#[derive(Clone, Debug)]
pub struct AntigravityFactory {
    pub program: OsString,
    pub args: Vec<String>,
    /// Added to the child's environment.
    pub env: Vec<(String, String)>,
    /// The ACP auth method to authenticate with, when the agent lists it. `None` never authenticates.
    pub auth_method: Option<String>,
    /// How long `initialize` through `session/new` may take.
    pub startup_timeout: Duration,
    /// How long a new turn waits for the cancelled one to answer before it goes out anyway.
    pub cancel_grace: Duration,
}

impl Default for AntigravityFactory {
    fn default() -> Self {
        AntigravityFactory::new()
    }
}

impl AntigravityFactory {
    /// `~/.local/bin/agy` when it exists (an app launched from the Dock has a short PATH), else `agy`.
    pub fn new() -> AntigravityFactory {
        let installed = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/bin/agy")).filter(|p| p.exists());
        AntigravityFactory {
            program: installed.map(PathBuf::into_os_string).unwrap_or_else(|| "agy".into()),
            args: vec!["acp".into()],
            // A sign-in must not open a browser window on its own.
            env: vec![("BROWSER".into(), "true".into())],
            auth_method: Some("oauth-personal".into()),
            startup_timeout: Duration::from_secs(60),
            cancel_grace: Duration::from_secs(5),
        }
    }

    pub fn with_program(mut self, program: impl Into<OsString>, args: Vec<String>) -> Self {
        self.program = program.into();
        self.args = args;
        self
    }

    pub fn with_env(mut self, key: &str, value: &str) -> Self {
        self.env.retain(|(k, _)| k != key);
        self.env.push((key.to_string(), value.to_string()));
        self
    }

    pub fn with_auth_method(mut self, method: Option<&str>) -> Self {
        self.auth_method = method.map(str::to_string);
        self
    }

    pub fn with_timeouts(mut self, startup: Duration, cancel_grace: Duration) -> Self {
        self.startup_timeout = startup;
        self.cancel_grace = cancel_grace;
        self
    }
}

impl SessionFactory for AntigravityFactory {
    fn start(&self, ctx: SessionContext) -> Result<SessionHandle, String> {
        let (inbox_tx, inbox_rx) = mpsc::channel::<Msg>();
        let (ev_tx, ev_rx) = mpsc::channel();
        let process = Process::spawn(SpawnSpec { program: &self.program, args: &self.args, cwd: &ctx.cwd, env: &self.env }, inbox_tx.clone(), Msg::In)?;
        let shared = Arc::new(Shared::default());
        let actor = Actor::new(self.clone(), ctx, process, inbox_rx, ev_tx, shared.clone());
        let join = std::thread::Builder::new().name("antigravity-session".into()).spawn(move || actor.run()).map_err(|e| e.to_string())?;
        Ok(SessionHandle { session: Box::new(AntigravitySession { inbox: inbox_tx, shared, join: Some(join) }), events: ev_rx })
    }
}

#[derive(Default)]
struct Shared {
    /// Why the session cannot take work any more.
    dead: Mutex<Option<String>>,
    /// A turn was handed over and has not ended (or been interrupted).
    turn_active: AtomicBool,
}

impl Shared {
    fn dead(&self) -> Option<String> {
        self.dead.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

enum Msg {
    In(Incoming),
    Cmd(Cmd),
}

enum Cmd {
    Turn(RunId, String),
    Steer(String),
    Interrupt,
    Respond(RequestId, RequestResponse),
    Model(Option<String>, Option<String>),
    Mode(RuntimeMode),
    Shutdown,
}

struct AntigravitySession {
    inbox: Sender<Msg>,
    shared: Arc<Shared>,
    join: Option<JoinHandle<()>>,
}

impl AntigravitySession {
    fn send(&self, cmd: Cmd) -> Result<(), String> {
        if let Some(why) = self.shared.dead() {
            return Err(why);
        }
        self.inbox.send(Msg::Cmd(cmd)).map_err(|_| "The agent's session has ended.".to_string())
    }
}

impl ProviderSession for AntigravitySession {
    fn send_turn(&mut self, run: &RunId, text: &str) -> Result<(), String> {
        self.send(Cmd::Turn(run.clone(), text.to_string()))?;
        self.shared.turn_active.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn steer(&mut self, text: &str) -> Result<(), String> {
        if !self.shared.turn_active.load(Ordering::SeqCst) {
            return Err("There is no turn in progress to add to.".into());
        }
        self.send(Cmd::Steer(text.to_string()))
    }

    fn interrupt(&mut self) {
        self.shared.turn_active.store(false, Ordering::SeqCst);
        let _ = self.send(Cmd::Interrupt);
    }

    fn respond(&mut self, request_id: &RequestId, response: &RequestResponse) {
        let _ = self.send(Cmd::Respond(request_id.clone(), response.clone()));
    }

    fn set_model(&mut self, model: Option<&str>, effort: Option<&str>) {
        let _ = self.send(Cmd::Model(model.map(str::to_string), effort.map(str::to_string)));
    }

    fn set_mode(&mut self, mode: RuntimeMode) {
        let _ = self.send(Cmd::Mode(mode));
    }

    fn shutdown(&mut self) {
        if let Some(join) = self.join.take() {
            let _ = self.inbox.send(Msg::Cmd(Cmd::Shutdown));
            let _ = join.join();
        }
    }
}

impl Drop for AntigravitySession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ---------------------------------------------------------------------------------------------
// The actor
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Initializing,
    Authenticating,
    OpeningSession,
    Ready,
}

enum Pending {
    Initialize,
    Authenticate,
    /// `resumed`: the request was `session/resume` or `session/load`.
    OpenSession { resumed: bool },
    Prompt,
    /// A write the agent may refuse; the answer changes nothing here.
    Other,
}

#[derive(Default)]
struct Caps {
    load: bool,
    resume: bool,
    auth_methods: Vec<String>,
}

struct ConfigOption {
    id: String,
    category: String,
    values: Vec<String>,
    current: Option<String>,
}

#[derive(Default)]
struct SessionInfo {
    current_mode: Option<String>,
    modes: Vec<String>,
    current_model: Option<String>,
    models: Vec<String>,
    /// `{modelId, name}` of each available model (the name falls back to the id).
    model_options: Vec<ModelOption>,
    options: Vec<ConfigOption>,
}

#[derive(PartialEq, Clone, Copy)]
enum Streaming {
    Text,
    Thought,
}

struct Tool {
    item: ItemId,
    done: bool,
    output: String,
}

struct Run {
    id: RunId,
    /// Prompt requests of this run that have not answered.
    prompts: Vec<i64>,
    newest: i64,
    /// What the newest prompt answered, once it has.
    last: Option<Result<Value, RpcError>>,
    items: u32,
    requests: u32,
    open: Option<(Streaming, ItemId)>,
    tools: HashMap<String, Tool>,
    last_plan: String,
}

struct PendingPermission {
    rpc_id: Value,
    /// `(optionId, kind)` as offered.
    options: Vec<(String, String)>,
}

struct Actor {
    cfg: AntigravityFactory,
    ctx: SessionContext,
    process: Process,
    inbox: Receiver<Msg>,
    events: Sender<ProviderEvent>,
    shared: Arc<Shared>,
    next_id: i64,
    pending: HashMap<i64, Pending>,
    stage: Stage,
    authed: bool,
    caps: Caps,
    session_id: Option<String>,
    info: SessionInfo,
    mode: RuntimeMode,
    model: Option<String>,
    effort: Option<String>,
    deferred: VecDeque<Cmd>,
    run: Option<Run>,
    /// Prompts of an interrupted run that the agent still has to answer.
    draining: HashSet<i64>,
    drain_deadline: Option<Instant>,
    startup_deadline: Instant,
    perms: HashMap<RequestId, PendingPermission>,
    /// The context window as the agent last reported it: (used, size).
    context: (Option<u64>, Option<u64>),
    exit: bool,
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

impl Actor {
    fn new(cfg: AntigravityFactory, ctx: SessionContext, process: Process, inbox: Receiver<Msg>, events: Sender<ProviderEvent>, shared: Arc<Shared>) -> Actor {
        let startup_deadline = Instant::now() + cfg.startup_timeout;
        let (mode, model, effort) = (ctx.mode, ctx.model.clone(), ctx.effort.clone());
        Actor {
            cfg,
            ctx,
            process,
            inbox,
            events,
            shared,
            next_id: 0,
            pending: HashMap::new(),
            stage: Stage::Initializing,
            authed: false,
            caps: Caps::default(),
            session_id: None,
            info: SessionInfo::default(),
            mode,
            model,
            effort,
            deferred: VecDeque::new(),
            run: None,
            draining: HashSet::new(),
            drain_deadline: None,
            startup_deadline,
            perms: HashMap::new(),
            context: (None, None),
            exit: false,
        }
    }

    fn emit(&self, e: ProviderEvent) {
        let _ = self.events.send(e);
    }

    fn run(mut self) {
        let init = json!({
            "protocolVersion": PROTOCOL_VERSION,
            // No fs, no terminal: the agent uses its own tools (and keeps its diff edits).
            "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
            "clientInfo": {"name": "pyro-studio", "title": "Pyro Studio", "version": env!("CARGO_PKG_VERSION")},
        });
        self.call("initialize", init, Pending::Initialize);
        while !self.exit {
            let msg = match self.next_deadline() {
                Some(deadline) => match self.inbox.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                None => match self.inbox.recv() {
                    Ok(m) => Some(m),
                    Err(_) => break,
                },
            };
            match msg {
                Some(Msg::In(i)) => self.on_incoming(i),
                Some(Msg::Cmd(Cmd::Shutdown)) => break,
                Some(Msg::Cmd(c)) => self.on_cmd(c),
                None => self.on_deadline(),
            }
        }
        self.process.terminate();
        // `events` drops with `self`: a closed channel tells the orchestrator the session is gone.
    }

    fn next_deadline(&self) -> Option<Instant> {
        let startup = (self.stage != Stage::Ready).then_some(self.startup_deadline);
        match (startup, self.drain_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn on_deadline(&mut self) {
        let now = Instant::now();
        if self.stage != Stage::Ready && now >= self.startup_deadline {
            let secs = self.cfg.startup_timeout.as_secs();
            self.die(format!("Antigravity did not answer within {secs} seconds. Check that you are signed in (run agy once in a terminal)."));
            return;
        }
        if self.drain_deadline.is_some_and(|d| now >= d) {
            // The cancelled turn never answered: stop waiting for it.
            self.draining.clear();
            self.drain_deadline = None;
            self.flush_deferred();
        }
    }

    // ----- sending ---------------------------------------------------------------------------

    fn call(&mut self, method: &str, params: Value, kind: Pending) {
        self.next_id += 1;
        let id = self.next_id;
        self.pending.insert(id, kind);
        if let Err(e) = self.process.request(id, method, params) {
            self.die(e);
        }
    }

    fn call_prompt(&mut self, text: &str) -> Option<i64> {
        let sid = self.session_id.clone()?;
        self.call("session/prompt", json!({"sessionId": sid, "prompt": [{"type": "text", "text": text}]}), Pending::Prompt);
        (!self.exit).then_some(self.next_id)
    }

    /// The session cannot go on. The active run (or a turn that never got out) fails with `message`.
    fn die(&mut self, message: String) {
        if self.exit {
            return;
        }
        let message = match self.process.last_stderr() {
            Some(e) if !message.contains(&e) => format!("{message} (agent output: {e})"),
            _ => message,
        };
        *self.shared.dead.lock().unwrap_or_else(|e| e.into_inner()) = Some(message.clone());
        self.shared.turn_active.store(false, Ordering::SeqCst);
        // The session itself failed; the orchestrator fails the run in progress (and a turn that
        // never got out), if any.
        self.run = None;
        self.deferred.clear();
        let resume_rejected = false;
        self.emit(ProviderEvent::SessionFailed { message, resume_rejected });
        self.exit = true;
    }

    // ----- commands --------------------------------------------------------------------------

    fn on_cmd(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Turn(run, text) => {
                if self.stage == Stage::Ready && self.draining.is_empty() {
                    self.start_turn(run, &text);
                } else {
                    self.deferred.push_back(Cmd::Turn(run, text));
                }
            }
            Cmd::Steer(text) => {
                if self.run.is_some() {
                    if let Some(id) = self.call_prompt(&text) {
                        if let Some(run) = &mut self.run {
                            run.prompts.push(id);
                            run.newest = id;
                            run.last = None;
                        }
                    }
                } else if self.deferred.iter().any(|c| matches!(c, Cmd::Turn(..))) {
                    self.deferred.push_back(Cmd::Steer(text));
                }
            }
            Cmd::Interrupt => self.interrupt(),
            Cmd::Respond(id, response) => self.answer_permission(&id, &response),
            Cmd::Model(model, effort) => {
                self.model = model;
                self.effort = effort;
                if self.stage == Stage::Ready {
                    self.apply_model();
                }
            }
            Cmd::Mode(mode) => {
                self.mode = mode;
                if self.stage == Stage::Ready {
                    self.apply_mode();
                }
            }
            Cmd::Shutdown => self.exit = true,
        }
    }

    fn start_turn(&mut self, run: RunId, text: &str) {
        let Some(id) = self.call_prompt(text) else {
            if !self.exit {
                self.die("The agent has no session to send the message to.".into());
            }
            return;
        };
        self.run = Some(Run { id: run, prompts: vec![id], newest: id, last: None, items: 0, requests: 0, open: None, tools: HashMap::new(), last_plan: String::new() });
    }

    fn flush_deferred(&mut self) {
        while self.stage == Stage::Ready && self.draining.is_empty() && !self.exit {
            match self.deferred.pop_front() {
                Some(Cmd::Turn(run, text)) => self.start_turn(run, &text),
                Some(other) => self.on_cmd(other),
                None => break,
            }
        }
    }

    /// `session/cancel` (a notification, spec "Cancellation"): the agent answers the prompt with
    /// stopReason `cancelled`. Outstanding permission requests are answered `cancelled` first,
    /// as the spec requires. Late events of the run are dropped from here on.
    fn interrupt(&mut self) {
        self.deferred.retain(|c| !matches!(c, Cmd::Turn(..) | Cmd::Steer(..)));
        let Some(run) = self.run.take() else { return };
        for (_, p) in self.perms.drain().collect::<Vec<_>>() {
            let _ = self.process.respond(&p.rpc_id, json!({"outcome": {"outcome": "cancelled"}}));
        }
        if let Some(sid) = self.session_id.clone() {
            if let Err(e) = self.process.notify("session/cancel", json!({"sessionId": sid})) {
                self.die(e);
                return;
            }
        }
        self.draining.extend(run.prompts.iter().copied());
        self.drain_deadline = Some(Instant::now() + self.cfg.cancel_grace);
    }

    // ----- what comes in ---------------------------------------------------------------------

    fn on_incoming(&mut self, incoming: Incoming) {
        match incoming {
            Incoming::Response { id, result } => self.on_response(id, result),
            Incoming::Request { id, method, params } => self.on_request(id, &method, &params),
            Incoming::Notification { method, params } => {
                if method == "session/update" {
                    self.on_update(&params);
                }
            }
            Incoming::Malformed(line) => {
                if line.starts_with("Open the following link to authenticate") {
                    self.die("Antigravity is not signed in. Run agy once in a terminal and sign in, then try again.".into());
                } else {
                    self.die(format!("The agent sent something that is not protocol output: {line}"));
                }
            }
            Incoming::Closed => {
                self.process.settle_stderr();
                let message = match self.process.last_stderr() {
                    Some(e) => format!("The agent process ended unexpectedly: {e}"),
                    None => "The agent process ended unexpectedly.".to_string(),
                };
                self.die(message);
            }
        }
    }

    fn on_request(&mut self, id: Value, method: &str, params: &Value) {
        let sent = if method == "session/request_permission" {
            self.on_permission_request(id, params)
        } else {
            // fs/* and terminal/* were not declared; anything else is unknown to this client.
            self.process.respond_error(&id, METHOD_NOT_FOUND, &format!("Method not found: {method}"))
        };
        if let Err(e) = sent {
            self.die(e);
        }
    }

    fn on_response(&mut self, id: i64, result: Result<Value, RpcError>) {
        let Some(kind) = self.pending.remove(&id) else { return };
        match kind {
            Pending::Initialize => match result {
                Ok(v) => self.on_initialized(&v),
                Err(e) => self.die(format!("Antigravity did not start: {}", e.message)),
            },
            Pending::Authenticate => match result {
                Ok(_) => {
                    self.authed = true;
                    self.open_session();
                }
                Err(e) => self.die(format!("Antigravity could not sign in: {} Run agy once in a terminal and sign in.", e.message)),
            },
            Pending::OpenSession { resumed } => self.on_session_opened(resumed, result),
            Pending::Prompt => self.on_prompt_answer(id, result),
            Pending::Other => {}
        }
    }

    fn on_initialized(&mut self, v: &Value) {
        let caps = v.get("agentCapabilities").cloned().unwrap_or(Value::Null);
        self.caps.load = caps.get("loadSession").and_then(Value::as_bool).unwrap_or(false);
        self.caps.resume = caps.pointer("/sessionCapabilities/resume").is_some_and(|r| !r.is_null());
        self.caps.auth_methods = v.get("authMethods").and_then(Value::as_array).map(|a| a.iter().filter_map(|m| str_of(m, "id").map(str::to_string)).collect()).unwrap_or_default();
        match self.cfg.auth_method.clone() {
            Some(method) if self.caps.auth_methods.contains(&method) => {
                self.stage = Stage::Authenticating;
                self.call("authenticate", json!({"methodId": method}), Pending::Authenticate);
            }
            _ => self.open_session(),
        }
    }

    fn mcp_servers(&self) -> Value {
        // ACP stdio server config: env is a list of name/value pairs (spec "MCP servers").
        Value::Array(
            self.ctx
                .mcp_servers
                .iter()
                .map(|s| json!({"name": s.name, "command": s.command, "args": s.args, "env": s.env.iter().map(|(k, v)| json!({"name": k, "value": v})).collect::<Vec<_>>()}))
                .collect(),
        )
    }

    fn open_session(&mut self) {
        self.stage = Stage::OpeningSession;
        let mcp = self.mcp_servers();
        if let Some(sid) = self.ctx.resume_session_id.clone() {
            let method = if self.caps.resume {
                Some("session/resume")
            } else if self.caps.load {
                Some("session/load")
            } else {
                None
            };
            if let Some(method) = method {
                self.call(method, json!({"sessionId": sid, "cwd": self.ctx.cwd, "mcpServers": mcp}), Pending::OpenSession { resumed: true });
                return;
            }
        }
        self.call("session/new", json!({"cwd": self.ctx.cwd, "mcpServers": mcp}), Pending::OpenSession { resumed: false });
    }

    fn on_session_opened(&mut self, resumed: bool, result: Result<Value, RpcError>) {
        let v = match result {
            Ok(v) => v,
            Err(e) if e.code == AUTH_REQUIRED && !self.authed => {
                if let Some(method) = self.cfg.auth_method.clone() {
                    self.stage = Stage::Authenticating;
                    self.call("authenticate", json!({"methodId": method}), Pending::Authenticate);
                } else {
                    self.die("Antigravity is not signed in. Run agy once in a terminal and sign in, then try again.".into());
                }
                return;
            }
            Err(e) if e.code == AUTH_REQUIRED => {
                self.die("Antigravity is not signed in. Run agy once in a terminal and sign in, then try again.".into());
                return;
            }
            Err(_) if resumed => {
                // The agent no longer has that conversation: go on in a new one, and say so.
                self.emit(ProviderEvent::Notice { run: None, text: "Antigravity could not continue the earlier conversation, so this one starts fresh.".into() });
                self.ctx.resume_session_id = None;
                self.caps.resume = false;
                self.caps.load = false;
                self.open_session();
                return;
            }
            Err(e) => {
                self.die(format!("Antigravity could not open a session: {}", e.message));
                return;
            }
        };
        let sid = match (str_of(&v, "sessionId"), &self.ctx.resume_session_id) {
            (Some(s), _) => s.to_string(),
            (None, Some(r)) if resumed => r.clone(),
            _ => {
                self.die("Antigravity opened a session without an id.".into());
                return;
            }
        };
        self.info = parse_session_info(&v);
        self.session_id = Some(sid.clone());
        self.stage = Stage::Ready;
        self.emit(ProviderEvent::SessionStarted { session_id: sid });
        if !self.info.model_options.is_empty() || self.info.current_model.is_some() {
            self.emit(ProviderEvent::SessionInfo { title: None, models: Some(self.info.model_options.clone()).filter(|m| !m.is_empty()), current_model: self.info.current_model.clone() });
        }
        self.apply_mode();
        self.apply_model();
        self.flush_deferred();
    }

    // ----- mode, model -----------------------------------------------------------------------

    fn target_mode(&self) -> Option<&'static str> {
        let wanted = if self.mode == RuntimeMode::Auto { "auto" } else { "default" };
        let known = self.info.modes.iter().any(|m| m == wanted) || self.info.options.iter().any(|o| o.category == "mode" && o.values.iter().any(|v| v == wanted));
        known.then_some(wanted)
    }

    fn apply_mode(&mut self) {
        let Some(wanted) = self.target_mode() else { return };
        let Some(sid) = self.session_id.clone() else { return };
        let option = self.info.options.iter().find(|o| o.category == "mode").map(|o| (o.id.clone(), o.current.clone()));
        if let Some((id, current)) = option {
            if current.as_deref() != Some(wanted) {
                self.call("session/set_config_option", json!({"sessionId": sid, "configId": id, "value": wanted}), Pending::Other);
                self.set_current_option(&id, wanted);
            }
        } else if self.info.current_mode.as_deref() != Some(wanted) {
            self.call("session/set_mode", json!({"sessionId": sid, "modeId": wanted}), Pending::Other);
            self.info.current_mode = Some(wanted.to_string());
        }
    }

    fn set_current_option(&mut self, id: &str, value: &str) {
        if let Some(o) = self.info.options.iter_mut().find(|o| o.id == id) {
            o.current = Some(value.to_string());
        }
    }

    /// Model and effort as far as the agent lists them: a model by `session/set_model` (or the
    /// `model` config option), an effort through the `thought_level` option. Values the agent
    /// does not list are left alone rather than sent to be refused.
    fn apply_model(&mut self) {
        let Some(sid) = self.session_id.clone() else { return };
        if let Some(model) = self.model.clone() {
            let by_option = self.info.options.iter().find(|o| (o.category == "model" || o.id == "model") && o.values.contains(&model)).map(|o| (o.id.clone(), o.current.clone()));
            if self.info.models.contains(&model) {
                if self.info.current_model.as_deref() != Some(model.as_str()) {
                    self.call("session/set_model", json!({"sessionId": sid, "modelId": model}), Pending::Other);
                    self.info.current_model = Some(model);
                }
            } else if let Some((id, current)) = by_option {
                if current.as_deref() != Some(model.as_str()) {
                    self.call("session/set_config_option", json!({"sessionId": sid, "configId": id, "value": model}), Pending::Other);
                    self.set_current_option(&id, &model);
                }
            }
        }
        if let Some(effort) = self.effort.clone() {
            let option = self.info.options.iter().find(|o| o.category == "thought_level" && o.values.contains(&effort)).map(|o| (o.id.clone(), o.current.clone()));
            if let Some((id, current)) = option {
                if current.as_deref() != Some(effort.as_str()) {
                    self.call("session/set_config_option", json!({"sessionId": sid, "configId": id, "value": effort}), Pending::Other);
                    self.set_current_option(&id, &effort);
                }
            }
        }
    }

    // ----- the prompt's answer ---------------------------------------------------------------

    fn on_prompt_answer(&mut self, id: i64, result: Result<Value, RpcError>) {
        if self.draining.remove(&id) {
            // The answer of a turn that was interrupted: nothing to say about it.
            if self.draining.is_empty() {
                self.drain_deadline = None;
                self.flush_deferred();
            }
            return;
        }
        let Some(run) = &mut self.run else { return };
        if !run.prompts.contains(&id) {
            return;
        }
        run.prompts.retain(|p| *p != id);
        if id == run.newest || run.last.is_none() {
            run.last = Some(result);
        }
        if !run.prompts.is_empty() {
            return;
        }
        let Some(answer) = run.last.take() else { return };
        self.close_open_item();
        let Some(run) = self.run.take() else { return };
        self.shared.turn_active.store(false, Ordering::SeqCst);
        self.perms.clear();
        match answer {
            Err(e) if e.code == AUTH_REQUIRED => self.emit(ProviderEvent::RunFailed { run: run.id, message: "Antigravity is not signed in. Run agy once in a terminal and sign in, then try again.".into() }),
            Err(e) => self.emit(ProviderEvent::RunFailed { run: run.id, message: format!("The agent could not finish the turn: {}", e.message) }),
            Ok(v) => match str_of(&v, "stopReason").unwrap_or("end_turn") {
                "end_turn" => {
                    let mut usage = usage_of(&v);
                    usage.context_used = self.context.0;
                    usage.context_size = self.context.1;
                    self.emit(ProviderEvent::RunCompleted { run: run.id, usage })
                }
                "max_tokens" => self.emit(ProviderEvent::RunFailed { run: run.id, message: "The agent stopped because it reached its token limit.".into() }),
                "max_turn_requests" => self.emit(ProviderEvent::RunFailed { run: run.id, message: "The agent stopped because it reached the limit of model requests for one turn.".into() }),
                "refusal" => self.emit(ProviderEvent::RunFailed { run: run.id, message: "The agent refused to continue.".into() }),
                "cancelled" => self.emit(ProviderEvent::RunInterrupted { run: run.id }),
                other => self.emit(ProviderEvent::RunFailed { run: run.id, message: format!("The agent stopped the turn for a reason this app does not know ({other}).") }),
            },
        }
    }

    // ----- session/update --------------------------------------------------------------------

    fn next_item(&mut self) -> Option<ItemId> {
        let run = self.run.as_mut()?;
        run.items += 1;
        Some(format!("{}-i{}", run.id, run.items))
    }

    fn run_id(&self) -> Option<RunId> {
        self.run.as_ref().map(|r| r.id.clone())
    }

    fn close_open_item(&mut self) {
        let Some(run) = &mut self.run else { return };
        if let Some((_, item)) = run.open.take() {
            let run = run.id.clone();
            self.emit(ProviderEvent::ItemCompleted { run, item, status: ItemStatus::Completed, output: None });
        }
    }

    fn stream(&mut self, kind: Streaming, text: &str) {
        let Some(run_id) = self.run_id() else { return };
        if text.is_empty() {
            return;
        }
        if self.run.as_ref().and_then(|r| r.open.as_ref()).map(|(k, _)| *k) != Some(kind) {
            self.close_open_item();
            let Some(item) = self.next_item() else { return };
            let item_kind = if kind == Streaming::Text { ItemKind::AssistantText } else { ItemKind::Reasoning };
            self.emit(ProviderEvent::ItemStarted { run: run_id.clone(), item: item.clone(), parent: None, kind: item_kind });
            if let Some(run) = &mut self.run {
                run.open = Some((kind, item));
            }
        }
        if let Some(item) = self.run.as_ref().and_then(|r| r.open.as_ref()).map(|(_, i)| i.clone()) {
            self.emit(ProviderEvent::ItemDelta { run: run_id, item, text: text.to_string() });
        }
    }

    fn on_update(&mut self, params: &Value) {
        if self.run.is_none() || self.session_id.as_deref() != str_of(params, "sessionId") {
            // Replayed history (`session/load`), a late tail of an interrupted run, or a wake-up with no prompt open.
            if let Some(u) = params.get("update") {
                self.track_idle_update(u);
            }
            return;
        }
        let Some(u) = params.get("update") else { return };
        match str_of(u, "sessionUpdate").unwrap_or("") {
            "agent_message_chunk" => self.stream(Streaming::Text, text_of_content(u.get("content"))),
            "agent_thought_chunk" => self.stream(Streaming::Thought, text_of_content(u.get("content"))),
            "tool_call" | "tool_call_update" => self.on_tool(u),
            "plan" => self.on_plan(u),
            _ => self.track_idle_update(u),
        }
    }

    /// Updates that change what we know about the session, whether or not a run is open.
    fn track_idle_update(&mut self, u: &Value) {
        if str_of(u, "sessionUpdate") == Some("usage_update") {
            // ACP `usage_update`: `used` tokens in the context window of `size`.
            self.context = (u.get("used").and_then(Value::as_u64).or(self.context.0), u.get("size").and_then(Value::as_u64).or(self.context.1));
        }
        if str_of(u, "sessionUpdate") == Some("session_info_update") {
            if let Some(title) = str_of(u, "title").filter(|t| !t.trim().is_empty()) {
                self.emit(ProviderEvent::SessionInfo { title: Some(title.to_string()), models: None, current_model: None });
            }
        }
        if str_of(u, "sessionUpdate") == Some("current_mode_update") {
            if let Some(m) = str_of(u, "currentModeId") {
                self.info.current_mode = Some(m.to_string());
            }
        }
    }

    fn on_plan(&mut self, u: &Value) {
        let entries = u.get("entries").and_then(Value::as_array).cloned().unwrap_or_default();
        let text: Vec<String> = entries
            .iter()
            .map(|e| {
                let mark = match str_of(e, "status") {
                    Some("completed") => "[x]",
                    Some("in_progress") => "[~]",
                    _ => "[ ]",
                };
                format!("{mark} {}", str_of(e, "content").unwrap_or(""))
            })
            .collect();
        let text = text.join("\n");
        if text.is_empty() || self.run.as_ref().is_some_and(|r| r.last_plan == text) {
            return;
        }
        self.close_open_item();
        let (Some(run_id), Some(item)) = (self.run_id(), self.next_item()) else { return };
        if let Some(run) = &mut self.run {
            run.last_plan = text.clone();
        }
        self.emit(ProviderEvent::ItemStarted { run: run_id.clone(), item: item.clone(), parent: None, kind: ItemKind::Plan { text } });
        self.emit(ProviderEvent::ItemCompleted { run: run_id, item, status: ItemStatus::Completed, output: None });
    }

    fn on_tool(&mut self, u: &Value) {
        let Some(call_id) = str_of(u, "toolCallId").map(str::to_string) else { return };
        let Some(run_id) = self.run_id() else { return };
        let known = self.run.as_ref().is_some_and(|r| r.tools.contains_key(&call_id));
        if !known {
            self.close_open_item();
            let Some(item) = self.next_item() else { return };
            let title = str_of(u, "title").unwrap_or("").trim().to_string();
            let kind = str_of(u, "kind").unwrap_or("other");
            let item_kind = if matches!(kind, "edit" | "delete" | "move") {
                ItemKind::FileChange { path: path_of(u).unwrap_or_else(|| title.clone()), summary: if title.is_empty() { kind.to_string() } else { title.clone() } }
            } else {
                let name = if title.is_empty() { kind.to_string() } else { title.clone() };
                let input = match u.get("rawInput") {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(s)) => s.clone(),
                    Some(v) => v.to_string(),
                };
                ItemKind::ToolCall { name, input }
            };
            self.emit(ProviderEvent::ItemStarted { run: run_id.clone(), item: item.clone(), parent: None, kind: item_kind });
            if let Some(run) = &mut self.run {
                run.tools.insert(call_id.clone(), Tool { item, done: false, output: String::new() });
            }
        }
        let text = tool_output(u);
        let status = match str_of(u, "status") {
            Some("completed") => Some(ItemStatus::Completed),
            Some("failed") => Some(ItemStatus::Failed),
            _ => None,
        };
        let Some(tool) = self.run.as_mut().and_then(|r| r.tools.get_mut(&call_id)) else { return };
        if tool.done {
            return;
        }
        if !text.is_empty() {
            tool.output = text;
        }
        if let Some(status) = status {
            tool.done = true;
            let (item, output) = (tool.item.clone(), (!tool.output.is_empty()).then(|| tool.output.clone()));
            self.emit(ProviderEvent::ItemCompleted { run: run_id, item, status, output });
        }
    }

    // ----- permissions -----------------------------------------------------------------------

    fn on_permission_request(&mut self, rpc_id: Value, params: &Value) -> Result<(), String> {
        let (Some(run_id), true) = (self.run_id(), self.session_id.as_deref() == str_of(params, "sessionId")) else {
            // Nobody to ask (no turn is open): the spec's answer for "not now" is cancelled.
            return self.process.respond(&rpc_id, json!({"outcome": {"outcome": "cancelled"}}));
        };
        let tool = params.get("toolCall").cloned().unwrap_or(Value::Null);
        let options: Vec<(String, String)> = params
            .get("options")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|o| Some((str_of(o, "optionId")?.to_string(), str_of(o, "kind").unwrap_or("").to_string()))).collect())
            .unwrap_or_default();
        let title = str_of(&tool, "title").unwrap_or("").trim().to_string();
        let kind = match str_of(&tool, "kind").unwrap_or("other") {
            "execute" => RuntimeRequestKind::CommandApproval { command: command_of(&tool).unwrap_or_else(|| title.clone()) },
            "edit" | "delete" | "move" => RuntimeRequestKind::FileChangeApproval { path: path_of(&tool).unwrap_or_else(|| title.clone()), summary: title.clone() },
            _ => RuntimeRequestKind::Permission { what: if title.is_empty() { "The agent asks for permission.".into() } else { title.clone() } },
        };
        let Some(run) = &mut self.run else { return Ok(()) };
        run.requests += 1;
        let request_id = format!("{}-p{}", run.id, run.requests);
        self.perms.insert(request_id.clone(), PendingPermission { rpc_id, options });
        self.close_open_item();
        self.emit(ProviderEvent::RequestOpened { run: run_id, request_id, request: kind });
        Ok(())
    }

    fn answer_permission(&mut self, request_id: &RequestId, response: &RequestResponse) {
        let Some(p) = self.perms.remove(request_id) else { return };
        let pick = |kinds: &[&str]| kinds.iter().find_map(|k| p.options.iter().find(|(_, kind)| kind == k).map(|(id, _)| id.clone()));
        let chosen = match response {
            RequestResponse::Decision { decision: Decision::Accept } => pick(&["allow_once", "allow_always"]),
            RequestResponse::Decision { decision: Decision::AcceptForSession } => pick(&["allow_always", "allow_once"]),
            RequestResponse::Decision { decision: Decision::Decline } => pick(&["reject_once", "reject_always"]),
            RequestResponse::Decision { decision: Decision::Cancel } => None,
            // An answer to a question: the option the person named, else nothing.
            RequestResponse::Answers { answers } => answers.values().flatten().next().and_then(|a| p.options.iter().find(|(id, _)| id == a).map(|(id, _)| id.clone())),
        };
        let outcome = match chosen {
            Some(option_id) => json!({"outcome": "selected", "optionId": option_id}),
            None => json!({"outcome": "cancelled"}),
        };
        if let Err(e) = self.process.respond(&p.rpc_id, json!({"outcome": outcome})) {
            self.die(e);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Parsing helpers
// ---------------------------------------------------------------------------------------------

/// `{"type":"text","text":".."}` (ContentBlock) as text; other block types carry none.
fn text_of_content(c: Option<&Value>) -> &str {
    match c {
        Some(c) if str_of(c, "type") == Some("text") => str_of(c, "text").unwrap_or(""),
        _ => "",
    }
}

fn usage_of(response: &Value) -> Usage {
    // `usage` on the prompt response (ACP usage RFD); agents that use `_meta` carry the same names.
    let u = response.get("usage").or_else(|| response.pointer("/_meta/usage")).cloned().unwrap_or(Value::Null);
    let n = |keys: &[&str]| keys.iter().find_map(|k| u.get(*k).and_then(Value::as_u64)).unwrap_or(0);
    Usage::tokens(n(&["inputTokens", "input_tokens", "promptTokenCount"]), n(&["outputTokens", "output_tokens", "candidatesTokenCount"]))
}

/// The path a tool call is about: its first location, a diff's path, or a path-like argument.
fn path_of(tool: &Value) -> Option<String> {
    if let Some(p) = tool.get("locations").and_then(Value::as_array).and_then(|l| l.iter().find_map(|l| str_of(l, "path"))) {
        return Some(p.to_string());
    }
    if let Some(p) = tool.get("content").and_then(Value::as_array).and_then(|c| c.iter().find(|c| str_of(c, "type") == Some("diff")).and_then(|c| str_of(c, "path"))) {
        return Some(p.to_string());
    }
    let raw = tool.get("rawInput")?;
    ["path", "file_path", "filePath", "AbsolutePath", "TargetFile", "file"].iter().find_map(|k| str_of(raw, k)).map(str::to_string)
}

fn command_of(tool: &Value) -> Option<String> {
    let raw = tool.get("rawInput")?;
    for k in ["command", "CommandLine", "cmd"] {
        match raw.get(k) {
            Some(Value::String(s)) if !s.trim().is_empty() => return Some(s.clone()),
            Some(Value::Array(a)) => {
                let words: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
                if !words.is_empty() {
                    return Some(words.join(" "));
                }
            }
            _ => {}
        }
    }
    None
}

/// Output of a tool call update: its text content blocks, else `rawOutput`. Diffs and terminals
/// are shown by their own items, not as output.
fn tool_output(u: &Value) -> String {
    let mut out = String::new();
    if let Some(content) = u.get("content").and_then(Value::as_array) {
        for c in content {
            if str_of(c, "type") == Some("content") {
                let t = text_of_content(c.get("content"));
                if !t.is_empty() {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(t);
                }
            }
        }
    }
    if out.is_empty() {
        match u.get("rawOutput") {
            Some(Value::String(s)) => out = s.clone(),
            Some(Value::Null) | None => {}
            Some(v) => out = v.to_string(),
        }
    }
    out
}

fn parse_session_info(v: &Value) -> SessionInfo {
    let ids = |pointer: &str, key: &str| -> Vec<String> { v.pointer(pointer).and_then(Value::as_array).map(|a| a.iter().filter_map(|m| str_of(m, key).map(str::to_string)).collect()).unwrap_or_default() };
    let mut options = Vec::new();
    for o in v.get("configOptions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default() {
        let Some(id) = str_of(o, "id") else { continue };
        let mut values = Vec::new();
        // `options` is a flat list of {value,..} or groups of them ({group, options}).
        for e in o.get("options").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default() {
            if let Some(val) = str_of(e, "value") {
                values.push(val.to_string());
            } else {
                values.extend(e.get("options").and_then(Value::as_array).into_iter().flatten().filter_map(|x| str_of(x, "value").map(str::to_string)));
            }
        }
        options.push(ConfigOption { id: id.to_string(), category: str_of(o, "category").unwrap_or("").to_string(), values, current: str_of(o, "currentValue").map(str::to_string) });
    }
    SessionInfo {
        current_mode: v.pointer("/modes/currentModeId").and_then(Value::as_str).map(str::to_string),
        modes: ids("/modes/availableModes", "id"),
        current_model: v.pointer("/models/currentModelId").and_then(Value::as_str).map(str::to_string),
        models: ids("/models/availableModels", "modelId"),
        model_options: v
            .pointer("/models/availableModels")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|m| str_of(m, "modelId").map(|id| ModelOption { id: id.to_string(), name: str_of(m, "name").filter(|n| !n.is_empty()).unwrap_or(id).to_string() })).collect())
            .unwrap_or_default(),
        options,
    }
}
