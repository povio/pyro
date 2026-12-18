//! The Codex adapter (phase 16): one long-lived `codex app-server` process per thread, spoken
//! to in JSON-RPC over stdio (one JSON object per line, no `jsonrpc` field).
//!
//! The protocol is marked experimental by Codex, so everything here is tolerant: a
//! notification, item or request this build does not know is ignored and counted in
//! [`Stats`], and a line that is not JSON is dropped and counted.
//!
//! What is spoken (names from `codex app-server generate-json-schema`, codex-cli 0.170):
//! - client requests: `initialize` (then the `initialized` notification), `thread/start` or
//!   `thread/resume`, `turn/start`, `turn/steer`, `turn/interrupt`;
//! - notifications: `turn/started`, `turn/completed`, `item/started`, `item/completed`,
//!   `item/agentMessage/delta`, `item/reasoning/*Delta`, `item/commandExecution/outputDelta`,
//!   `item/fileChange/outputDelta`, `thread/tokenUsage/updated`, `error`;
//! - server requests: `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`,
//!   `item/permissions/requestApproval`, `item/tool/requestUserInput`; others are refused.
//!
//! Runtime mode to Codex policy (sent on `thread/start`/`thread/resume` and again on every
//! `turn/start`, so a change applies from the next turn). The orchestrator answers requests
//! by mode itself ([`crate::threads::decide::auto_decision`]); Codex's policy only decides
//! what is *asked*, so it is the floor and may ask more than the mode needs:
//!
//! | mode             | approvalPolicy | sandbox            | why |
//! |------------------|----------------|--------------------|-----|
//! | ApprovalRequired | `untrusted`    | `read-only`        | only known-safe reads run alone; every write and command asks |
//! | AutoAcceptEdits  | `untrusted`    | `workspace-write`  | commands still ask (the orchestrator accepts the file changes) |
//! | Auto             | `on-request`   | `workspace-write`  | commands run in the sandbox; leaving it asks |
//! | FullAccess       | `never`        | `danger-full-access` | nothing is asked, nothing is fenced |

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::threads::model::*;
use crate::threads::session::*;
use crate::workspace::git::default_signals;

/// How long `shutdown` waits for Codex to leave after SIGTERM before it is killed.
const TERM_GRACE: Duration = Duration::from_millis(1500);
/// A command's output or a diff in an item is cut here.
const TEXT_CAP: usize = 16 * 1024;

/// Counts of what was tolerated, for tests and a debug view.
#[derive(Debug, Default)]
pub struct Stats {
    pub unknown_notifications: AtomicU64,
    pub unknown_items: AtomicU64,
    pub unknown_requests: AtomicU64,
    pub malformed_lines: AtomicU64,
}

/// Starts `codex app-server` processes. The program and the arguments around `app-server` are
/// settable so tests can run a fake.
#[derive(Clone)]
pub struct CodexFactory {
    program: OsString,
    pre_args: Vec<OsString>,
    extra_args: Vec<String>,
    env: Vec<(String, String)>,
    stats: Arc<Stats>,
}

impl Default for CodexFactory {
    fn default() -> Self {
        CodexFactory::new()
    }
}

impl CodexFactory {
    /// Runs `codex` from the PATH.
    pub fn new() -> CodexFactory {
        CodexFactory { program: "codex".into(), pre_args: Vec::new(), extra_args: Vec::new(), env: Vec::new(), stats: Arc::default() }
    }

    pub fn program(mut self, program: impl Into<OsString>) -> CodexFactory {
        self.program = program.into();
        self
    }

    /// Arguments before `app-server` (a fake that is a script run by an interpreter).
    pub fn pre_args<I: IntoIterator<Item = S>, S: Into<OsString>>(mut self, args: I) -> CodexFactory {
        self.pre_args = args.into_iter().map(Into::into).collect();
        self
    }

    /// Arguments after the `-c` overrides, for example `--enable <feature>`.
    pub fn extra_args<I: IntoIterator<Item = S>, S: Into<String>>(mut self, args: I) -> CodexFactory {
        self.extra_args = args.into_iter().map(Into::into).collect();
        self
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> CodexFactory {
        self.env.push((key.into(), value.into()));
        self
    }

    /// The counters of everything this factory's sessions tolerated.
    pub fn stats(&self) -> Arc<Stats> {
        self.stats.clone()
    }

    /// The `app-server` arguments for a session (without the program).
    pub fn args_for(&self, ctx: &SessionContext) -> Vec<String> {
        let mut args: Vec<String> = vec!["app-server".into()];
        args.extend(mcp_config_args(&ctx.mcp_servers));
        args.extend(self.extra_args.iter().cloned());
        args
    }
}

/// `-c mcp_servers.<name>.command="..."`, `.args=[...]` and `.env={...}` for each server.
pub fn mcp_config_args(servers: &[McpServerConfig]) -> Vec<String> {
    let mut out = Vec::new();
    for s in servers {
        let key = toml_key(&s.name);
        out.push("-c".to_string());
        out.push(format!("mcp_servers.{key}.command={}", toml_str(&s.command)));
        out.push("-c".to_string());
        out.push(format!("mcp_servers.{key}.args=[{}]", s.args.iter().map(|a| toml_str(a)).collect::<Vec<_>>().join(", ")));
        if !s.env.is_empty() {
            out.push("-c".to_string());
            out.push(format!("mcp_servers.{key}.env={{{}}}", s.env.iter().map(|(k, v)| format!("{} = {}", toml_key(k), toml_str(v))).collect::<Vec<_>>().join(", ")));
        }
    }
    out
}

fn toml_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => o.push_str(&format!("\\u{:04X}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn toml_key(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        s.to_string()
    } else {
        toml_str(s)
    }
}

/// approvalPolicy, sandbox mode (thread level) and sandbox policy (turn level) of a mode.
fn policy(mode: RuntimeMode) -> (&'static str, &'static str, Value) {
    match mode {
        RuntimeMode::ApprovalRequired => ("untrusted", "read-only", json!({"type": "readOnly"})),
        RuntimeMode::AutoAcceptEdits => ("untrusted", "workspace-write", json!({"type": "workspaceWrite"})),
        RuntimeMode::Auto => ("on-request", "workspace-write", json!({"type": "workspaceWrite"})),
        RuntimeMode::FullAccess => ("never", "danger-full-access", json!({"type": "dangerFullAccess"})),
    }
}

impl SessionFactory for CodexFactory {
    fn start(&self, ctx: SessionContext) -> Result<SessionHandle, String> {
        if !Path::new(&ctx.cwd).is_dir() {
            return Err(format!("The folder {} does not exist.", ctx.cwd));
        }
        let mut command = Command::new(&self.program);
        command.args(&self.pre_args).args(self.args_for(&ctx)).current_dir(&ctx.cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        for (k, v) in &self.env {
            command.env(k, v);
        }
        default_signals(&mut command);
        // Its own process group: shutdown ends whatever Codex started, too.
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command.spawn().map_err(|e| format!("Codex could not be started ({}): {e}. Is it installed and on the PATH?", self.program.to_string_lossy()))?;
        let pid = child.id() as i32;
        let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Codex started without its pipes.".to_string());
        };
        let (tx, rx) = mpsc::channel();
        let (approval, sandbox, _) = policy(ctx.mode);
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                next_id: 1,
                pending: HashMap::new(),
                ready: false,
                ended: false,
                thread_id: None,
                resume_id: ctx.resume_session_id.clone(),
                cwd: ctx.cwd.clone(),
                start_model: ctx.model.clone(),
                start_policy: (approval, sandbox),
                queued: None,
                active: None,
                stale: HashSet::new(),
                interrupted_runs: HashSet::new(),
                items: HashMap::new(),
                item_order: 0,
                approvals: HashMap::new(),
                total: (0, 0),
                mode: ctx.mode,
                model: ctx.model.clone(),
                effort: ctx.effort.clone(),
            }),
            events: Mutex::new(Some(tx)),
            writer: Mutex::new(Some(stdin)),
            child: Mutex::new(Some(child)),
            pid,
            stderr_tail: Mutex::new(VecDeque::new()),
            stats: self.stats.clone(),
            shutting_down: AtomicBool::new(false),
        });
        let reader = {
            let shared = shared.clone();
            std::thread::Builder::new().name("codex-reader".into()).spawn(move || reader_loop(shared, stdout))
        };
        let errors = {
            let shared = shared.clone();
            std::thread::Builder::new().name("codex-stderr".into()).spawn(move || stderr_loop(shared, stderr))
        };
        let (Ok(reader), Ok(errors)) = (reader, errors) else {
            shared.kill_group();
            return Err("Codex could not be started: no thread for its output.".to_string());
        };
        // The handshake runs on the reader's side of the pipe: nothing here waits for Codex.
        {
            let mut st = shared.lock();
            let params = json!({
                "clientInfo": {"name": "pyro-studio", "title": "Pyro Studio", "version": env!("CARGO_PKG_VERSION")},
                "capabilities": {"experimentalApi": true},
            });
            if let Err(e) = shared.request(&mut st, "initialize", params, Pending::Initialize) {
                drop(st);
                shared.kill_group();
                return Err(e);
            }
        }
        Ok(SessionHandle { session: Box::new(CodexSession { shared, threads: vec![reader, errors], closed: false }), events: rx })
    }
}

// ---- shared state --------------------------------------------------------------------------

struct Shared {
    state: Mutex<State>,
    /// Lock order: `state` before `events` and `writer`, never the other way round.
    events: Mutex<Option<Sender<ProviderEvent>>>,
    writer: Mutex<Option<ChildStdin>>,
    child: Mutex<Option<Child>>,
    pid: i32,
    stderr_tail: Mutex<VecDeque<String>>,
    stats: Arc<Stats>,
    shutting_down: AtomicBool,
}

enum Pending {
    Initialize,
    Thread { resume: bool },
    TurnStart(RunId),
    Interrupt,
    /// A `turn/steer` of this run; a refusal comes back as a notice.
    Steer(RunId),
}

struct Active {
    run: RunId,
    turn_id: Option<String>,
    /// The thread's token total before this turn (known with the first usage update).
    usage_base: Option<(u64, u64)>,
    usage_now: (u64, u64),
    last_error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Text,
    Plan,
    Reasoning,
    Command,
    File,
    Tool,
    Collab,
}

struct ItemState {
    id: ItemId,
    class: Class,
    order: u64,
    saw_delta: bool,
    done: bool,
    /// The path and summary of a file change, for its approval request.
    file: Option<(String, String)>,
}

enum ReqKind {
    Command,
    File,
    Permissions(Value),
    Question(Vec<String>),
}

struct ServerReq {
    rpc_id: Value,
    kind: ReqKind,
}

struct State {
    next_id: i64,
    pending: HashMap<i64, Pending>,
    ready: bool,
    ended: bool,
    thread_id: Option<String>,
    resume_id: Option<String>,
    cwd: String,
    start_model: Option<String>,
    start_policy: (&'static str, &'static str),
    queued: Option<(RunId, String)>,
    active: Option<Active>,
    /// Turns we interrupted: their late notifications are dropped.
    stale: HashSet<String>,
    interrupted_runs: HashSet<RunId>,
    items: HashMap<String, ItemState>,
    item_order: u64,
    approvals: HashMap<RequestId, ServerReq>,
    total: (u64, u64),
    mode: RuntimeMode,
    model: Option<String>,
    effort: Option<String>,
}

fn text_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn cap(mut s: String) -> String {
    if s.len() > TEXT_CAP {
        let mut end = TEXT_CAP;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push_str("\n... (cut)");
    }
    s
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn emit(&self, ev: ProviderEvent) {
        if let Some(tx) = self.events.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = tx.send(ev);
        }
    }

    fn close_events(&self) {
        self.events.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    fn write(&self, v: &Value) -> Result<(), String> {
        let mut line = v.to_string();
        line.push('\n');
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let Some(w) = w.as_mut() else { return Err("Codex is no longer running.".to_string()) };
        w.write_all(line.as_bytes()).and_then(|_| w.flush()).map_err(|_| "Codex is no longer running.".to_string())
    }

    fn request(&self, st: &mut State, method: &str, params: Value, pending: Pending) -> Result<(), String> {
        let id = st.next_id;
        st.next_id += 1;
        st.pending.insert(id, pending);
        let sent = self.write(&json!({"id": id, "method": method, "params": params}));
        if sent.is_err() {
            st.pending.remove(&id);
        }
        sent
    }

    fn notify(&self, method: &str) {
        let _ = self.write(&json!({"method": method}));
    }

    fn respond_rpc(&self, id: &Value, result: Value) {
        let _ = self.write(&json!({"id": id, "result": result}));
    }

    fn respond_error(&self, id: &Value, code: i64, message: &str) {
        let _ = self.write(&json!({"id": id, "error": {"code": code, "message": message}}));
    }

    /// Ends the process group: SIGTERM, a short wait, SIGKILL.
    fn kill_group(&self) {
        self.writer.lock().unwrap_or_else(|e| e.into_inner()).take();
        // SAFETY: plain signals to the process group we created (pgid = pid).
        unsafe {
            libc::kill(-self.pid, libc::SIGTERM);
        }
        let end = Instant::now() + TERM_GRACE;
        loop {
            let done = match self.child.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                Some(c) => !matches!(c.try_wait(), Ok(None)),
                None => true,
            };
            if done || Instant::now() >= end {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: as above; a group member that ignored SIGTERM goes now.
        unsafe {
            libc::kill(-self.pid, libc::SIGKILL);
        }
        if let Some(c) = self.child.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    // -- turns ------------------------------------------------------------------------------

    fn start_turn(&self, st: &mut State, run: &RunId, text: &str) {
        let Some(thread) = st.thread_id.clone() else { return };
        let (approval, _, sandbox) = policy(st.mode);
        let mut params = json!({
            "threadId": thread,
            "input": [{"type": "text", "text": text}],
            "approvalPolicy": approval,
            "sandboxPolicy": sandbox,
        });
        if let Some(m) = &st.model {
            params["model"] = json!(m);
        }
        if let Some(e) = &st.effort {
            params["effort"] = json!(e);
        }
        if let Err(e) = self.request(st, "turn/start", params, Pending::TurnStart(run.clone())) {
            st.active = None;
            self.emit(ProviderEvent::RunFailed { run: run.clone(), message: e });
        }
    }

    /// The start failed (handshake, thread, resume): the session fails with the words (a turn
    /// that was waiting fails with it), then the session ends.
    fn fail_start(&self, st: &mut State, message: String, resume_rejected: bool) {
        st.queued = None;
        st.active = None;
        self.emit(ProviderEvent::SessionFailed { message, resume_rejected });
        self.end(st);
    }

    /// Marks the session ended and closes the event stream (the process is ended by the caller
    /// that owns the join handles, or by the reader on exit).
    fn end(&self, st: &mut State) {
        st.ended = true;
        st.ready = false;
        self.close_events();
        // A thread must not be left holding the process: end it from outside the lock.
        let pid = self.pid;
        // SAFETY: SIGTERM to the group we created; the reader loop reaps the process.
        unsafe {
            libc::kill(-pid, libc::SIGTERM);
        }
        self.writer.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    /// Whether a notification of this turn belongs to the run in progress.
    fn is_active_turn(st: &State, turn_id: &str) -> bool {
        !st.stale.contains(turn_id) && st.active.as_ref().is_some_and(|a| a.turn_id.as_deref() == Some(turn_id))
    }

    /// `turn/started` tells which turn is ours when the answer to `turn/start` has not.
    fn adopt(st: &mut State, turn_id: &str) {
        if st.stale.contains(turn_id) {
            return;
        }
        if let Some(a) = st.active.as_mut().filter(|a| a.turn_id.is_none() && !st.interrupted_runs.contains(&a.run)) {
            a.turn_id = Some(turn_id.to_string());
        }
    }

    fn turn_matches(&self, st: &mut State, params: &Value) -> bool {
        if let (Some(mine), Some(theirs)) = (&st.thread_id, text_of(params, "threadId")) {
            if mine != theirs {
                return false;
            }
        }
        match text_of(params, "turnId") {
            Some(t) => Shared::is_active_turn(st, t),
            None => st.active.is_some(),
        }
    }

    // -- incoming ---------------------------------------------------------------------------

    fn on_line(&self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        let Ok(msg) = serde_json::from_str::<Value>(line) else {
            self.stats.malformed_lines.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let Some(obj) = msg.as_object() else {
            self.stats.malformed_lines.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        match (obj.get("method").and_then(Value::as_str), obj.get("id")) {
            (Some(method), Some(id)) => self.on_server_request(id.clone(), method, params),
            (Some(method), None) => self.on_notification(method, &params),
            (None, Some(id)) if obj.contains_key("result") || obj.contains_key("error") => {
                let outcome = match obj.get("error") {
                    Some(e) => Err(text_of(e, "message").unwrap_or("Codex refused the request.").to_string()),
                    None => Ok(obj.get("result").cloned().unwrap_or(Value::Null)),
                };
                self.on_response(id, outcome)
            }
            _ => {
                self.stats.malformed_lines.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn on_response(&self, id: &Value, outcome: Result<Value, String>) {
        let Some(id) = id.as_i64() else { return };
        let mut st = self.lock();
        let Some(pending) = st.pending.remove(&id) else { return };
        match pending {
            Pending::Initialize => match outcome {
                Err(e) => self.fail_start(&mut st, format!("Codex did not accept the connection: {e}"), false),
                Ok(_) => {
                    self.notify("initialized");
                    let (approval, sandbox) = st.start_policy;
                    let mut params = json!({"cwd": st.cwd, "approvalPolicy": approval, "sandbox": sandbox});
                    if let Some(m) = &st.start_model {
                        params["model"] = json!(m);
                    }
                    let resume = st.resume_id.clone();
                    let sent = match &resume {
                        Some(thread) => {
                            params["threadId"] = json!(thread);
                            self.request(&mut st, "thread/resume", params, Pending::Thread { resume: true })
                        }
                        None => {
                            params["ephemeral"] = json!(false);
                            self.request(&mut st, "thread/start", params, Pending::Thread { resume: false })
                        }
                    };
                    if let Err(e) = sent {
                        self.fail_start(&mut st, e, false);
                    }
                }
            },
            Pending::Thread { resume } => match outcome {
                Err(e) if resume => self.fail_start(&mut st, format!("Codex could not continue the earlier conversation: {e}"), true),
                Err(e) => self.fail_start(&mut st, format!("Codex could not open a conversation: {e}"), false),
                Ok(result) => {
                    let Some(thread) = result.get("thread").and_then(|t| text_of(t, "id")).map(str::to_string) else {
                        return self.fail_start(&mut st, "Codex answered without a conversation id.".to_string(), false);
                    };
                    st.thread_id = Some(thread.clone());
                    st.ready = true;
                    self.emit(ProviderEvent::SessionStarted { session_id: thread });
                    if let Some((run, text)) = st.queued.take() {
                        self.start_turn(&mut st, &run, &text);
                    }
                }
            },
            Pending::TurnStart(run) => match outcome {
                Err(e) => {
                    if st.active.as_ref().is_some_and(|a| a.run == run) {
                        st.active = None;
                        self.emit(ProviderEvent::RunFailed { run, message: format!("Codex could not start the turn: {e}") });
                    }
                }
                Ok(result) => {
                    let turn = result.get("turn").and_then(|t| text_of(t, "id")).map(str::to_string);
                    let Some(turn) = turn else { return };
                    let thread = st.thread_id.clone().unwrap_or_default();
                    if st.interrupted_runs.remove(&run) {
                        // The person stopped this run before Codex told us its turn id.
                        st.stale.insert(turn.clone());
                        if st.active.as_ref().is_some_and(|a| a.run == run) {
                            st.active = None;
                        }
                        let _ = self.request(&mut st, "turn/interrupt", json!({"threadId": thread, "turnId": turn}), Pending::Interrupt);
                    } else if let Some(a) = st.active.as_mut().filter(|a| a.run == run) {
                        a.turn_id.get_or_insert(turn);
                    }
                }
            },
            Pending::Interrupt => {}
            Pending::Steer(run) => {
                if let Err(e) = outcome {
                    self.emit(ProviderEvent::Notice { run: Some(run), text: format!("Codex did not take the message you added: {e}") });
                }
            }
        }
    }

    fn on_notification(&self, method: &str, p: &Value) {
        let mut st = self.lock();
        if st.ended {
            return;
        }
        match method {
            "turn/started" => {
                let id = p.get("turn").and_then(|t| text_of(t, "id")).map(str::to_string);
                if let (Some(id), true) = (id, text_of(p, "threadId").is_none_or(|t| st.thread_id.as_deref() == Some(t))) {
                    Shared::adopt(&mut st, &id);
                }
            }
            "turn/completed" => self.on_turn_completed(&mut st, p),
            "item/started" | "item/completed" => {
                if !self.turn_matches(&mut st, p) {
                    return;
                }
                if let Some(item) = p.get("item") {
                    self.on_item(&mut st, item, method == "item/completed");
                }
            }
            "item/agentMessage/delta" => self.on_delta(&mut st, p, Class::Text, "delta"),
            "item/plan/delta" => self.on_delta(&mut st, p, Class::Plan, "delta"),
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => self.on_delta(&mut st, p, Class::Reasoning, "delta"),
            "item/reasoning/summaryPartAdded" => {
                if let Some(state) = text_of(p, "itemId").and_then(|i| st.items.get(i)) {
                    if state.saw_delta && self.turn_matches_quiet(&st, p) {
                        let (run, id) = (st.active.as_ref().map(|a| a.run.clone()), state.id.clone());
                        if let Some(run) = run {
                            self.emit(ProviderEvent::ItemDelta { run, item: id, text: "\n\n".to_string() });
                        }
                    }
                }
            }
            "item/commandExecution/outputDelta" => self.on_delta(&mut st, p, Class::Command, "delta"),
            "item/fileChange/outputDelta" => self.on_delta(&mut st, p, Class::File, "delta"),
            "thread/tokenUsage/updated" => {
                if text_of(p, "threadId").is_some_and(|t| st.thread_id.as_deref() != Some(t)) || !self.turn_matches(&mut st, p) {
                    return;
                }
                let usage = p.get("tokenUsage").cloned().unwrap_or(Value::Null);
                let get = |which: &str, field: &str| usage.get(which).and_then(|u| u.get(field)).and_then(Value::as_u64).unwrap_or(0);
                let total = (get("total", "inputTokens"), get("total", "outputTokens"));
                let last = (get("last", "inputTokens"), get("last", "outputTokens"));
                st.total = total;
                if let Some(a) = st.active.as_mut() {
                    a.usage_base.get_or_insert((total.0.saturating_sub(last.0), total.1.saturating_sub(last.1)));
                    a.usage_now = total;
                }
            }
            "error" => {
                if p.get("willRetry").and_then(Value::as_bool) == Some(false) && self.turn_matches(&mut st, p) {
                    let message = p.get("error").and_then(|e| text_of(e, "message")).map(str::to_string);
                    if let Some(a) = st.active.as_mut() {
                        a.last_error = message;
                    }
                }
            }
            m if m.starts_with("thread/") || m.starts_with("mcpServer/") || m.starts_with("account/") || m.starts_with("item/autoApprovalReview/") || m.starts_with("turn/") => {}
            "serverRequest/resolved" => {
                // Codex settled a request itself (an interrupt): forget it.
                let gone = format!("codex-{}", p.get("requestId").map(rpc_key).unwrap_or_default());
                st.approvals.remove(&gone);
            }
            "warning" | "guardianWarning" | "configWarning" | "item/mcpToolCall/progress" | "item/fileChange/patchUpdated" | "item/commandExecution/terminalInteraction" | "autoApprovalReview/strictReviewRequired" | "windows/worldWritableWarning" => {}
            _ => {
                self.stats.unknown_notifications.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn turn_matches_quiet(&self, st: &State, p: &Value) -> bool {
        match (&st.active, text_of(p, "turnId")) {
            (Some(a), Some(t)) => a.turn_id.as_deref() == Some(t),
            (Some(_), None) => true,
            _ => false,
        }
    }

    fn on_turn_completed(&self, st: &mut State, p: &Value) {
        let turn = p.get("turn").cloned().unwrap_or(Value::Null);
        let Some(id) = text_of(&turn, "id").map(str::to_string) else { return };
        if st.stale.remove(&id) {
            return;
        }
        if text_of(p, "threadId").is_some_and(|t| st.thread_id.as_deref() != Some(t)) {
            return;
        }
        if !st.active.as_ref().is_some_and(|a| a.turn_id.as_deref().is_none_or(|t| t == id)) {
            return;
        }
        let status = text_of(&turn, "status").unwrap_or("");
        if status == "inProgress" {
            return;
        }
        let Some(active) = st.active.take() else { return };
        let ok = status == "completed";
        self.close_items(st, &active.run, if ok { ItemStatus::Completed } else { ItemStatus::Failed });
        st.items.clear();
        let run = active.run;
        if ok {
            let base = active.usage_base.unwrap_or(active.usage_now);
            let usage = Usage::tokens(active.usage_now.0.saturating_sub(base.0), active.usage_now.1.saturating_sub(base.1));
            self.emit(ProviderEvent::RunCompleted { run, usage });
        } else if status == "interrupted" {
            // Codex (or the person, from another window) stopped the turn: not a failure.
            self.emit(ProviderEvent::RunInterrupted { run });
        } else {
            let from_turn = turn.get("error").and_then(|e| text_of(e, "message")).map(str::to_string);
            let message = from_turn.or(active.last_error).unwrap_or_else(|| if status == "interrupted" { "Codex stopped before the turn was done.".to_string() } else { "Codex could not finish the turn.".to_string() });
            self.emit(ProviderEvent::RunFailed { run, message });
        }
    }

    fn close_items(&self, st: &mut State, run: &RunId, status: ItemStatus) {
        let mut open: Vec<&ItemState> = st.items.values().filter(|i| !i.done).collect();
        open.sort_by_key(|i| i.order);
        for i in open {
            self.emit(ProviderEvent::ItemCompleted { run: run.clone(), item: i.id.clone(), status, output: None });
        }
    }

    fn new_item(&self, st: &mut State, codex_id: &str, class: Class, kind: ItemKind, file: Option<(String, String)>) -> Option<ItemId> {
        let run = st.active.as_ref()?.run.clone();
        let id = format!("{run}:{codex_id}");
        st.item_order += 1;
        st.items.insert(codex_id.to_string(), ItemState { id: id.clone(), class, order: st.item_order, saw_delta: false, done: false, file });
        self.emit(ProviderEvent::ItemStarted { run, item: id.clone(), parent: None, kind });
        Some(id)
    }

    fn on_item(&self, st: &mut State, item: &Value, completed: bool) {
        let Some(codex_id) = text_of(item, "id") else { return };
        let ty = text_of(item, "type").unwrap_or("");
        let Some((class, kind, file)) = classify(item) else {
            if !matches!(ty, "userMessage" | "hookPrompt" | "functionCallOutput" | "imageView" | "sleep" | "enteredReviewMode" | "exitedReviewMode" | "contextCompaction" | "subAgentActivity" | "imageGeneration") {
                self.stats.unknown_items.fetch_add(1, Ordering::Relaxed);
            }
            return;
        };
        if !st.items.contains_key(codex_id) {
            self.new_item(st, codex_id, class, kind, file);
        }
        if !completed {
            return;
        }
        let Some(run) = st.active.as_ref().map(|a| a.run.clone()) else { return };
        let Some(state) = st.items.get_mut(codex_id) else { return };
        if state.done {
            return;
        }
        state.done = true;
        let id = state.id.clone();
        if !state.saw_delta {
            // Nothing streamed: the whole text arrives now.
            let full = match class {
                Class::Text | Class::Plan => text_of(item, "text").map(str::to_string),
                Class::Reasoning => {
                    let parts = |k: &str| item.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n\n")).unwrap_or_default();
                    let s = parts("summary");
                    Some(if s.is_empty() { parts("content") } else { s })
                }
                _ => None,
            };
            if let Some(t) = full.filter(|t| !t.is_empty()) {
                self.emit(ProviderEvent::ItemDelta { run: run.clone(), item: id.clone(), text: t });
            }
        }
        let failed = matches!(text_of(item, "status"), Some("failed" | "declined"));
        let status = if failed { ItemStatus::Failed } else { ItemStatus::Completed };
        self.emit(ProviderEvent::ItemCompleted { run, item: id, status, output: item_output(item, class) });
    }

    fn on_delta(&self, st: &mut State, p: &Value, class: Class, field: &str) {
        let Some(codex_id) = text_of(p, "itemId") else { return };
        let Some(delta) = text_of(p, field) else { return };
        if !self.turn_matches(st, p) {
            return;
        }
        if !st.items.contains_key(codex_id) {
            let kind = match class {
                Class::Text => ItemKind::AssistantText,
                Class::Plan => ItemKind::Plan { text: String::new() },
                Class::Reasoning => ItemKind::Reasoning,
                Class::Command => ItemKind::ToolCall { name: "shell".into(), input: String::new() },
                _ => return,
            };
            self.new_item(st, codex_id, class, kind, None);
        }
        let Some(run) = st.active.as_ref().map(|a| a.run.clone()) else { return };
        if let Some(state) = st.items.get_mut(codex_id) {
            if state.done || state.class != class {
                return;
            }
            state.saw_delta = true;
            self.emit(ProviderEvent::ItemDelta { run, item: state.id.clone(), text: delta.to_string() });
        }
    }

    fn on_server_request(&self, id: Value, method: &str, p: Value) {
        let mut st = self.lock();
        if st.ended {
            return;
        }
        let known = matches!(method, "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" | "item/permissions/requestApproval" | "item/tool/requestUserInput" | "mcpServer/elicitation/request");
        if !known {
            self.stats.unknown_requests.fetch_add(1, Ordering::Relaxed);
            return self.respond_error(&id, -32601, "This client does not handle that request.");
        }
        // A sub-agent's own thread asks through the same connection: its request belongs to the
        // run in progress. A request of a turn we stopped has nobody to answer it: say no.
        let ours = st.thread_id.as_deref().is_none_or(|t| text_of(&p, "threadId").is_none_or(|x| x == t));
        let ok = if ours { self.turn_matches(&mut st, &p) } else { st.active.is_some() };
        if !ok {
            return self.refuse(&id, method);
        }
        let Some(run) = st.active.as_ref().map(|a| a.run.clone()) else { return self.refuse(&id, method) };
        let request_id = format!("codex-{}", rpc_key(&id));
        let (kind, request) = match method {
            "item/commandExecution/requestApproval" => {
                let command = text_of(&p, "command").or_else(|| text_of(&p, "reason")).unwrap_or("a command").to_string();
                (ReqKind::Command, RuntimeRequestKind::CommandApproval { command })
            }
            "item/fileChange/requestApproval" => {
                let known = text_of(&p, "itemId").and_then(|i| st.items.get(i)).and_then(|i| i.file.clone());
                let (path, summary) = known.unwrap_or_else(|| (text_of(&p, "grantRoot").unwrap_or("").to_string(), String::new()));
                let summary = match text_of(&p, "reason") {
                    Some(r) if !r.is_empty() => r.to_string(),
                    _ => summary,
                };
                (ReqKind::File, RuntimeRequestKind::FileChangeApproval { path, summary })
            }
            "item/permissions/requestApproval" => {
                let wanted = p.get("permissions").cloned().unwrap_or_else(|| json!({}));
                let reason = text_of(&p, "reason").unwrap_or("more access");
                (ReqKind::Permissions(wanted.clone()), RuntimeRequestKind::Permission { what: format!("{reason} ({})", describe_permissions(&wanted)) })
            }
            "item/tool/requestUserInput" => {
                let list = p.get("questions").and_then(Value::as_array).cloned().unwrap_or_default();
                let questions: Vec<Question> = list
                    .iter()
                    .enumerate()
                    .map(|(i, q)| Question {
                        id: text_of(q, "id").map(str::to_string).unwrap_or_else(|| format!("q{}", i + 1)),
                        header: text_of(q, "header").unwrap_or("").to_string(),
                        question: text_of(q, "question").unwrap_or("").to_string(),
                        options: q.get("options").and_then(Value::as_array).map(|o| o.iter().filter_map(|x| Some(QuestionOption { label: text_of(x, "label")?.to_string(), description: text_of(x, "description").unwrap_or("").to_string() })).collect()).unwrap_or_default(),
                        multi_select: false,
                    })
                    .collect();
                (ReqKind::Question(questions.iter().map(|q| q.id.clone()).collect()), RuntimeRequestKind::UserQuestion { questions })
            }
            _ => return self.refuse(&id, method),
        };
        st.approvals.insert(request_id.clone(), ServerReq { rpc_id: id, kind });
        self.emit(ProviderEvent::RequestOpened { run, request_id, request });
    }

    /// Answers a server request nobody will decide.
    fn refuse(&self, id: &Value, method: &str) {
        match method {
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => self.respond_rpc(id, json!({"decision": "cancel"})),
            "item/permissions/requestApproval" => self.respond_rpc(id, json!({"permissions": {}})),
            "item/tool/requestUserInput" => self.respond_rpc(id, json!({"answers": {}})),
            "mcpServer/elicitation/request" => self.respond_rpc(id, json!({"action": "cancel"})),
            _ => self.respond_error(id, -32601, "This client does not handle that request."),
        }
    }
}

fn rpc_key(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn describe_permissions(p: &Value) -> String {
    let mut parts = Vec::new();
    let paths = |k: &str| p.get("fileSystem").and_then(|f| f.get(k)).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default();
    let (read, write) = (paths("read"), paths("write"));
    if !read.is_empty() {
        parts.push(format!("read {read}"));
    }
    if !write.is_empty() {
        parts.push(format!("write {write}"));
    }
    if p.get("network").and_then(|n| n.get("enabled")).and_then(Value::as_bool) == Some(true) {
        parts.push("network".to_string());
    }
    if parts.is_empty() {
        "extra permissions".to_string()
    } else {
        parts.join("; ")
    }
}

/// The class, the kind and (for file changes) the path and summary of a thread item, or None
/// for an item that is not shown.
fn classify(item: &Value) -> Option<(Class, ItemKind, Option<(String, String)>)> {
    let ty = text_of(item, "type")?;
    Some(match ty {
        "agentMessage" => (Class::Text, ItemKind::AssistantText, None),
        "plan" => (Class::Plan, ItemKind::Plan { text: String::new() }, None),
        "reasoning" => (Class::Reasoning, ItemKind::Reasoning, None),
        "commandExecution" => (Class::Command, ItemKind::ToolCall { name: "shell".into(), input: text_of(item, "command").unwrap_or("").to_string() }, None),
        "fileChange" => {
            let changes = item.get("changes").and_then(Value::as_array).cloned().unwrap_or_default();
            let (path, summary) = describe_changes(&changes);
            (Class::File, ItemKind::FileChange { path: path.clone(), summary: summary.clone() }, Some((path, summary)))
        }
        "mcpToolCall" => (Class::Tool, ItemKind::ToolCall { name: format!("{}.{}", text_of(item, "server").unwrap_or("mcp"), text_of(item, "tool").unwrap_or("tool")), input: item.get("arguments").map(Value::to_string).unwrap_or_default() }, None),
        "dynamicToolCall" => (Class::Tool, ItemKind::ToolCall { name: text_of(item, "tool").unwrap_or("tool").to_string(), input: item.get("arguments").map(Value::to_string).unwrap_or_default() }, None),
        "webSearch" => (Class::Tool, ItemKind::ToolCall { name: "web_search".into(), input: text_of(item, "query").unwrap_or("").to_string() }, None),
        "collabAgentToolCall" => (Class::Collab, ItemKind::Subagent { name: text_of(item, "tool").unwrap_or("agent").to_string() }, None),
        _ => return None,
    })
}

/// The first path and a readable summary (kind, path and diff of each change).
fn describe_changes(changes: &[Value]) -> (String, String) {
    let first = changes.first().and_then(|c| text_of(c, "path")).unwrap_or("").to_string();
    let path = if changes.len() > 1 { format!("{first} (+{} more)", changes.len() - 1) } else { first };
    let mut summary = String::new();
    for c in changes {
        let kind = match c.get("kind").and_then(|k| text_of(k, "type")) {
            Some("add") => "add",
            Some("delete") => "delete",
            _ => "update",
        };
        if !summary.is_empty() {
            summary.push('\n');
        }
        summary.push_str(&format!("{kind} {}", text_of(c, "path").unwrap_or("")));
        if let Some(to) = c.get("kind").and_then(|k| text_of(k, "move_path")) {
            summary.push_str(&format!(" -> {to}"));
        }
        if let Some(d) = text_of(c, "diff").filter(|d| !d.is_empty()) {
            summary.push('\n');
            summary.push_str(d);
        }
    }
    (path, cap(summary))
}

fn item_output(item: &Value, class: Class) -> Option<String> {
    match class {
        Class::Command => text_of(item, "aggregatedOutput").filter(|s| !s.is_empty()).map(|s| cap(s.to_string())),
        Class::Tool => {
            if let Some(e) = item.get("error").and_then(|e| text_of(e, "message")) {
                return Some(e.to_string());
            }
            let texts = |v: Option<&Value>| v.and_then(Value::as_array).map(|a| a.iter().filter_map(|c| text_of(c, "text")).collect::<Vec<_>>().join("\n")).filter(|s| !s.is_empty());
            texts(item.get("result").and_then(|r| r.get("content"))).or_else(|| texts(item.get("contentItems"))).map(cap)
        }
        _ => None,
    }
}

fn reader_loop(shared: Arc<Shared>, stdout: impl Read) {
    let mut r = BufReader::new(stdout);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match r.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => shared.on_line(&String::from_utf8_lossy(&buf)),
        }
    }
    // The process closed its output. Learn how it ended, then fail what was in flight.
    let end = Instant::now() + Duration::from_secs(1);
    let mut code = None;
    loop {
        let status = shared.child.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|c| c.try_wait().ok().flatten());
        if let Some(s) = status {
            code = Some(s);
            break;
        }
        if Instant::now() >= end {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(30));
    let mut st = shared.lock();
    let quiet = shared.shutting_down.load(Ordering::SeqCst) || st.ended;
    if !quiet {
        st.active = None;
        st.queued = None;
        let tail: Vec<String> = shared.stderr_tail.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().take(3).rev().cloned().collect();
        let mut message = match code.and_then(|c| c.code()) {
            Some(c) => format!("Codex stopped unexpectedly (exit code {c})."),
            None => "Codex stopped unexpectedly.".to_string(),
        };
        if !tail.is_empty() {
            message.push_str(&format!(" It said: {}", tail.join(" / ")));
        }
        shared.emit(ProviderEvent::SessionFailed { message, resume_rejected: false });
    }
    st.ended = true;
    st.ready = false;
    st.pending.clear();
    st.approvals.clear();
    shared.close_events();
}

fn stderr_loop(shared: Arc<Shared>, stderr: impl Read) {
    for line in BufReader::new(stderr).split(b'\n') {
        let Ok(line) = line else { break };
        let mut s = String::from_utf8_lossy(&line).trim().to_string();
        if s.is_empty() {
            continue;
        }
        s.truncate(s.char_indices().nth(300).map(|(i, _)| i).unwrap_or(s.len()));
        let mut tail = shared.stderr_tail.lock().unwrap_or_else(|e| e.into_inner());
        if tail.len() >= 20 {
            tail.pop_front();
        }
        tail.push_back(s);
    }
}

// ---- the session -----------------------------------------------------------------------------

pub struct CodexSession {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
    closed: bool,
}

impl ProviderSession for CodexSession {
    fn send_turn(&mut self, run: &RunId, text: &str) -> Result<(), String> {
        let sh = &self.shared;
        let mut st = sh.lock();
        if st.ended {
            return Err("The Codex session has ended.".to_string());
        }
        if st.active.is_some() {
            return Err("A turn is already running in this conversation.".to_string());
        }
        st.active = Some(Active { run: run.clone(), turn_id: None, usage_base: None, usage_now: st.total, last_error: None });
        st.items.clear();
        if st.ready {
            sh.start_turn(&mut st, run, text);
        } else {
            st.queued = Some((run.clone(), text.to_string()));
        }
        Ok(())
    }

    /// Sends `turn/steer` and returns; Codex's refusal arrives later as a notice.
    fn steer(&mut self, text: &str) -> Result<(), String> {
        let sh = &self.shared;
        let mut st = sh.lock();
        let (Some(run), Some(turn)) = (st.active.as_ref().map(|a| a.run.clone()), st.active.as_ref().and_then(|a| a.turn_id.clone())) else {
            return Err("There is no turn in progress to add this to.".to_string());
        };
        let Some(thread) = st.thread_id.clone() else { return Err("There is no turn in progress to add this to.".to_string()) };
        let params = json!({"threadId": thread, "expectedTurnId": turn, "input": [{"type": "text", "text": text}]});
        sh.request(&mut st, "turn/steer", params, Pending::Steer(run))
    }

    fn interrupt(&mut self) {
        let sh = &self.shared;
        let mut st = sh.lock();
        let Some(active) = st.active.take() else { return };
        // Whatever waits for an answer is cancelled; the run's late events are dropped.
        let waiting: Vec<(RequestId, ServerReq)> = st.approvals.drain().collect();
        for (_, r) in waiting {
            match r.kind {
                ReqKind::Command | ReqKind::File => sh.respond_rpc(&r.rpc_id, json!({"decision": "cancel"})),
                ReqKind::Permissions(_) => sh.respond_rpc(&r.rpc_id, json!({"permissions": {}})),
                ReqKind::Question(_) => sh.respond_rpc(&r.rpc_id, json!({"answers": {}})),
            }
        }
        st.items.clear();
        st.queued = None;
        match (active.turn_id, st.thread_id.clone()) {
            (Some(turn), Some(thread)) => {
                st.stale.insert(turn.clone());
                let _ = sh.request(&mut st, "turn/interrupt", json!({"threadId": thread, "turnId": turn}), Pending::Interrupt);
            }
            // Codex has not told us the turn id yet: interrupt when it does.
            _ => {
                st.interrupted_runs.insert(active.run);
            }
        }
    }

    fn respond(&mut self, request_id: &RequestId, response: &RequestResponse) {
        let sh = &self.shared;
        let mut st = sh.lock();
        let Some(req) = st.approvals.remove(request_id) else { return };
        let decision = match response {
            RequestResponse::Decision { decision: Decision::Accept } => Some("accept"),
            RequestResponse::Decision { decision: Decision::AcceptForSession } => Some("acceptForSession"),
            RequestResponse::Decision { decision: Decision::Decline } => Some("decline"),
            RequestResponse::Decision { decision: Decision::Cancel } => Some("cancel"),
            RequestResponse::Answers { .. } => None,
        };
        let result = match (&req.kind, response) {
            (ReqKind::Command | ReqKind::File, _) => json!({"decision": decision.unwrap_or("decline")}),
            (ReqKind::Permissions(wanted), _) => match decision {
                Some("accept") => json!({"permissions": wanted, "scope": "turn"}),
                Some("acceptForSession") => json!({"permissions": wanted, "scope": "session"}),
                _ => json!({"permissions": {}}),
            },
            (ReqKind::Question(ids), RequestResponse::Answers { answers }) => {
                let map: serde_json::Map<String, Value> = ids.iter().map(|id| (id.clone(), json!({"answers": answers.get(id).cloned().unwrap_or_default()}))).collect();
                json!({"answers": map})
            }
            (ReqKind::Question(_), _) => json!({"answers": {}}),
        };
        sh.respond_rpc(&req.rpc_id, result);
    }

    fn set_model(&mut self, model: Option<&str>, effort: Option<&str>) {
        let mut st = self.shared.lock();
        st.model = model.map(str::to_string);
        st.effort = effort.map(str::to_string);
    }

    fn set_mode(&mut self, mode: RuntimeMode) {
        self.shared.lock().mode = mode;
    }

    fn shutdown(&mut self) {
        if std::mem::replace(&mut self.closed, true) {
            return;
        }
        let sh = &self.shared;
        sh.shutting_down.store(true, Ordering::SeqCst);
        {
            let mut st = sh.lock();
            st.ended = true;
            st.pending.clear();
            st.approvals.clear();
        }
        sh.close_events();
        sh.kill_group();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for CodexSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}
