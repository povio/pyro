//! What the Swift shell sees of agent threads (UniFFI): `Threads`, backed by one
//! [`Orchestrator`] in the Studio data folder. House style as in `boards_ffi`: records cross as
//! JSON text (shapes of `threads::model`), errors are plain-words sentences in
//! [`ThreadsFfiError`], and every stream is a callback interface plus a handle to stop it.
//!
//! Threading:
//! - Every method returns quickly (a lock and a channel send), except `create` (asks the
//!   workspace manager, a local read) and `turn_diff` (runs `git diff`): call those two off the
//!   main thread. `send` returns at once; the agent's work is on its own threads.
//! - Listeners (`ThreadListener`, `ThreadListListener`) are called on a thread of this library,
//!   never on the main thread and never with a lock held, one batch at a time per subscription.
//!   Hop to the main actor before touching views. Calling `Threads` from inside a callback is
//!   fine.
//! - Text deltas are coalesced: a subscription delivers at most one batch per ~16 ms, and
//!   consecutive `item_delta` events of one item inside a batch arrive merged into one (its
//!   `seq` is the last merged one's).
//! - All methods are safe to call from several threads.
//!
//! Test hook: with `PYRO_STUDIO_FAKE_THREADS=<scenario json path>` in the environment when
//! `Threads` is made, the scripted fake provider (`threads::fake`) is registered under every
//! provider name and the real adapters are not registered at all: no real CLI can start.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::assistant::provider::find_program;
use crate::assistant::AssistantCore;
use crate::assistant_ffi::Assistant;
use crate::threads::decide::provider_name;
use crate::threads::fake::FakeProvider;
use crate::threads::providers::{antigravity::AntigravityFactory, claude::ClaudeFactory, codex::CodexFactory};
use crate::threads::{Command, Decision, Envelope, Event, Factory, McpBridge, Options, Orchestrator, Refusal, RequestResponse, RuntimeMode, ShellChange, ShellEvent, Stored, ThreadSummary};
use crate::workspace::Manager;
use crate::workspace_ffi::Workspaces;

/// The text of a failure, in words for a person.
#[derive(Debug, uniffi::Error)]
pub enum ThreadsFfiError {
    Failed { message: String },
}

impl std::fmt::Display for ThreadsFfiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ThreadsFfiError::Failed { message } => f.write_str(message),
        }
    }
}

impl std::error::Error for ThreadsFfiError {}

fn failed(message: impl ToString) -> ThreadsFfiError {
    ThreadsFfiError::Failed { message: message.to_string() }
}

impl From<Refusal> for ThreadsFfiError {
    fn from(r: Refusal) -> Self {
        ThreadsFfiError::Failed { message: r.message }
    }
}

fn js(v: &impl serde::Serialize) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

/// Events of one thread, in batches. Called off the main thread.
#[uniffi::export(with_foreign)]
pub trait ThreadListener: Send + Sync {
    /// `batch_json`: `{"thread": id, "snapshot": <projection>|null, "events": [<stored event>], "last_seq": n}`.
    /// `snapshot` is set in the first batch when the subscriber had nothing (or was ahead of
    /// the log); otherwise the first batch holds exactly the events after the sequence given.
    /// After the thread is deleted the last batch carries a `thread_deleted` event and no more follow.
    fn thread_events(&self, thread: String, batch_json: String);
}

/// The thread list, in batches. Called off the main thread.
#[uniffi::export(with_foreign)]
pub trait ThreadListListener: Send + Sync {
    /// `batch_json`: `{"snapshot": [<summary>]|null, "changes": [{"type":"upsert","thread":<summary>} | {"type":"removed","id":".."}], "shell_seq": n}`.
    /// The first batch has the whole list in `snapshot`.
    fn list_changed(&self, batch_json: String);
}

/// Stops delivery. Dropping the last reference stops it too: keep the handle as long as the
/// screen listens.
#[derive(uniffi::Object)]
pub struct ThreadsSubscription {
    gate: Arc<Gate>,
}

#[uniffi::export]
impl ThreadsSubscription {
    /// No callback starts after this returns; one already running finishes first (unless it is
    /// the caller, from inside the callback).
    pub fn cancel(&self) {
        self.gate.cancel();
    }
}

impl Drop for ThreadsSubscription {
    fn drop(&mut self) {
        self.gate.cancel();
    }
}

/// Lets a subscription's dispatcher know it was cancelled, and lets `cancel` wait for the
/// callback in flight.
struct Gate {
    cancelled: AtomicBool,
    delivering: Mutex<()>,
    dispatcher: Mutex<Option<std::thread::ThreadId>>,
}

impl Gate {
    fn new() -> Arc<Gate> {
        Arc::new(Gate { cancelled: AtomicBool::new(false), delivering: Mutex::new(()), dispatcher: Mutex::new(None) })
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let from_callback = *self.dispatcher.lock().unwrap_or_else(|e| e.into_inner()) == Some(std::thread::current().id());
        if !from_callback {
            drop(self.delivering.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Runs `deliver` unless cancelled. Never holds the gate across anything but the callback.
    fn deliver(&self, deliver: impl FnOnce()) {
        let _in_flight = self.delivering.lock().unwrap_or_else(|e| e.into_inner());
        if !self.is_cancelled() {
            deliver();
        }
    }
}

/// One new batch at most every this long.
const WINDOW: Duration = Duration::from_millis(16);
/// How often an idle dispatcher looks at its cancel flag.
const POLL: Duration = Duration::from_millis(100);

static IDS: AtomicU64 = AtomicU64::new(1);

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn fresh_id(prefix: &str) -> String {
    format!("{prefix}-{:x}-{:x}", now_ms(), IDS.fetch_add(1, Ordering::SeqCst))
}

/// Agent threads: every provider, one list, one stream per open thread.
#[derive(uniffi::Object)]
pub struct Threads {
    orch: Arc<Orchestrator>,
    manager: Arc<Manager>,
    fake: bool,
    claude: Option<PathBuf>,
    codex: Option<PathBuf>,
    agy: Option<PathBuf>,
}

fn default_agy() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/bin/agy")).filter(|p| p.exists()).or_else(|| find_program("agy", None))
}

impl Threads {
    /// The Rust constructor (tests, and `new`). `core`: the assistant's core, whose action bus the
    /// sessions reach through `studio-mcp` (None: no tools for the agent). `fake`: register this
    /// provider under every name and no real one.
    pub fn from_parts(manager: Arc<Manager>, core: Option<Arc<AssistantCore>>, fake: Option<FakeProvider>) -> Result<Arc<Threads>, ThreadsFfiError> {
        let data = manager.data_dir().to_path_buf();
        let mut opts = Options::new(&data);
        if let Some(core) = &core {
            // Opens the tool socket the way the first ask of the old assistant does.
            match core.mcp_bridge() {
                Ok((binary, socket)) => opts.mcp_bridge = Some(McpBridge { binary, socket }),
                Err(e) => eprintln!("threads: no tools for the agent: {e:?}"),
            }
        }
        let claude = find_program("claude", None);
        let codex = find_program("codex", None);
        let agy = default_agy();
        let mut factories: Vec<(String, Factory)> = Vec::new();
        match &fake {
            Some(f) => {
                for name in ["claude_code", "codex", "antigravity"] {
                    factories.push((name.to_string(), Arc::new(f.clone()) as Factory));
                }
            }
            None => {
                let mcp_dir = data.join("threads").join("mcp");
                factories.push(("claude_code".into(), Arc::new(ClaudeFactory::new(claude.clone().unwrap_or_else(|| PathBuf::from("claude")), mcp_dir))));
                factories.push(("codex".into(), Arc::new(CodexFactory::new().program(codex.clone().map(PathBuf::into_os_string).unwrap_or_else(|| "codex".into())))));
                factories.push(("antigravity".into(), Arc::new(match &agy {
                    Some(p) => AntigravityFactory::new().with_program(p.clone().into_os_string(), vec!["acp".into()]),
                    None => AntigravityFactory::new(),
                })));
            }
        }
        let orch = Arc::new(Orchestrator::open(opts, factories)?);
        if let Some(core) = &core {
            // The agent's tools default to the thread's own workspace.
            let weak: Weak<Orchestrator> = Arc::downgrade(&orch);
            core.bus().chain_defaults(Arc::new(move |thread| {
                let p = weak.upgrade()?.projection(thread)?;
                let (project, workspace) = split_workspace(&p.workspace)?;
                Some((project.to_string(), workspace.to_string()))
            }));
        }
        Ok(Arc::new(Threads { orch, manager, fake: fake.is_some(), claude, codex, agy }))
    }

    pub fn orchestrator(&self) -> &Arc<Orchestrator> {
        &self.orch
    }

    fn send_cmd(&self, thread: &str, command: Command) -> Result<u64, ThreadsFfiError> {
        Ok(self.orch.dispatch(Envelope::new(fresh_id("cmd"), thread, command))?)
    }

    fn exists(&self, thread: &str) -> Result<crate::threads::ThreadProjection, ThreadsFfiError> {
        self.orch.projection(thread).ok_or_else(|| failed("This thread does not exist."))
    }
}

/// `"<project>/<workspace>"`, as a thread keeps its workspace.
pub fn workspace_key(project: &str, workspace: &str) -> String {
    format!("{project}/{workspace}")
}

fn split_workspace(key: &str) -> Option<(&str, &str)> {
    key.split_once('/')
}

fn parse_mode(s: &str) -> Result<RuntimeMode, ThreadsFfiError> {
    serde_json::from_value(Value::String(s.to_string())).map_err(|_| failed(format!("\"{s}\" is not a mode. Use approval_required, auto_accept_edits, auto or full_access.")))
}

fn parse_decision(s: &str) -> Result<Decision, ThreadsFfiError> {
    serde_json::from_value(Value::String(s.to_string())).map_err(|_| failed(format!("\"{s}\" is not a decision. Use accept, accept_for_session, decline or cancel.")))
}

fn summary_json(s: &ThreadSummary) -> Value {
    let mut v = serde_json::to_value(s).unwrap_or(Value::Null);
    if let (Some(obj), Some((project, workspace))) = (v.as_object_mut(), split_workspace(&s.workspace)) {
        obj.insert("project".into(), json!(project));
        obj.insert("workspace_name".into(), json!(workspace));
    }
    v
}

fn model(id: Option<&str>, name: &str, note: &str) -> Value {
    json!({"id": id, "name": name, "note": note})
}

/// The fake provider named by `PYRO_STUDIO_FAKE_THREADS` (a scenario JSON file), if the variable is set.
pub fn fake_from_env() -> Result<Option<FakeProvider>, ThreadsFfiError> {
    let Some(path) = std::env::var_os("PYRO_STUDIO_FAKE_THREADS").filter(|v| !v.is_empty()) else { return Ok(None) };
    let text = std::fs::read_to_string(&path).map_err(|e| failed(format!("Could not read the fake scenario {}: {e}", Path::new(&path).display())))?;
    Ok(Some(FakeProvider::from_json(&text).map_err(failed)?))
}

#[uniffi::export]
impl Threads {
    /// `workspaces`: the app's `Workspaces` (the data folder and the workspace folders come from
    /// it). `assistant`: its action bus is what every session's tools reach (the thread is the
    /// actor, and `project`/`workspace` default to the thread's own). See the module note for
    /// `PYRO_STUDIO_FAKE_THREADS`.
    #[uniffi::constructor]
    pub fn new(workspaces: Arc<Workspaces>, assistant: Arc<Assistant>) -> Result<Arc<Threads>, ThreadsFfiError> {
        let fake = fake_from_env()?;
        Threads::from_parts(workspaces.manager(), Some(assistant.core_for_boards()), fake)
    }

    // ───────────────────────────── providers ─────────────────────────────

    /// True when this object runs the scripted fake provider (`PYRO_STUDIO_FAKE_THREADS` was set
    /// when it was made) and so can reach no real agent. A UI test asks this first and stops if
    /// it is false.
    pub fn using_fake(&self) -> bool {
        self.fake
    }

    /// The agents a thread can talk to, JSON `[{id, name, installed, path, models, efforts, modes}]`.
    /// `installed` only looks for the program (no process runs). `models`: `[{id, name, note}]`,
    /// `id: null` is the agent's own default. The lists are fixed until an agent reports its own (then that list, from memory or the cache file, is returned and the list stream sends `{"type":"providers_changed"}` in `changes`).
    /// `efforts` are values for `set_effort` (empty: the agent has no such setting); `modes`
    /// are the runtime modes that agent honours.
    pub fn providers(&self) -> String {
        let all_modes = ["approval_required", "auto_accept_edits", "auto", "full_access"];
        let entry = |id: &str, path: &Option<PathBuf>, models: Vec<Value>, efforts: Vec<&str>, modes: &[&str]| {
            json!({
                "id": id,
                "name": provider_name(id),
                "installed": self.fake || path.is_some(),
                "path": path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                "models": models,
                "efforts": efforts,
                "modes": modes,
            })
        };
        // What a provider reported about its models (this run or an earlier one) replaces the fixed list.
        let reported = |id: &str, fixed: Vec<Value>| -> Vec<Value> {
            match self.orch.provider_models(id) {
                Some(m) if !m.models.is_empty() => std::iter::once(model(None, "Default", "The model the agent picks"))
                    .chain(m.models.iter().map(|o| model(Some(&o.id), &o.name, if m.current.as_deref() == Some(o.id.as_str()) { "In use" } else { "" })))
                    .collect(),
                _ => fixed,
            }
        };
        let list = vec![
            entry(
                "claude_code",
                &self.claude,
                reported("claude_code", vec![model(None, "Default", "The model Claude Code picks"), model(Some("opus"), "Opus", "Most capable"), model(Some("sonnet"), "Sonnet", "Balanced"), model(Some("haiku"), "Haiku", "Fastest")]),
                vec!["low", "medium", "high"],
                &all_modes,
            ),
            entry(
                "codex",
                &self.codex,
                reported("codex", vec![model(None, "Default", "The model Codex picks"), model(Some("gpt-5-codex"), "GPT-5 Codex", "Tuned for coding"), model(Some("gpt-5"), "GPT-5", "General")]),
                vec!["minimal", "low", "medium", "high"],
                &all_modes,
            ),
            entry("antigravity", &self.agy, reported("antigravity", vec![model(None, "Default", "The model Antigravity picks")]), vec![], &["approval_required", "auto"]),
        ];
        js(&list)
    }

    // ───────────────────────────── threads ─────────────────────────────

    /// Thread summaries, most recently changed first, JSON `[{id, title, workspace, project,
    /// workspace_name, provider, model, effort, mode, status, pending_requests, queued,
    /// archived, updated_at, preview}]`. `workspace`: only that workspace's threads, as
    /// `"<project>/<workspace id>"`.
    pub fn list(&self, workspace: Option<String>) -> String {
        let rows: Vec<Value> = self.orch.list_threads().iter().filter(|s| workspace.as_deref().is_none_or(|w| s.workspace == w)).map(summary_json).collect();
        js(&rows)
    }

    /// A new empty thread working in the workspace's folder. `provider`: `claude_code`, `codex`
    /// or `antigravity`. `mode`: `approval_required`, `auto_accept_edits`, `auto` or
    /// `full_access`. `model`/`effort` None: the agent's defaults. Returns the thread id.
    /// Reads the workspace from the manager (local): call off the main thread.
    pub fn create(&self, project: String, workspace: String, provider: String, model: Option<String>, effort: Option<String>, mode: String, title: Option<String>) -> Result<String, ThreadsFfiError> {
        let mode = parse_mode(&mode)?;
        let ws = self.manager.workspace(project.clone(), workspace.clone()).map_err(|e| failed(e.message()))?;
        let cwd = ws.path.ok_or_else(|| failed("This workspace has no folder right now (is it parked?)."))?;
        let id = fresh_id("thr");
        self.orch.dispatch(Envelope::new(
            format!("create-{id}"),
            id.clone(),
            Command::CreateThread { workspace: workspace_key(&project, &workspace), cwd, provider, title, model, effort, mode },
        ))?;
        Ok(id)
    }

    /// Sends a message. On an idle thread it starts a run; on a running one it joins the queue,
    /// or, with `steer`, goes into the run in progress. Returns the message's id (the queue
    /// functions take it).
    pub fn send(&self, thread: String, text: String, steer: bool) -> Result<String, ThreadsFfiError> {
        let message_id = fresh_id("msg");
        let command = if steer { Command::Steer { message_id: message_id.clone(), text } } else { Command::SendMessage { message_id: message_id.clone(), text } };
        self.send_cmd(&thread, command)?;
        Ok(message_id)
    }

    /// Takes a message out of the queue (it may have started already: then this says so).
    pub fn queue_remove(&self, thread: String, message_id: String) -> Result<(), ThreadsFfiError> {
        self.send_cmd(&thread, Command::UnqueueMessage { message_id }).map(|_| ())
    }

    /// `order` lists exactly the queued message ids.
    pub fn queue_reorder(&self, thread: String, order: Vec<String>) -> Result<(), ThreadsFfiError> {
        self.send_cmd(&thread, Command::ReorderQueue { order }).map(|_| ())
    }

    /// Stops the run in progress; the queue stays.
    pub fn interrupt(&self, thread: String) -> Result<(), ThreadsFfiError> {
        self.send_cmd(&thread, Command::InterruptRun).map(|_| ())
    }

    /// Answers a waiting request. For an approval: `decision` is `accept`, `accept_for_session`,
    /// `decline` or `cancel` and `answers_json` is None. For a question: `answers_json` is a
    /// JSON object by question id, `{"q1": ["Blue"], "q2": ["S", "M"]}` (`decision` is ignored;
    /// pass `"accept"`).
    pub fn respond(&self, thread: String, request_id: String, decision: String, answers_json: Option<String>) -> Result<(), ThreadsFfiError> {
        let response = match answers_json {
            Some(text) => serde_json::from_str::<RequestResponse>(&json!({"type": "answers", "answers": serde_json::from_str::<Value>(&text).map_err(|e| failed(format!("The answers are not valid JSON: {e}")))?}).to_string())
                .map_err(|_| failed("The answers must be an object of question id to a list of answers."))?,
            None => RequestResponse::Decision { decision: parse_decision(&decision)? },
        };
        self.send_cmd(&thread, Command::RespondToRequest { request_id, response }).map(|_| ())
    }

    /// None: the agent's default model.
    pub fn set_model(&self, thread: String, model: Option<String>) -> Result<(), ThreadsFfiError> {
        self.send_cmd(&thread, Command::SetModel { model }).map(|_| ())
    }

    pub fn set_effort(&self, thread: String, effort: Option<String>) -> Result<(), ThreadsFfiError> {
        self.send_cmd(&thread, Command::SetEffort { effort }).map(|_| ())
    }

    pub fn set_mode(&self, thread: String, mode: String) -> Result<(), ThreadsFfiError> {
        self.send_cmd(&thread, Command::SetRuntimeMode { mode: parse_mode(&mode)? }).map(|_| ())
    }

    pub fn rename(&self, thread: String, title: String) -> Result<(), ThreadsFfiError> {
        self.send_cmd(&thread, Command::Rename { title }).map(|_| ())
    }

    /// Archives (ends the session, hides from the default list) or restores.
    pub fn archive(&self, thread: String, archived: bool) -> Result<(), ThreadsFfiError> {
        self.send_cmd(&thread, Command::Archive { archived }).map(|_| ())
    }

    /// Forgets the thread and its saved points. Refused while a run is going.
    pub fn delete(&self, thread: String) -> Result<(), ThreadsFfiError> {
        self.send_cmd(&thread, Command::Delete).map(|_| ())
    }

    /// Puts the files back as they were when `run` started and drops that run and the later ones.
    pub fn rollback(&self, thread: String, run: String) -> Result<(), ThreadsFfiError> {
        let p = self.exists(&thread)?;
        let number = p.runs.iter().find(|r| r.id == run).and_then(|r| r.checkpoint).ok_or_else(|| failed("There is no saved point for that run."))?;
        self.send_cmd(&thread, Command::RollBack { checkpoint: number }).map(|_| ())
    }

    // ───────────────────────────── reading ─────────────────────────────

    /// The thread as it is now, JSON of `ThreadProjection`: `{id, title, workspace, cwd, provider, model, effort, mode, archived,
    /// status, runs, items, queue, pending, checkpoints, grants, session_failed, provider_session_id, last_seq, updated_at, ...}`.
    pub fn snapshot(&self, thread: String) -> Result<String, ThreadsFfiError> {
        Ok(js(&self.exists(&thread)?))
    }

    /// The unified diff of what `run` changed (its start to the next run's start, or to the files
    /// now). Empty when checkpoints are off or the folder is no repository. Runs git: call off
    /// the main thread.
    pub fn turn_diff(&self, thread: String, run: String) -> Result<String, ThreadsFfiError> {
        Ok(self.orch.turn_diff(&thread, &run)?)
    }

    /// Every request waiting for the person, across threads, JSON `[{thread, title, workspace,
    /// project, workspace_name, provider, run, request_id, summary, request}]` (`request` is the
    /// request as in the snapshot's `pending`), most recently changed thread first.
    pub fn waiting(&self) -> String {
        let mut out = Vec::new();
        for s in self.orch.list_threads().iter().filter(|s| s.pending_requests > 0) {
            let Some(p) = self.orch.projection(&s.id) else { continue };
            for r in &p.pending {
                let mut v = json!({
                    "thread": p.id,
                    "title": p.title,
                    "workspace": p.workspace,
                    "provider": p.provider,
                    "run": r.run,
                    "request_id": r.request_id,
                    "summary": r.request.summary(),
                    "request": r.request,
                });
                if let (Some(obj), Some((project, name))) = (v.as_object_mut(), split_workspace(&p.workspace)) {
                    obj.insert("project".into(), json!(project));
                    obj.insert("workspace_name".into(), json!(name));
                }
                out.push(v);
            }
        }
        js(&out)
    }

    // ───────────────────────────── streams ─────────────────────────────

    /// Streams one thread. `after_sequence` None (or ahead of the log): the first batch has the
    /// whole snapshot. Some(n): the first batch has exactly the events after `n`. Then batches
    /// as events happen (see `ThreadListener`).
    pub fn subscribe(&self, thread: String, after_sequence: Option<u64>, listener: Arc<dyn ThreadListener>) -> Result<Arc<ThreadsSubscription>, ThreadsFfiError> {
        let sub = self.orch.subscribe_thread(&thread, after_sequence)?;
        let gate = Gate::new();
        let g = gate.clone();
        let first = (sub.snapshot, sub.replay);
        let live = sub.live;
        std::thread::Builder::new()
            .name("studio-threads-stream".into())
            .spawn(move || thread_dispatcher(thread, first, live, listener, g))
            .map_err(|e| failed(format!("Could not start the stream: {e}")))?;
        Ok(Arc::new(ThreadsSubscription { gate }))
    }

    /// Streams the thread list: the whole list first, then changes (see `ThreadListListener`).
    pub fn subscribe_list(&self, listener: Arc<dyn ThreadListListener>) -> Result<Arc<ThreadsSubscription>, ThreadsFfiError> {
        let sub = self.orch.subscribe_shell(None);
        let gate = Gate::new();
        let g = gate.clone();
        std::thread::Builder::new()
            .name("studio-threads-list".into())
            .spawn(move || list_dispatcher(sub.snapshot, sub.shell_seq, sub.live, listener, g))
            .map_err(|e| failed(format!("Could not start the stream: {e}")))?;
        Ok(Arc::new(ThreadsSubscription { gate }))
    }
}

// ───────────────────────────── dispatchers ─────────────────────────────

/// Waits for the first item, then collects what else comes until `WINDOW` after the last
/// delivery. Returns None when nothing came (idle poll) and `closed` once the sender is gone.
fn collect<T>(rx: &Receiver<T>, last_sent: Instant, gate: &Gate) -> (Vec<T>, bool) {
    let first = loop {
        if gate.is_cancelled() {
            return (Vec::new(), true);
        }
        match rx.recv_timeout(POLL) {
            Ok(x) => break x,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return (Vec::new(), true),
        }
    };
    let mut items = vec![first];
    let due = last_sent + WINDOW;
    let mut closed = false;
    while let Some(left) = due.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
        match rx.recv_timeout(left) {
            Ok(x) => items.push(x),
            Err(RecvTimeoutError::Timeout) => break,
            Err(RecvTimeoutError::Disconnected) => {
                closed = true;
                break;
            }
        }
    }
    loop {
        match rx.try_recv() {
            Ok(x) => items.push(x),
            Err(std::sync::mpsc::TryRecvError::Empty) => break,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                closed = true;
                break;
            }
        }
    }
    (items, closed)
}

/// Consecutive deltas of one item become one event.
fn merge_deltas(events: Vec<Stored>) -> Vec<Stored> {
    let mut out: Vec<Stored> = Vec::with_capacity(events.len());
    for s in events {
        if let (Event::ItemDelta { item, text }, Some(Stored { event: Event::ItemDelta { item: prev, text: prev_text }, seq, at, .. })) = (&s.event, out.last_mut()) {
            if item == prev {
                prev_text.push_str(text);
                *seq = s.seq;
                *at = s.at;
                continue;
            }
        }
        out.push(s);
    }
    out
}

fn thread_dispatcher(thread: String, first: (Option<crate::threads::ThreadProjection>, Vec<Stored>), live: Receiver<Stored>, listener: Arc<dyn ThreadListener>, gate: Arc<Gate>) {
    *gate.dispatcher.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::thread::current().id());
    let send = |snapshot: Option<&crate::threads::ThreadProjection>, events: Vec<Stored>, last_seq: u64| {
        let batch = json!({"thread": thread, "snapshot": snapshot, "events": events, "last_seq": last_seq}).to_string();
        gate.deliver(|| listener.thread_events(thread.clone(), batch));
    };
    let (snapshot, replay) = first;
    let last = snapshot.as_ref().map(|p| p.last_seq).or_else(|| replay.last().map(|s| s.seq)).unwrap_or(0);
    // A resume with nothing missed says nothing.
    if snapshot.is_some() || !replay.is_empty() {
        send(snapshot.as_ref(), merge_deltas(replay), last);
    }
    let mut last_sent = Instant::now();
    loop {
        let (events, closed) = collect(&live, last_sent, &gate);
        if gate.is_cancelled() {
            return;
        }
        if !events.is_empty() {
            let last = events.last().map(|s| s.seq).unwrap_or(0);
            send(None, merge_deltas(events), last);
            last_sent = Instant::now();
        }
        if closed {
            return;
        }
    }
}

fn list_batch(snapshot: Option<&Vec<ThreadSummary>>, events: &[ShellEvent], seq: u64) -> String {
    // The last word per thread wins; threads keep the order they first changed in.
    let mut order: Vec<String> = Vec::new();
    let mut last: HashMap<String, Value> = HashMap::new();
    for e in events {
        let (id, change) = match &e.change {
            ShellChange::Upsert(s) => (s.id.clone(), json!({"type": "upsert", "thread": summary_json(s)})),
            ShellChange::Removed(id) => (id.clone(), json!({"type": "removed", "id": id})),
            ShellChange::ProvidersChanged => ("\u{0}providers".to_string(), json!({"type": "providers_changed"})),
        };
        if !last.contains_key(&id) {
            order.push(id.clone());
        }
        last.insert(id, change);
    }
    let changes: Vec<Value> = order.into_iter().filter_map(|id| last.remove(&id)).collect();
    json!({"snapshot": snapshot.map(|rows| rows.iter().map(summary_json).collect::<Vec<_>>()), "changes": changes, "shell_seq": seq}).to_string()
}

fn list_dispatcher(snapshot: Option<Vec<ThreadSummary>>, seq: u64, live: Receiver<ShellEvent>, listener: Arc<dyn ThreadListListener>, gate: Arc<Gate>) {
    *gate.dispatcher.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::thread::current().id());
    if let Some(rows) = &snapshot {
        let batch = list_batch(Some(rows), &[], seq);
        gate.deliver(|| listener.list_changed(batch));
    }
    let mut last_sent = Instant::now();
    loop {
        let (events, closed) = collect(&live, last_sent, &gate);
        if gate.is_cancelled() {
            return;
        }
        if !events.is_empty() {
            let batch = list_batch(None, &events, events.last().map(|e| e.seq).unwrap_or(seq));
            gate.deliver(|| listener.list_changed(batch));
            last_sent = Instant::now();
        }
        if closed {
            return;
        }
    }
}
