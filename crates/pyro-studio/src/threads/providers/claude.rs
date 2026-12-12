//! Claude Code as a long-lived thread session (phase 16): one `claude` child per thread that
//! stays up between turns and is spoken to over its streaming JSON protocol.
//!
//! ```text
//! claude -p --input-format stream-json --output-format stream-json --verbose
//!        --include-partial-messages --permission-prompt-tool stdio --permission-prompts host
//!        --permission-mode <manual|acceptEdits|bypassPermissions> [--allow-dangerously-skip-permissions]
//!        [--resume <id>] [--model <m>] [--effort <e>] [--mcp-config <file> [--strict-mcp-config]]
//! ```
//!
//! This is the protocol Anthropic's Agent SDKs wrap, spoken directly (sources: the Python SDK's
//! `_internal/query.py` and `transport/subprocess_cli.py`, the TypeScript SDK's `sdk.d.ts`;
//! line numbers are in the tests' fixtures). One JSON object per line in both directions:
//!
//! - stdin, a turn: `{"type":"user","session_id":"","message":{"role":"user","content":"..."},"parent_tool_use_id":null,"uuid":"<uuid>"}`;
//!   a steer is the same with `"priority":"next"` (the CLI folds it into the running turn between tool rounds).
//! - stdin, a control request: `{"type":"control_request","request_id":"..","request":{"subtype":"interrupt"|"set_model"|"set_permission_mode"|"apply_flag_settings"|"initialize",..}}`.
//! - stdout, the CLI asks: `{"type":"control_request","request_id":"..","request":{"subtype":"can_use_tool","tool_name":..,"input":{..},"permission_suggestions":[..],"tool_use_id":..}}`,
//!   answered on stdin with `{"type":"control_response","response":{"subtype":"success","request_id":"..","response":{"behavior":"allow","updatedInput":{..}}}}`
//!   (or `"behavior":"deny","message":..,"interrupt":bool`, or `"subtype":"error"` for a request this host does not handle).
//! - stdout, the conversation: `system/init`, `stream_event` (partial messages), `assistant`, `user`
//!   (tool results), `result` (the end of a turn).
//!
//! Threads: a reader (stdout lines to events; it also reaps the child), a writer (stdin lines
//! from a channel, so nothing the reader does can block on a full pipe) and a stderr tail.
//! Every failure comes out as a [`ProviderEvent::RunFailed`] in plain words, never a panic.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::assistant::claude_code::relative_to;
use crate::assistant::provider::{find_program, path_env};
use crate::threads::model::*;
use crate::threads::session::*;
use crate::workspace::git::default_signals;

/// How long `shutdown` waits for the child to leave after its stdin closed, before it kills it.
const EXIT_GRACE: Duration = Duration::from_millis(600);
/// The most of a tool's output kept in an event.
const OUTPUT_LIMIT: usize = 100_000;
/// The most of the child's stderr kept for the words of a failure.
const STDERR_TAIL: usize = 2_000;

/// Counters of what this adapter tolerated, shared by every session of a factory.
#[derive(Default, Debug)]
pub struct Stats {
    /// Lines whose `type` this adapter does not use (rate limits, keep-alives, task notices...).
    pub ignored_messages: AtomicU64,
    /// Control requests from the CLI that this host does not handle (answered with an error).
    pub unknown_control_requests: AtomicU64,
    /// Lines that were not a JSON object.
    pub malformed_lines: AtomicU64,
    /// Error answers to our own control requests.
    pub control_errors: AtomicU64,
    /// Messages that arrived while no turn was in flight.
    pub stray_messages: AtomicU64,
}

/// Starts `claude` sessions.
pub struct ClaudeFactory {
    program: PathBuf,
    extra_args: Vec<String>,
    strict_mcp: bool,
    /// Where the per-session MCP config files are written.
    config_dir: PathBuf,
    stats: Arc<Stats>,
}

impl ClaudeFactory {
    /// Runs exactly `program`. `config_dir` holds the MCP config files (created when needed).
    pub fn new(program: impl Into<PathBuf>, config_dir: impl Into<PathBuf>) -> ClaudeFactory {
        ClaudeFactory { program: program.into(), extra_args: Vec::new(), strict_mcp: false, config_dir: config_dir.into(), stats: Arc::default() }
    }

    /// The user's own `claude`, found on the PATH and the usual install folders.
    pub fn from_path(config_dir: impl Into<PathBuf>) -> Result<ClaudeFactory, String> {
        let program = find_program("claude", None).ok_or("Claude Code is not installed. Install it from claude.com/claude-code, then sign in with `claude`.")?;
        Ok(ClaudeFactory::new(program, config_dir))
    }

    /// Arguments added after the ones this adapter always passes.
    pub fn with_args(mut self, args: impl IntoIterator<Item = String>) -> ClaudeFactory {
        self.extra_args.extend(args);
        self
    }

    /// `--strict-mcp-config`: only the servers of the thread's own config, none of the user's.
    /// Off by default, as in the one-process-per-turn runner (`assistant::claude_code`).
    pub fn with_strict_mcp(mut self, strict: bool) -> ClaudeFactory {
        self.strict_mcp = strict;
        self
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    pub fn stats(&self) -> Arc<Stats> {
        self.stats.clone()
    }

    /// The command line for a context (also what the tests check), without the executable.
    pub fn arguments(&self, ctx: &SessionContext, mcp_config: Option<&Path>) -> Vec<String> {
        let mut a: Vec<String> = ["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--include-partial-messages", "--permission-prompt-tool", "stdio", "--permission-prompts", "host"].map(String::from).into();
        a.push("--permission-mode".into());
        a.push(cli_flag_mode(ctx.mode).into());
        if ctx.mode == RuntimeMode::FullAccess {
            a.push("--allow-dangerously-skip-permissions".into());
        }
        if let Some(id) = &ctx.resume_session_id {
            a.push("--resume".into());
            a.push(id.clone());
        }
        if let Some(m) = ctx.model.as_ref().filter(|m| !m.is_empty()) {
            a.push("--model".into());
            a.push(m.clone());
        }
        if let Some(e) = ctx.effort.as_ref().filter(|e| !e.is_empty()) {
            a.push("--effort".into());
            a.push(e.clone());
        }
        if let Some(p) = mcp_config {
            a.push("--mcp-config".into());
            a.push(p.to_string_lossy().into_owned());
            if self.strict_mcp {
                a.push("--strict-mcp-config".into());
            }
        }
        a.extend(self.extra_args.iter().cloned());
        a
    }
}

/// The `--permission-mode` value. `claude --help` (2.1.345) lists `manual` where the SDKs' type
/// says `default`; the flag takes what the help lists.
fn cli_flag_mode(mode: RuntimeMode) -> &'static str {
    match mode {
        RuntimeMode::ApprovalRequired => "manual",
        // Auto is acceptEdits plus the orchestrator answering command requests: the CLI's own
        // `auto` mode needs a classifier the account may not have, and the contract says what
        // Auto accepts (decide::auto_decision), so the host decides.
        RuntimeMode::AutoAcceptEdits | RuntimeMode::Auto => "acceptEdits",
        RuntimeMode::FullAccess => "bypassPermissions",
    }
}

/// The mode for a `set_permission_mode` control request (the SDK's own names). A session that
/// did not start in full access cannot enter `bypassPermissions` (the CLI needs
/// `--allow-dangerously-skip-permissions` at start): it runs `acceptEdits` and the orchestrator
/// accepts everything the CLI then asks, which is what full access means.
fn control_mode(mode: RuntimeMode, can_bypass: bool) -> &'static str {
    match mode {
        RuntimeMode::ApprovalRequired => "default",
        RuntimeMode::AutoAcceptEdits | RuntimeMode::Auto => "acceptEdits",
        RuntimeMode::FullAccess if can_bypass => "bypassPermissions",
        RuntimeMode::FullAccess => "acceptEdits",
    }
}

impl SessionFactory for ClaudeFactory {
    fn start(&self, ctx: SessionContext) -> Result<SessionHandle, String> {
        static FILES: AtomicU64 = AtomicU64::new(0);
        let mcp_file = if ctx.mcp_servers.is_empty() {
            None
        } else {
            let name: String = ctx.thread.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
            let path = self.config_dir.join(format!("{name}-{}-{}.json", std::process::id(), FILES.fetch_add(1, Ordering::SeqCst)));
            write_mcp_config(&path, &ctx.mcp_servers).map_err(|e| format!("Could not write the tool settings {}: {e}", path.display()))?;
            Some(path)
        };
        let args = self.arguments(&ctx, mcp_file.as_deref());
        let mut cmd = Command::new(&self.program);
        cmd.args(&args).current_dir(&ctx.cwd).env("PATH", path_env()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
        default_signals(&mut cmd);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                if let Some(p) = &mcp_file {
                    let _ = std::fs::remove_file(p);
                }
                return Err(format!("Claude Code could not be started ({}): {e}", self.program.display()));
            }
        };
        let pid = child.id();
        let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take()) else {
            kill_group(pid);
            let _ = child.wait();
            return Err("Claude Code started without its pipes.".into());
        };

        let (tx, rx) = mpsc::channel::<ProviderEvent>();
        let (out_tx, out_rx) = mpsc::channel::<String>();
        // The CLI enters bypassPermissions only when it started with the dangerous flag (full access).
        let state = State::new(ctx.mode, ctx.mode == RuntimeMode::FullAccess, ctx.model.clone(), ctx.effort.clone());
        let sh = Arc::new(Shared {
            tx: Mutex::new(Some(tx)),
            out: Mutex::new(Some(out_tx)),
            st: Mutex::new(state),
            stats: self.stats.clone(),
            cwd: PathBuf::from(&ctx.cwd),
            dead: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            exited: (Mutex::new(false), Condvar::new()),
        });

        let tail = Arc::new(Mutex::new(Vec::<u8>::new()));
        let tail_w = tail.clone();
        let stderr_thread = std::thread::Builder::new().name("claude-stderr".into()).spawn(move || {
            let mut stderr = stderr;
            let mut buf = [0u8; 4096];
            while let Ok(n) = stderr.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut t = lock(&tail_w);
                t.extend_from_slice(&buf[..n]);
                if t.len() > STDERR_TAIL {
                    let cut = t.len() - STDERR_TAIL;
                    t.drain(..cut);
                }
            }
        });
        let sh_w = sh.clone();
        let writer = std::thread::Builder::new().name("claude-stdin".into()).spawn(move || {
            let mut stdin = stdin;
            while let Ok(line) = out_rx.recv() {
                if stdin.write_all(line.as_bytes()).and_then(|_| stdin.write_all(b"\n")).and_then(|_| stdin.flush()).is_err() {
                    sh_w.dead.store(true, Ordering::SeqCst);
                    break;
                }
            }
            // Dropping stdin is the end of input: the CLI finishes and exits.
        });
        let sh_r = sh.clone();
        let reader = std::thread::Builder::new().name("claude-stdout".into()).spawn(move || read_loop(sh_r, stdout, child, stderr_thread.ok(), tail));
        let (reader, writer) = match (reader, writer) {
            (Ok(r), Ok(w)) => (r, w),
            _ => {
                kill_group(pid);
                return Err("Claude Code could not be started: no thread for its output.".into());
            }
        };

        // The SDKs open with `initialize` (hooks, agents: none here); it also makes the CLI report
        // what it is waiting on.
        sh.control(json!({"subtype": "initialize"}), Sent::Initialize);

        let session = ClaudeSession { sh, pid, reader: Some(reader), writer: Some(writer), mcp_file };
        Ok(SessionHandle { session: Box::new(session), events: rx })
    }
}

fn write_mcp_config(path: &Path, servers: &[McpServerConfig]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut map = Map::new();
    for s in servers {
        let mut entry = Map::new();
        entry.insert("command".into(), json!(s.command));
        entry.insert("args".into(), json!(s.args));
        if !s.env.is_empty() {
            entry.insert("env".into(), json!(s.env));
        }
        map.insert(s.name.clone(), Value::Object(entry));
    }
    let text = serde_json::to_string_pretty(&json!({"mcpServers": Value::Object(map)})).unwrap_or_default();
    // Environment values can be secrets: the file is the user's alone.
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    f.write_all(text.as_bytes())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn kill_group(pid: u32) {
    // SAFETY: plain signals to the process group the child leads (`process_group(0)`) and to the child.
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
        libc::kill(pid as i32, libc::SIGKILL);
    }
}

// ---------------------------------------------------------------------------------------------
// shared state

/// What one of our control requests was, to read its answer.
enum Sent {
    Initialize,
    Other,
}

struct Turn {
    uuid: String,
    run: RunId,
    /// The run already ended with a failure; the CLI's own result is swallowed.
    failed: bool,
}

enum Pending {
    Tool { tool: String, input: Value, tool_use_id: String, suggestions: Vec<Value>, allow_remember: bool },
    Question { control_id: String, input: Value, questions: Vec<(String, Vec<String>)>, answers: Vec<String>, tool_use_id: String },
}

struct State {
    turns: VecDeque<Turn>,
    pending: HashMap<RequestId, Pending>,
    sent: HashMap<String, Sent>,
    next_id: u64,
    session_id: Option<String>,
    /// The api message id per parent (the stream events of a subagent interleave with ours).
    msgs: HashMap<String, String>,
    /// Open text/reasoning blocks: (api message id, index) -> item.
    blocks: HashMap<(String, u64), ItemId>,
    /// Messages whose text came in as stream events (their `assistant` copy is then skipped).
    streamed: HashSet<String>,
    assistant_blocks: HashMap<String, u32>,
    /// Tool items of the turn: id -> done.
    tools: HashMap<String, bool>,
    model: Option<String>,
    effort: Option<String>,
    mode: RuntimeMode,
    can_bypass: bool,
    sent_mode: &'static str,
}

impl State {
    fn new(mode: RuntimeMode, can_bypass: bool, model: Option<String>, effort: Option<String>) -> State {
        State {
            turns: VecDeque::new(),
            pending: HashMap::new(),
            sent: HashMap::new(),
            next_id: 0,
            session_id: None,
            msgs: HashMap::new(),
            blocks: HashMap::new(),
            streamed: HashSet::new(),
            assistant_blocks: HashMap::new(),
            tools: HashMap::new(),
            model,
            effort,
            mode,
            can_bypass,
            sent_mode: control_mode(mode, can_bypass),
        }
    }

    /// The run the stream belongs to: the oldest turn in flight (the CLI works through them in
    /// order, so what it prints is that turn's), unless that one already failed.
    fn run(&self) -> Option<RunId> {
        self.turns.front().filter(|t| !t.failed).map(|t| t.run.clone())
    }

    fn reset_turn(&mut self) {
        self.msgs.clear();
        self.blocks.clear();
        self.streamed.clear();
        self.assistant_blocks.clear();
        self.tools.clear();
    }
}

struct Shared {
    tx: Mutex<Option<Sender<ProviderEvent>>>,
    out: Mutex<Option<Sender<String>>>,
    st: Mutex<State>,
    stats: Arc<Stats>,
    cwd: PathBuf,
    dead: AtomicBool,
    closing: AtomicBool,
    exited: (Mutex<bool>, Condvar),
}

impl Shared {
    fn emit(&self, ev: ProviderEvent) {
        if let Some(tx) = lock(&self.tx).as_ref() {
            let _ = tx.send(ev);
        }
    }

    /// Queues one line for the child's stdin. False when the child is gone.
    fn write(&self, v: &Value) -> bool {
        if self.dead.load(Ordering::SeqCst) {
            return false;
        }
        match lock(&self.out).as_ref() {
            Some(o) => o.send(v.to_string()).is_ok(),
            None => false,
        }
    }

    /// A control request of ours; its answer is read by `control_response`.
    fn control(&self, request: Value, what: Sent) -> bool {
        let id = {
            let mut st = lock(&self.st);
            st.next_id += 1;
            let id = format!("pyro_{}", st.next_id);
            st.sent.insert(id.clone(), what);
            id
        };
        self.write(&json!({"type": "control_request", "request_id": id, "request": request}))
    }

    fn respond_ok(&self, id: &str, body: Value) {
        self.write(&json!({"type": "control_response", "response": {"subtype": "success", "request_id": id, "response": body}}));
    }

    fn respond_err(&self, id: &str, message: &str) {
        self.write(&json!({"type": "control_response", "response": {"subtype": "error", "request_id": id, "error": message}}));
    }
}

// ---------------------------------------------------------------------------------------------
// the session

pub struct ClaudeSession {
    sh: Arc<Shared>,
    pid: u32,
    reader: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
    mcp_file: Option<PathBuf>,
}

impl ClaudeSession {
    fn user_message(text: &str, uuid: &str, priority: Option<&str>) -> Value {
        let mut m = json!({"type": "user", "session_id": "", "message": {"role": "user", "content": text}, "parent_tool_use_id": null, "uuid": uuid});
        if let Some(p) = priority {
            m["priority"] = json!(p);
        }
        m
    }
}

impl ProviderSession for ClaudeSession {
    fn send_turn(&mut self, run: &RunId, text: &str) -> Result<(), String> {
        let uuid = new_uuid();
        let message = Self::user_message(text, &uuid, None);
        {
            let mut st = lock(&self.sh.st);
            st.turns.push_back(Turn { uuid, run: run.clone(), failed: false });
        }
        if !self.sh.write(&message) {
            let mut st = lock(&self.sh.st);
            st.turns.retain(|t| &t.run != run);
            return Err("Claude Code is not running any more.".into());
        }
        Ok(())
    }

    /// The text is written as a user message with `priority: "next"` while the turn runs. The CLI
    /// queues it and folds it into the running turn between tool rounds (sdk.d.ts: "any queued
    /// user message folded into the running turn between tool rounds"); a tool call in flight
    /// is not cut short (`"now"` would cancel it, T3 Code's `ClaudeAdapterV2.ts` ~16509).
    fn steer(&mut self, text: &str) -> Result<(), String> {
        if lock(&self.sh.st).run().is_none() {
            return Err("There is no turn in progress to add to.".into());
        }
        if !self.sh.write(&Self::user_message(text, &new_uuid(), Some("next"))) {
            return Err("Claude Code is not running any more.".into());
        }
        Ok(())
    }

    /// An `interrupt` control request. The CLI ends the turn with a `result` (`terminal_reason`
    /// `aborted_*`), which ends the run here; until then its events still carry the old run.
    fn interrupt(&mut self) {
        if lock(&self.sh.st).run().is_some() {
            self.sh.control(json!({"subtype": "interrupt"}), Sent::Other);
        }
    }

    fn respond(&mut self, request_id: &RequestId, response: &RequestResponse) {
        respond(&self.sh, request_id, response);
    }

    fn set_model(&mut self, model: Option<&str>, effort: Option<&str>) {
        let (model_changed, effort_changed) = {
            let mut st = lock(&self.sh.st);
            let m = st.model.as_deref() != model;
            let e = st.effort.as_deref() != effort;
            st.model = model.map(String::from);
            st.effort = effort.map(String::from);
            (m, e)
        };
        if model_changed {
            self.sh.control(json!({"subtype": "set_model", "model": model}), Sent::Other);
        }
        if effort_changed {
            // sdk.d.ts `applyFlagSettings`: `effortLevel`, null clears it.
            self.sh.control(json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": effort}}), Sent::Other);
        }
    }

    fn set_mode(&mut self, mode: RuntimeMode) {
        let wire = {
            let mut st = lock(&self.sh.st);
            st.mode = mode;
            let wire = control_mode(mode, st.can_bypass);
            if wire == st.sent_mode {
                return;
            }
            st.sent_mode = wire;
            wire
        };
        self.sh.control(json!({"subtype": "set_permission_mode", "mode": wire}), Sent::Other);
    }

    /// Closes stdin (the CLI finishes and leaves), kills what is still there after a short
    /// grace, joins the threads and removes the MCP config. Closes the events channel.
    fn shutdown(&mut self) {
        let sh = self.sh.clone();
        sh.closing.store(true, Ordering::SeqCst);
        *lock(&sh.out) = None;
        {
            let (flag, cv) = &sh.exited;
            let guard = lock(flag);
            let (guard, _) = cv.wait_timeout_while(guard, EXIT_GRACE, |gone| !*gone).unwrap_or_else(|e| e.into_inner());
            if !*guard {
                drop(guard);
                kill_group(self.pid);
            }
        }
        if let Some(w) = self.writer.take() {
            let _ = w.join();
        }
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
        // A process group member that outlived its leader (a tool's helper) goes too.
        kill_group(self.pid);
        if let Some(p) = self.mcp_file.take() {
            let _ = std::fs::remove_file(p);
        }
        *lock(&sh.tx) = None;
    }
}

impl Drop for ClaudeSession {
    fn drop(&mut self) {
        if self.reader.is_some() || self.writer.is_some() {
            self.shutdown();
        }
    }
}

fn new_uuid() -> String {
    use std::hash::{BuildHasher, Hasher};
    static N: AtomicU64 = AtomicU64::new(0);
    let mut bytes = [0u8; 16];
    for half in 0..2 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(N.fetch_add(1, Ordering::SeqCst));
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        bytes[half * 8..half * 8 + 8].copy_from_slice(&h.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

// ---------------------------------------------------------------------------------------------
// answers to the CLI's questions

fn respond(sh: &Shared, request_id: &RequestId, response: &RequestResponse) {
    let pending = lock(&sh.st).pending.remove(request_id);
    let Some(pending) = pending else { return };
    match pending {
        Pending::Tool { tool, input, tool_use_id, suggestions, allow_remember } => {
            let body = match response {
                RequestResponse::Decision { decision: Decision::Accept } => allow(&input, &tool_use_id, None),
                RequestResponse::Decision { decision: Decision::AcceptForSession } => {
                    let updates = if allow_remember { session_updates(&tool, &suggestions) } else { Vec::new() };
                    allow(&input, &tool_use_id, Some(updates))
                }
                RequestResponse::Decision { decision: Decision::Decline } => deny("User declined tool execution.", &tool_use_id, false),
                RequestResponse::Decision { decision: Decision::Cancel } => deny("User cancelled tool execution.", &tool_use_id, true),
                RequestResponse::Answers { .. } => deny("This request needed a decision, not an answer.", &tool_use_id, false),
            };
            sh.respond_ok(request_id, body);
        }
        Pending::Question { control_id, input, questions, mut answers, tool_use_id } => match response {
            RequestResponse::Answers { answers: given } => {
                answers.push(given.join(", "));
                if answers.len() < questions.len() {
                    // The next question opens under its own id; the CLI is still waiting for the first.
                    let n = answers.len();
                    let next = format!("{control_id}#{}", n + 1);
                    let run = lock(&sh.st).run();
                    let (question, options) = questions[n].clone();
                    lock(&sh.st).pending.insert(next.clone(), Pending::Question { control_id: control_id.clone(), input, questions, answers, tool_use_id });
                    match run {
                        Some(run) => sh.emit(ProviderEvent::RequestOpened { run, request_id: next, request: RuntimeRequestKind::UserQuestion { question, options } }),
                        None => {
                            lock(&sh.st).pending.remove(&next);
                            sh.respond_ok(&control_id, deny("The turn ended before the question was answered.", "", false));
                        }
                    }
                    return;
                }
                let mut map = Map::new();
                for ((q, _), a) in questions.iter().zip(answers.iter()) {
                    map.insert(q.clone(), json!(a));
                }
                let mut updated = input.as_object().cloned().unwrap_or_default();
                updated.insert("answers".into(), Value::Object(map));
                sh.respond_ok(&control_id, json!({"behavior": "allow", "updatedInput": Value::Object(updated), "toolUseID": tool_use_id}));
            }
            RequestResponse::Decision { decision: Decision::Cancel } => sh.respond_ok(&control_id, deny("User cancelled tool execution.", &tool_use_id, true)),
            RequestResponse::Decision { .. } => sh.respond_ok(&control_id, deny("The user did not answer the question.", &tool_use_id, false)),
        },
    }
}

fn allow(input: &Value, tool_use_id: &str, updates: Option<Vec<Value>>) -> Value {
    let mut b = json!({"behavior": "allow", "updatedInput": input, "toolUseID": tool_use_id});
    if let Some(u) = updates.filter(|u| !u.is_empty()) {
        b["updatedPermissions"] = Value::Array(u);
    }
    b
}

fn deny(message: &str, tool_use_id: &str, interrupt: bool) -> Value {
    let mut b = json!({"behavior": "deny", "message": message, "toolUseID": tool_use_id});
    if interrupt {
        b["interrupt"] = json!(true);
    }
    b
}

/// "Accept for the session": the CLI's own suggestions moved to the `session` destination, or a
/// rule for the whole tool when it offered none (T3 Code's `toSessionPermissionUpdates`). A
/// suggested `setMode` is dropped: Studio owns the mode.
fn session_updates(tool: &str, suggestions: &[Value]) -> Vec<Value> {
    let updates: Vec<Value> = suggestions
        .iter()
        .filter(|s| s["type"].as_str() != Some("setMode"))
        .map(|s| {
            let mut s = s.clone();
            s["destination"] = json!("session");
            s
        })
        .collect();
    if updates.is_empty() {
        vec![json!({"type": "addRules", "rules": [{"toolName": tool}], "behavior": "allow", "destination": "session"})]
    } else {
        updates
    }
}

// ---------------------------------------------------------------------------------------------
// reading the CLI

fn read_loop(sh: Arc<Shared>, stdout: std::process::ChildStdout, mut child: Child, stderr_thread: Option<JoinHandle<()>>, tail: Arc<Mutex<Vec<u8>>>) {
    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let line = String::from_utf8_lossy(&buf).into_owned();
                if catch_unwind(AssertUnwindSafe(|| handle_line(&sh, &line))).is_err() {
                    sh.stats.malformed_lines.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    }
    let status = child.wait();
    if let Some(t) = stderr_thread {
        let _ = t.join();
    }
    sh.dead.store(true, Ordering::SeqCst);
    if !sh.closing.load(Ordering::SeqCst) {
        let said = String::from_utf8_lossy(&lock(&tail)).trim().to_string();
        let how = match status {
            Ok(s) => match s.code() {
                Some(code) => format!("exit status {code}"),
                None => "it was stopped by a signal".to_string(),
            },
            Err(e) => format!("its exit could not be read: {e}"),
        };
        let message = if said.is_empty() { format!("Claude Code stopped before it finished ({how}).") } else { format!("Claude Code stopped before it finished ({how}). It said: {said}") };
        let runs: Vec<RunId> = {
            let mut st = lock(&sh.st);
            st.pending.clear();
            st.turns.drain(..).filter(|t| !t.failed).map(|t| t.run).collect()
        };
        for run in runs {
            sh.emit(ProviderEvent::RunFailed { run, message: message.clone() });
        }
        // The events channel closes with this thread's last handle: the orchestrator sees a gone session.
        *lock(&sh.tx) = None;
    }
    let (flag, cv) = &sh.exited;
    *lock(flag) = true;
    cv.notify_all();
}

fn handle_line(sh: &Shared, line: &str) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    let v = match serde_json::from_str::<Value>(line) {
        Ok(v) if v.is_object() => v,
        _ => {
            sh.stats.malformed_lines.fetch_add(1, Ordering::SeqCst);
            let mut st = lock(&sh.st);
            if let Some(t) = st.turns.front_mut().filter(|t| !t.failed) {
                t.failed = true;
                let run = t.run.clone();
                let shown: String = line.chars().take(100).collect();
                sh.emit(ProviderEvent::RunFailed { run, message: format!("Claude Code sent something this app could not read: {shown}") });
            }
            return;
        }
    };
    let mut st = lock(&sh.st);
    match v["type"].as_str() {
        Some("system") if v["subtype"].as_str() == Some("init") => on_init(sh, &mut st, &v),
        Some("stream_event") => on_stream_event(sh, &mut st, &v),
        Some("assistant") => on_assistant(sh, &mut st, &v),
        Some("user") => on_user(sh, &mut st, &v),
        Some("result") => on_result(sh, &mut st, &v),
        Some("control_request") => on_control_request(sh, &mut st, &v),
        Some("control_response") => on_control_response(sh, &mut st, &v),
        Some("control_cancel_request") => {
            if let Some(id) = v["request_id"].as_str() {
                st.pending.remove(id);
                let prefix = format!("{id}#");
                st.pending.retain(|k, _| !k.starts_with(&prefix));
            }
        }
        _ => {
            sh.stats.ignored_messages.fetch_add(1, Ordering::SeqCst);
        }
    }
}

fn on_init(sh: &Shared, st: &mut State, v: &Value) {
    if let Some(id) = v["session_id"].as_str().filter(|s| !s.is_empty()) {
        if st.session_id.as_deref() != Some(id) {
            st.session_id = Some(id.to_string());
            sh.emit(ProviderEvent::SessionStarted { session_id: id.to_string() });
        }
    }
}

fn parent_of(st: &State, v: &Value) -> Option<ItemId> {
    v["parent_tool_use_id"].as_str().filter(|p| st.tools.contains_key(*p)).map(String::from)
}

fn start_item(sh: &Shared, st: &mut State, item: &str, parent: Option<ItemId>, kind: ItemKind) -> bool {
    match st.run() {
        Some(run) => {
            sh.emit(ProviderEvent::ItemStarted { run, item: item.to_string(), parent, kind });
            true
        }
        None => {
            sh.stats.stray_messages.fetch_add(1, Ordering::SeqCst);
            false
        }
    }
}

fn delta(sh: &Shared, st: &State, item: &str, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(run) = st.run() {
        sh.emit(ProviderEvent::ItemDelta { run, item: item.to_string(), text: text.to_string() });
    }
}

fn complete(sh: &Shared, st: &State, item: &str, status: ItemStatus, output: Option<String>) {
    if let Some(run) = st.run() {
        sh.emit(ProviderEvent::ItemCompleted { run, item: item.to_string(), status, output });
    }
}

fn on_stream_event(sh: &Shared, st: &mut State, v: &Value) {
    let pkey = v["parent_tool_use_id"].as_str().unwrap_or("").to_string();
    let e = &v["event"];
    if e["type"].as_str() == Some("message_start") {
        if let Some(id) = e["message"]["id"].as_str() {
            st.msgs.insert(pkey, id.to_string());
        }
        return;
    }
    let Some(msg) = v["api_message_id"].as_str().map(String::from).or_else(|| st.msgs.get(&pkey).cloned()) else { return };
    let index = e["index"].as_u64().unwrap_or(0);
    match e["type"].as_str() {
        Some("content_block_start") => {
            let kind = match e["content_block"]["type"].as_str() {
                Some("text") => ItemKind::AssistantText,
                Some("thinking") | Some("redacted_thinking") => ItemKind::Reasoning,
                // A tool call starts with its whole input, from the `assistant` message.
                _ => return,
            };
            let item = format!("{msg}:{index}");
            let parent = parent_of(st, v);
            if start_item(sh, st, &item, parent, kind) {
                st.streamed.insert(msg.clone());
                st.blocks.insert((msg, index), item);
            }
        }
        Some("content_block_delta") => {
            let Some(item) = st.blocks.get(&(msg, index)).cloned() else { return };
            let d = &e["delta"];
            match d["type"].as_str() {
                Some("text_delta") => delta(sh, st, &item, d["text"].as_str().unwrap_or("")),
                Some("thinking_delta") => delta(sh, st, &item, d["thinking"].as_str().unwrap_or("")),
                _ => {}
            }
        }
        Some("content_block_stop") => {
            if let Some(item) = st.blocks.remove(&(msg, index)) {
                complete(sh, st, &item, ItemStatus::Completed, None);
            }
        }
        _ => {}
    }
}

fn on_assistant(sh: &Shared, st: &mut State, v: &Value) {
    let msg = v["message"]["id"].as_str().or_else(|| v["uuid"].as_str()).unwrap_or("assistant").to_string();
    let parent = parent_of(st, v);
    let Some(blocks) = v["message"]["content"].as_array() else { return };
    for block in blocks {
        match block["type"].as_str() {
            Some(t @ ("text" | "thinking")) => {
                if st.streamed.contains(&msg) {
                    continue;
                }
                let text = block[if t == "text" { "text" } else { "thinking" }].as_str().unwrap_or("");
                if text.is_empty() {
                    continue;
                }
                let n = st.assistant_blocks.entry(msg.clone()).or_default();
                *n += 1;
                let item = format!("{msg}:a{n}");
                let kind = if t == "text" { ItemKind::AssistantText } else { ItemKind::Reasoning };
                if start_item(sh, st, &item, parent.clone(), kind) {
                    delta(sh, st, &item, text);
                    complete(sh, st, &item, ItemStatus::Completed, None);
                }
            }
            Some("tool_use") => {
                let Some(id) = block["id"].as_str() else { continue };
                if st.tools.contains_key(id) {
                    continue;
                }
                let name = block["name"].as_str().unwrap_or("tool");
                let input = &block["input"];
                let kind = tool_kind(&sh.cwd, name, input);
                if start_item(sh, st, id, parent.clone(), kind) {
                    st.tools.insert(id.to_string(), false);
                }
            }
            _ => {}
        }
    }
}

fn str_field<'a>(input: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| input[*k].as_str()).filter(|s| !s.is_empty())
}

fn tool_kind(cwd: &Path, name: &str, input: &Value) -> ItemKind {
    match name {
        "Agent" | "Task" => ItemKind::Subagent { name: str_field(input, &["subagent_type", "description"]).unwrap_or("Agent").to_string() },
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
            let path = str_field(input, &["file_path", "notebook_path", "path"]).map(|p| relative_to(cwd, p)).unwrap_or_default();
            let summary = match name {
                "Write" => "Wrote the file".to_string(),
                "MultiEdit" => format!("Edited the file ({} changes)", input["edits"].as_array().map(|e| e.len()).unwrap_or(0)),
                "NotebookEdit" => "Edited a notebook cell".to_string(),
                _ => "Edited the file".to_string(),
            };
            ItemKind::FileChange { path, summary }
        }
        _ => ItemKind::ToolCall { name: name.to_string(), input: input.to_string() },
    }
}

fn on_user(sh: &Shared, st: &mut State, v: &Value) {
    let Some(blocks) = v["message"]["content"].as_array() else { return };
    for b in blocks {
        if b["type"].as_str() != Some("tool_result") {
            continue;
        }
        let Some(id) = b["tool_use_id"].as_str() else { continue };
        if st.tools.get(id) != Some(&false) {
            continue;
        }
        st.tools.insert(id.to_string(), true);
        let failed = b["is_error"].as_bool().unwrap_or(false);
        let output = clip(result_text(&b["content"]));
        complete(sh, st, id, if failed { ItemStatus::Failed } else { ItemStatus::Completed }, Some(output));
    }
}

fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn clip(mut s: String) -> String {
    if s.len() > OUTPUT_LIMIT {
        let mut cut = OUTPUT_LIMIT;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push_str("\n... (cut)");
    }
    s
}

fn on_result(sh: &Shared, st: &mut State, v: &Value) {
    // Which turn this answers: by the uuid we gave the user message (the CLI lists the ones a
    // turn consumed), else the oldest in flight.
    let mut uuids: Vec<&str> = v["user_message_uuids"].as_array().map(|a| a.iter().filter_map(|u| u.as_str()).collect()).unwrap_or_default();
    if let Some(u) = v["user_message_uuid"].as_str() {
        uuids.push(u);
    }
    let at = st.turns.iter().rposition(|t| uuids.contains(&t.uuid.as_str())).unwrap_or(0);
    let Some(turn) = (if st.turns.is_empty() { None } else { st.turns.drain(..=at).last() }) else {
        sh.stats.stray_messages.fetch_add(1, Ordering::SeqCst);
        return;
    };
    let aborted = v["terminal_reason"].as_str().is_some_and(|r| r.starts_with("aborted")) || v["errors"].as_array().is_some_and(|e| e.iter().filter_map(|x| x.as_str()).any(|x| x.to_lowercase().contains("interrupt")));
    let failed = !aborted && (v["is_error"].as_bool().unwrap_or(false) || v["subtype"].as_str().is_some_and(|s| s != "success"));
    // Items still open (a turn that was cut short) are closed before the run ends.
    let open_blocks: Vec<ItemId> = st.blocks.drain().map(|(_, i)| i).collect();
    let open_tools: Vec<String> = st.tools.iter().filter(|(_, done)| !**done).map(|(id, _)| id.clone()).collect();
    st.reset_turn();
    st.pending.clear();
    if turn.failed {
        return;
    }
    let tool_status = if aborted || failed { ItemStatus::Failed } else { ItemStatus::Completed };
    for item in open_blocks {
        sh.emit(ProviderEvent::ItemCompleted { run: turn.run.clone(), item, status: ItemStatus::Completed, output: None });
    }
    for item in open_tools {
        sh.emit(ProviderEvent::ItemCompleted { run: turn.run.clone(), item, status: tool_status, output: None });
    }
    let run = turn.run;
    if failed {
        sh.emit(ProviderEvent::RunFailed { run, message: failure_words(v) });
    } else {
        sh.emit(ProviderEvent::RunCompleted { run, usage: usage_of(&v["usage"]) });
    }
}

fn usage_of(u: &Value) -> Usage {
    let n = |k: &str| u[k].as_u64().unwrap_or(0);
    // The API reports cached input apart from `input_tokens`; all of it was read by the model.
    Usage { input_tokens: n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens"), output_tokens: n("output_tokens") }
}

fn failure_words(v: &Value) -> String {
    let errors: Vec<&str> = v["errors"].as_array().map(|e| e.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
    let detail = if !errors.is_empty() { errors.join(" ") } else { v["result"].as_str().unwrap_or("").to_string() };
    let lead = match v["subtype"].as_str() {
        Some("error_max_turns") => "Claude Code stopped because it reached its turn limit.",
        Some("error_max_budget_usd") => "Claude Code stopped because it reached its spending limit.",
        Some("error_max_structured_output_retries") => "Claude Code could not produce the answer in the form asked.",
        Some("error_during_execution") => "Claude Code ran into an error while working.",
        _ => "Claude Code reported an error.",
    };
    if detail.trim().is_empty() {
        lead.to_string()
    } else {
        format!("{lead} {}", detail.trim())
    }
}

fn on_control_response(sh: &Shared, st: &mut State, v: &Value) {
    let r = &v["response"];
    let Some(id) = r["request_id"].as_str() else { return };
    let what = st.sent.remove(id);
    if r["subtype"].as_str() == Some("error") && !matches!(what, Some(Sent::Initialize)) {
        sh.stats.control_errors.fetch_add(1, Ordering::SeqCst);
    }
}

fn on_control_request(sh: &Shared, st: &mut State, v: &Value) {
    let Some(id) = v["request_id"].as_str().map(String::from) else {
        sh.stats.ignored_messages.fetch_add(1, Ordering::SeqCst);
        return;
    };
    let req = &v["request"];
    if req["subtype"].as_str() != Some("can_use_tool") {
        // hook_callback, mcp_message, elicitation...: nothing here answers them, and the CLI waits.
        sh.stats.unknown_control_requests.fetch_add(1, Ordering::SeqCst);
        sh.respond_err(&id, &format!("Pyro Studio does not handle '{}' requests.", req["subtype"].as_str().unwrap_or("unknown")));
        return;
    }
    let tool = req["tool_name"].as_str().unwrap_or("tool").to_string();
    let input = req["input"].clone();
    let tool_use_id = req["tool_use_id"].as_str().unwrap_or("").to_string();
    let Some(run) = st.run() else {
        sh.stats.stray_messages.fetch_add(1, Ordering::SeqCst);
        sh.respond_ok(&id, deny("No turn is in progress to ask about.", &tool_use_id, false));
        return;
    };

    if tool == "AskUserQuestion" {
        let questions = questions_of(&input);
        let Some((question, options)) = questions.first().cloned() else {
            sh.respond_ok(&id, deny("The question had no content.", &tool_use_id, false));
            return;
        };
        st.pending.insert(id.clone(), Pending::Question { control_id: id.clone(), input, questions, answers: Vec::new(), tool_use_id });
        sh.emit(ProviderEvent::RequestOpened { run, request_id: id, request: RuntimeRequestKind::UserQuestion { question, options } });
        return;
    }

    let request = match tool.as_str() {
        "Bash" => RuntimeRequestKind::CommandApproval { command: str_field(&input, &["command"]).unwrap_or("").to_string() },
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
            let path = str_field(&input, &["file_path", "notebook_path", "path"]).map(|p| relative_to(&sh.cwd, p)).unwrap_or_default();
            let summary = req["title"].as_str().filter(|t| !t.is_empty()).map(String::from).unwrap_or_else(|| format!("{tool} {path}"));
            RuntimeRequestKind::FileChangeApproval { path, summary }
        }
        _ => {
            let what = req["title"].as_str().or_else(|| req["display_name"].as_str()).filter(|t| !t.is_empty()).map(String::from).unwrap_or_else(|| {
                let brief = str_field(&input, &["command", "file_path", "path", "url", "pattern", "query"]).map(String::from).unwrap_or_else(|| input.to_string());
                let brief: String = brief.chars().take(160).collect();
                format!("{tool}: {brief}")
            });
            RuntimeRequestKind::Permission { what }
        }
    };
    let suggestions = req["permission_suggestions"].as_array().cloned().unwrap_or_default();
    // sdk.d.ts: no standing grant when the CLI says the ask must not offer one, or the safety check did not run.
    let allow_remember = req["suppress_always_allow_rule"].as_bool() != Some(true) && req["auto_mode_unchecked"].as_bool() != Some(true);
    st.pending.insert(id.clone(), Pending::Tool { tool, input, tool_use_id, suggestions, allow_remember });
    sh.emit(ProviderEvent::RequestOpened { run, request_id: id, request });
}

/// The questions of an `AskUserQuestion` input: `{questions:[{question, options:[{label}]}]}`.
fn questions_of(input: &Value) -> Vec<(String, Vec<String>)> {
    input["questions"]
        .as_array()
        .map(|qs| {
            qs.iter()
                .filter_map(|q| {
                    let text = q["question"].as_str()?.to_string();
                    let options = q["options"].as_array().map(|o| o.iter().filter_map(|o| o["label"].as_str().or_else(|| o.as_str()).map(String::from)).collect()).unwrap_or_default();
                    Some((text, options))
                })
                .collect()
        })
        .unwrap_or_default()
}
