//! The Claude Code streaming adapter against a fake `claude` (tests/fixtures/threads_claude/
//! fake-claude.py) that plays scripted transcripts. The real CLI is never started here: every
//! factory in this file is made by `Fake::new`, which refuses a program that is not the fake.
//! The one live test (`live_claude_smoke`) is ignored and needs `PYRO_LIVE_CLAUDE=1` as well.
//!
//! Where each transcript shape comes from (all read, none run):
//! - Python SDK (github.com/anthropics/claude-agent-sdk-python), `src/claude_agent_sdk/_internal/`:
//!   `query.py:1033-1039` control_request framing (`type`, `request_id`, `request`);
//!   `query.py:985-995` success control_response, `1003-1010` error control_response;
//!   `query.py:882-944` can_use_tool in and `behavior: allow|deny` out (`updatedInput`,
//!   `updatedPermissions`, `message`, `interrupt`); `query.py:1098-1118` interrupt, set_permission_mode,
//!   set_model; `query.py:614` initialize; `query.py:714-718` control_cancel_request;
//!   `transport/subprocess_cli.py:732,801,811-822,836,982,997` the flags; `client.py:186-192` the user message.
//! - TypeScript SDK 0.3.346, `sdk.d.ts`: PermissionResult 2830, PermissionUpdate 2852,
//!   SDKControlPermissionRequest 5622, SDKControlRequest 5889, SDKControlInterruptRequest 5400,
//!   SDKControlSetModelRequest 6000, SDKControlSetPermissionModeRequest 6013,
//!   SDKControlApplyFlagSettingsRequest 4430, SDKPartialAssistantMessage 6477, SDKResultError 6684,
//!   SDKResultSuccess 6788, SDKSystemMessage 7052, SDKUserMessage 7458 (`priority`, `uuid`).
//! - Recorded from a real CLI 2.1.345: `tests/fixtures/claude-edit-stream.jsonl` line 1 (system/init),
//!   2-3 (message_start, content_block_start with `api_message_id` and `parent_tool_use_id`),
//!   27 (assistant with a whole tool_use), 29 (user with a tool_result), 58-64 (thinking and text
//!   blocks), 75 (result with usage, `terminal_reason`).
//! - T3 Code `ClaudeAdapterV2.ts`: AskUserQuestion answers (~14465, 6442), steer priority "next"
//!   (16510), session permission updates (5436), cancel = deny + interrupt (5430).
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pyro_studio::threads::providers::claude::ClaudeFactory;
use pyro_studio::threads::*;
use serde_json::{json, Value};

static NEXT: AtomicU32 = AtomicU32::new(0);
const T: Duration = Duration::from_secs(10);
const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/threads_claude/fake-claude.py");

struct Temp(PathBuf);

impl Temp {
    fn new() -> Temp {
        let dir = std::env::temp_dir().join(format!("pst-claude-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Temp(dir.canonicalize().unwrap())
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A fake `claude` with a scenario, a record file and a factory that runs nothing else.
struct Fake {
    dir: Temp,
    work: PathBuf,
    record: PathBuf,
    factory: Arc<ClaudeFactory>,
}

impl Fake {
    fn new(scenario: Value) -> Fake {
        Fake::with(scenario, |f| f)
    }

    fn with(scenario: Value, tweak: impl FnOnce(ClaudeFactory) -> ClaudeFactory) -> Fake {
        let dir = Temp::new();
        let script = std::fs::read_to_string(SCRIPT).expect("the fake claude script is missing");
        assert!(script.contains("PYRO-FAKE-CLAUDE"), "{SCRIPT} is not the fake claude: refusing to run");
        let bin = dir.0.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let program = bin.join("claude");
        std::fs::write(&program, script).unwrap();
        std::process::Command::new("chmod").arg("755").arg(&program).status().unwrap();
        let work = dir.0.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let scenario_file = dir.0.join("scenario.json");
        std::fs::write(&scenario_file, scenario.to_string()).unwrap();
        let record = dir.0.join("record.jsonl");
        let factory = ClaudeFactory::new(&program, dir.0.join("cfg")).with_args(["--fake-scenario".to_string(), scenario_file.to_string_lossy().into_owned(), "--fake-record".to_string(), record.to_string_lossy().into_owned()]);
        let factory = tweak(factory);
        // No factory in this file may run anything but the copy of the fake made above.
        assert_eq!(factory.program(), program.as_path());
        assert!(std::fs::read_to_string(factory.program()).unwrap().contains("PYRO-FAKE-CLAUDE"));
        Fake { dir, work, record, factory: Arc::new(factory) }
    }

    fn ctx(&self) -> SessionContext {
        SessionContext { thread: "t1".into(), cwd: self.work.to_string_lossy().into_owned(), model: None, effort: None, mode: RuntimeMode::ApprovalRequired, mcp_servers: vec![], resume_session_id: None }
    }

    fn start(&self) -> Sess {
        self.start_with(self.ctx())
    }

    fn start_with(&self, ctx: SessionContext) -> Sess {
        let h = self.factory.start(ctx).expect("the fake claude did not start");
        Sess { session: h.session, rx: h.events }
    }

    fn records(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.record).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    fn wait_records(&self, what: &str, f: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        let end = Instant::now() + T;
        loop {
            let r = self.records();
            if f(&r) {
                return r;
            }
            assert!(Instant::now() < end, "timed out waiting for {what}: {r:#?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn starts(&self) -> Vec<Value> {
        self.wait_records("the fake to start", |r| r.iter().any(|x| x.get("start").is_some())).into_iter().filter_map(|r| r.get("start").cloned()).collect()
    }

    fn argv(&self) -> Vec<String> {
        self.starts()[0]["argv"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect()
    }

    /// What the fake read on stdin, in order.
    fn inputs(&self) -> Vec<Value> {
        self.records().into_iter().filter_map(|r| r.get("in").cloned()).collect()
    }

    fn control_requests(&self, subtype: &str) -> Vec<Value> {
        self.inputs().into_iter().filter(|m| m["type"] == "control_request" && m["request"]["subtype"] == subtype).map(|m| m["request"].clone()).collect()
    }

    fn wait_control(&self, subtype: &str, n: usize) -> Vec<Value> {
        self.wait_records(&format!("{n} {subtype} request(s)"), |_| self.control_requests(subtype).len() >= n);
        self.control_requests(subtype)
    }

    fn answers(&self) -> Vec<Value> {
        self.records().into_iter().filter_map(|r| r.get("answer").cloned()).collect()
    }

    fn wait_answer(&self, id: &str) -> Value {
        self.wait_records(&format!("the answer to {id}"), |r| r.iter().any(|x| x["answer"]["request_id"] == id));
        self.answers().into_iter().find(|a| a["request_id"] == id).unwrap()
    }
}

struct Sess {
    session: Box<dyn ProviderSession>,
    rx: Receiver<ProviderEvent>,
}

impl Sess {
    fn turn(&mut self, run: &str, text: &str) {
        self.session.send_turn(&run.to_string(), text).unwrap();
    }

    fn next(&self) -> ProviderEvent {
        self.rx.recv_timeout(T).unwrap_or_else(|e| panic!("no event: {e:?}"))
    }

    /// Events up to and including the first one `done` accepts (`SessionStarted` is skipped).
    fn until(&self, done: impl Fn(&ProviderEvent) -> bool) -> Vec<ProviderEvent> {
        let mut out = self.until_raw(done);
        out.retain(|e| !matches!(e, ProviderEvent::SessionStarted { .. }));
        out
    }

    fn until_raw(&self, done: impl Fn(&ProviderEvent) -> bool) -> Vec<ProviderEvent> {
        let mut out = Vec::new();
        loop {
            let e = self.next();
            let stop = done(&e);
            out.push(e);
            if stop {
                return out;
            }
        }
    }

    fn until_end(&self) -> Vec<ProviderEvent> {
        self.until(|e| matches!(e, ProviderEvent::RunCompleted { .. } | ProviderEvent::RunFailed { .. } | ProviderEvent::RunInterrupted { .. } | ProviderEvent::SessionFailed { .. }))
    }

    fn until_request(&self) -> (Vec<ProviderEvent>, RequestId, RuntimeRequestKind) {
        let evs = self.until(|e| matches!(e, ProviderEvent::RequestOpened { .. }));
        match evs.last().unwrap().clone() {
            ProviderEvent::RequestOpened { request_id, request, .. } => (evs, request_id, request),
            _ => unreachable!(),
        }
    }

    fn closed(&self) -> bool {
        matches!(self.rx.recv_timeout(T), Err(RecvTimeoutError::Disconnected))
    }
}

fn pid_alive(pid: i64) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

fn wait_gone(pid: i64) {
    let end = Instant::now() + T;
    while pid_alive(pid) {
        assert!(Instant::now() < end, "the fake claude (pid {pid}) is still running");
        std::thread::sleep(Duration::from_millis(20));
    }
}

// ---- transcript pieces ----------------------------------------------------------------------

fn emit(v: Value) -> Value {
    json!({"emit": v})
}

fn stream(event: Value, msg: &str, parent: Option<&str>) -> Value {
    // fixtures/claude-edit-stream.jsonl:3; sdk.d.ts:6477 (parent_tool_use_id), `api_message_id` is the real CLI's.
    emit(json!({"type": "stream_event", "event": event, "session_id": "S1", "parent_tool_use_id": parent, "uuid": "u", "api_message_id": msg}))
}

fn msg_start(msg: &str, parent: Option<&str>) -> Value {
    stream(json!({"type": "message_start", "message": {"id": msg, "role": "assistant", "content": []}}), msg, parent)
}

fn block_start(msg: &str, idx: u64, block: Value, parent: Option<&str>) -> Value {
    stream(json!({"type": "content_block_start", "index": idx, "content_block": block}), msg, parent)
}

fn text_start(msg: &str, idx: u64, parent: Option<&str>) -> Value {
    block_start(msg, idx, json!({"type": "text", "text": ""}), parent) // :64
}

fn thinking_start(msg: &str, idx: u64) -> Value {
    block_start(msg, idx, json!({"type": "thinking", "thinking": "", "signature": ""}), None) // :58
}

fn delta(msg: &str, idx: u64, d: Value, parent: Option<&str>) -> Value {
    stream(json!({"type": "content_block_delta", "index": idx, "delta": d}), msg, parent)
}

fn text_delta(msg: &str, idx: u64, text: &str, parent: Option<&str>) -> Value {
    delta(msg, idx, json!({"type": "text_delta", "text": text}), parent)
}

fn block_stop(msg: &str, idx: u64, parent: Option<&str>) -> Value {
    stream(json!({"type": "content_block_stop", "index": idx}), msg, parent)
}

fn assistant(msg: &str, block: Value, parent: Option<&str>) -> Value {
    // :27, one completed block per assistant message
    emit(json!({"type": "assistant", "message": {"id": msg, "role": "assistant", "content": [block]}, "parent_tool_use_id": parent, "session_id": "S1"}))
}

fn tool_use(msg: &str, id: &str, name: &str, input: Value, parent: Option<&str>) -> Value {
    assistant(msg, json!({"type": "tool_use", "id": id, "name": name, "input": input}), parent)
}

fn tool_result(id: &str, content: Value, is_error: bool, parent: Option<&str>) -> Value {
    // :29
    emit(json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id, "content": content, "is_error": is_error}]}, "parent_tool_use_id": parent, "session_id": "S1"}))
}

fn result_ok() -> Value {
    // :75, sdk.d.ts:6788; `user_message_uuids` echoes the uuid of the user message (sdk.d.ts:6749)
    emit(json!({"type": "result", "subtype": "success", "is_error": false, "result": "done", "stop_reason": "end_turn", "terminal_reason": "completed", "total_cost_usd": 0.01,
        "usage": {"input_tokens": 6, "cache_creation_input_tokens": 30, "cache_read_input_tokens": 60, "output_tokens": 9}, "user_message_uuids": ["$UUID"], "session_id": "S1"}))
}

fn result_with(extra: Value) -> Value {
    let mut r = json!({"type": "result", "is_error": true, "usage": {"input_tokens": 1, "output_tokens": 1}, "user_message_uuids": ["$UUID"], "session_id": "S1"});
    for (k, v) in extra.as_object().unwrap() {
        r[k] = v.clone();
    }
    emit(r)
}

fn can_use_tool(tool: &str, input: Value) -> Value {
    // sdk.d.ts:5622
    json!({"subtype": "can_use_tool", "tool_name": tool, "input": input, "tool_use_id": "tu-1"})
}

fn ask(id: &str, request: Value, allow: Vec<Value>, deny: Vec<Value>) -> Value {
    json!({"ask": {"id": id, "request": request, "allow": allow, "deny": deny, "error": []}})
}

fn hello_turn() -> Vec<Value> {
    vec![msg_start("m1", None), text_start("m1", 0, None), text_delta("m1", 0, "Hel", None), text_delta("m1", 0, "lo", None), assistant("m1", json!({"type": "text", "text": "Hello"}), None), block_stop("m1", 0, None), result_ok()]
}

fn run(s: &str) -> RunId {
    s.to_string()
}

fn is_failed(e: &ProviderEvent) -> bool {
    matches!(e, ProviderEvent::RunFailed { .. } | ProviderEvent::SessionFailed { .. })
}

// ---- tests ------------------------------------------------------------------------------------

#[test]
fn the_session_id_comes_from_init_in_both_orders() {
    // init at start (before any turn) ...
    let f = Fake::new(json!({"init_on": "start", "session_id": "S-early", "turns": [hello_turn()]}));
    let s = f.start();
    assert_eq!(s.next(), ProviderEvent::SessionStarted { session_id: "S-early".into() });
    // ... and with the first turn; a second turn does not repeat it.
    let f = Fake::new(json!({"init_on": "first_user", "session_id": "S-late", "turns": [hello_turn()]}));
    let mut s = f.start();
    s.turn("run-1", "hi");
    assert_eq!(s.next(), ProviderEvent::SessionStarted { session_id: "S-late".into() });
    s.until_end();
    s.turn("run-2", "again");
    let second = s.until_raw(|e| matches!(e, ProviderEvent::RunCompleted { .. }));
    assert!(!second.iter().any(|e| matches!(e, ProviderEvent::SessionStarted { .. })), "{second:?}");
    assert_eq!(f.control_requests("initialize").len(), 1);
}

#[test]
fn the_command_line_carries_resume_model_effort_and_the_protocol_flags() {
    let f = Fake::new(json!({"turns": [[]]}));
    let mut ctx = f.ctx();
    ctx.resume_session_id = Some("OLD-1".into());
    ctx.model = Some("haiku".into());
    ctx.effort = Some("low".into());
    let _s = f.start_with(ctx);
    let argv = f.argv();
    let joined = argv.join(" ");
    for part in ["-p", "--input-format stream-json", "--output-format stream-json", "--verbose", "--include-partial-messages", "--permission-prompt-tool stdio", "--permission-prompts host", "--resume OLD-1", "--model haiku", "--effort low", "--permission-mode manual"] {
        assert!(joined.contains(part), "missing {part:?} in {joined}");
    }
    assert!(!joined.contains("--mcp-config") && !joined.contains("--strict-mcp-config") && !joined.contains("--allow-dangerously-skip-permissions"), "{joined}");
    assert_eq!(f.starts()[0]["cwd"].as_str().map(|c| c.trim_end_matches('/').to_string()), Some(f.work.to_string_lossy().into_owned()));
    // A fresh session passes none of resume, model, effort.
    let g = Fake::new(json!({"turns": [[]]}));
    let _t = g.start();
    let joined = g.argv().join(" ");
    assert!(!joined.contains("--resume") && !joined.contains("--model") && !joined.contains("--effort"), "{joined}");
}

#[test]
fn modes_map_to_flags() {
    for (mode, flag, bypass) in [(RuntimeMode::ApprovalRequired, "manual", false), (RuntimeMode::AutoAcceptEdits, "acceptEdits", false), (RuntimeMode::Auto, "acceptEdits", false), (RuntimeMode::FullAccess, "bypassPermissions", true)] {
        let f = Fake::new(json!({"turns": [[]]}));
        let mut ctx = f.ctx();
        ctx.mode = mode;
        let _s = f.start_with(ctx);
        let argv = f.argv();
        let at = argv.iter().position(|a| a == "--permission-mode").unwrap();
        assert_eq!(argv[at + 1], flag, "{mode:?}");
        assert_eq!(argv.iter().any(|a| a == "--allow-dangerously-skip-permissions"), bypass, "{mode:?}");
    }
}

#[test]
fn mcp_servers_are_written_to_a_config_file_and_removed_at_shutdown() {
    let f = Fake::new(json!({"turns": [[]]}));
    let mut ctx = f.ctx();
    ctx.mcp_servers = vec![
        McpServerConfig { name: "studio".into(), command: "/bin/studio-mcp".into(), args: vec!["--socket".into(), "/s".into(), "--thread".into(), "t1".into()], env: Default::default() },
        McpServerConfig { name: "extra".into(), command: "node".into(), args: vec![], env: [("K".to_string(), "V".to_string())].into() },
    ];
    let mut s = f.start_with(ctx);
    let argv = f.argv();
    let at = argv.iter().position(|a| a == "--mcp-config").expect("--mcp-config");
    let file = PathBuf::from(&argv[at + 1]);
    assert!(file.starts_with(f.dir.0.join("cfg")));
    // The fake read the file when it started; the file is private to the user.
    assert_eq!(
        f.starts()[0]["mcp_config"],
        json!({"mcpServers": {"studio": {"command": "/bin/studio-mcp", "args": ["--socket", "/s", "--thread", "t1"]}, "extra": {"command": "node", "args": [], "env": {"K": "V"}}}})
    );
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    // The old runner passes --strict-mcp-config only when asked; so does this one.
    assert!(!argv.iter().any(|a| a == "--strict-mcp-config"));
    s.session.shutdown();
    assert!(!file.exists(), "the config file stays after shutdown");

    let g = Fake::with(json!({"turns": [[]]}), |f| f.with_strict_mcp(true));
    let mut ctx = g.ctx();
    ctx.mcp_servers = vec![McpServerConfig { name: "studio".into(), command: "x".into(), args: vec![], env: Default::default() }];
    let _t = g.start_with(ctx);
    assert!(g.argv().iter().any(|a| a == "--strict-mcp-config"));
}

#[test]
fn text_arrives_as_started_deltas_completed_then_the_run_ends_with_usage() {
    let f = Fake::new(json!({"init_on": "first_user", "turns": [hello_turn()]}));
    let mut s = f.start();
    s.turn("run-1", "hi");
    let evs = s.until_raw(|e| matches!(e, ProviderEvent::RunCompleted { .. } | ProviderEvent::RunFailed { .. }));
    assert_eq!(
        evs,
        vec![
            ProviderEvent::SessionStarted { session_id: "S1".into() },
            ProviderEvent::ItemStarted { run: run("run-1"), item: "m1:0".into(), parent: None, kind: ItemKind::AssistantText },
            ProviderEvent::ItemDelta { run: run("run-1"), item: "m1:0".into(), text: "Hel".into() },
            ProviderEvent::ItemDelta { run: run("run-1"), item: "m1:0".into(), text: "lo".into() },
            ProviderEvent::ItemCompleted { run: run("run-1"), item: "m1:0".into(), status: ItemStatus::Completed, output: None },
            // 6 input + 30 cache written + 60 cache read; 9 output (sdk.d.ts:6700 usage is per turn)
            ProviderEvent::RunCompleted { run: run("run-1"), usage: Usage { cost_usd: Some(0.01), ..Usage::tokens(96, 9) } },
        ]
    );
    // The user message went out in the SDK's shape (client.py:186-192) with a uuid the result echoes.
    let user = f.inputs().into_iter().find(|m| m["type"] == "user").unwrap();
    assert_eq!(user["message"], json!({"role": "user", "content": "hi"}));
    assert_eq!(user["parent_tool_use_id"], Value::Null);
    assert_eq!(user["uuid"].as_str().unwrap().len(), 36);
    assert!(user.get("priority").is_none());
}

#[test]
fn text_without_stream_events_comes_whole_from_the_assistant_message() {
    let f = Fake::new(json!({"turns": [[assistant("m9", json!({"type": "text", "text": "Whole"}), None), result_ok()]]}));
    let mut s = f.start();
    s.turn("run-1", "hi");
    let evs = s.until_end();
    assert!(matches!(&evs[0], ProviderEvent::ItemStarted { kind: ItemKind::AssistantText, .. }), "{evs:?}");
    assert!(matches!(&evs[1], ProviderEvent::ItemDelta { text, .. } if text == "Whole"));
    assert!(matches!(&evs[2], ProviderEvent::ItemCompleted { status: ItemStatus::Completed, .. }));
}

#[test]
fn thinking_becomes_a_reasoning_item() {
    let f = Fake::new(json!({"turns": [[
        msg_start("m1", None), thinking_start("m1", 0),
        delta("m1", 0, json!({"type": "thinking_delta", "thinking": "Let me "}), None),
        delta("m1", 0, json!({"type": "thinking_delta", "thinking": "see"}), None),
        delta("m1", 0, json!({"type": "thinking_delta", "thinking": ""}), None),
        block_stop("m1", 0, None), text_start("m1", 1, None), text_delta("m1", 1, "ok", None), block_stop("m1", 1, None), result_ok()]]}));
    let mut s = f.start();
    s.turn("run-1", "hi");
    let evs = s.until_end();
    assert_eq!(evs[0], ProviderEvent::ItemStarted { run: run("run-1"), item: "m1:0".into(), parent: None, kind: ItemKind::Reasoning });
    assert_eq!(evs[1], ProviderEvent::ItemDelta { run: run("run-1"), item: "m1:0".into(), text: "Let me ".into() });
    assert_eq!(evs[2], ProviderEvent::ItemDelta { run: run("run-1"), item: "m1:0".into(), text: "see".into() });
    // The empty delta of a hidden thinking block is not an event.
    assert_eq!(evs[3], ProviderEvent::ItemCompleted { run: run("run-1"), item: "m1:0".into(), status: ItemStatus::Completed, output: None });
    assert_eq!(evs[4], ProviderEvent::ItemStarted { run: run("run-1"), item: "m1:1".into(), parent: None, kind: ItemKind::AssistantText });
}

#[test]
fn a_tool_call_starts_with_its_input_and_completes_with_its_output() {
    let f = Fake::new(json!({"turns": [[
        msg_start("m1", None),
        block_start("m1", 0, json!({"type": "tool_use", "id": "tu1", "name": "Grep", "input": {}}), None),
        delta("m1", 0, json!({"type": "input_json_delta", "partial_json": "{\"pattern\":"}), None),
        tool_use("m1", "tu1", "Grep", json!({"pattern": "h1"}), None),
        block_stop("m1", 0, None),
        tool_result("tu1", json!("1:<h1>Hi</h1>"), false, None),
        tool_use("m2", "tu2", "Read", json!({"file_path": "/nope"}), None),
        tool_result("tu2", json!([{"type": "text", "text": "no such file"}]), true, None),
        result_ok()]]}));
    let mut s = f.start();
    s.turn("run-1", "hi");
    let evs = s.until_end();
    assert_eq!(evs[0], ProviderEvent::ItemStarted { run: run("run-1"), item: "tu1".into(), parent: None, kind: ItemKind::ToolCall { name: "Grep".into(), input: r#"{"pattern":"h1"}"#.into() } });
    assert_eq!(evs[1], ProviderEvent::ItemCompleted { run: run("run-1"), item: "tu1".into(), status: ItemStatus::Completed, output: Some("1:<h1>Hi</h1>".into()) });
    assert_eq!(evs[2], ProviderEvent::ItemStarted { run: run("run-1"), item: "tu2".into(), parent: None, kind: ItemKind::ToolCall { name: "Read".into(), input: r#"{"file_path":"/nope"}"#.into() } });
    assert_eq!(evs[3], ProviderEvent::ItemCompleted { run: run("run-1"), item: "tu2".into(), status: ItemStatus::Failed, output: Some("no such file".into()) });
    assert!(matches!(evs[4], ProviderEvent::RunCompleted { .. }));
}

#[test]
fn edit_write_and_notebook_tools_are_file_change_items_with_workspace_relative_paths() {
    let f = Fake::new(json!({"turns": [[
        tool_use("m1", "e1", "Edit", json!({"file_path": "WORK/src/a.html", "old_string": "a", "new_string": "b"}), None),
        tool_result("e1", json!("updated"), false, None),
        tool_use("m2", "w1", "Write", json!({"file_path": "/elsewhere/b.txt", "content": "x"}), None),
        tool_use("m3", "n1", "NotebookEdit", json!({"notebook_path": "WORK/nb.ipynb"}), None),
        result_ok()]]}));
    // The path of the workspace is only known to the test: put it into the scenario.
    let text = std::fs::read_to_string(f.dir.0.join("scenario.json")).unwrap().replace("WORK", &f.work.to_string_lossy());
    std::fs::write(f.dir.0.join("scenario.json"), text).unwrap();
    let mut s = f.start();
    s.turn("run-1", "hi");
    let evs = s.until_end();
    assert_eq!(evs[0], ProviderEvent::ItemStarted { run: run("run-1"), item: "e1".into(), parent: None, kind: ItemKind::FileChange { path: "src/a.html".into(), summary: "Edited the file".into() } });
    assert_eq!(evs[1], ProviderEvent::ItemCompleted { run: run("run-1"), item: "e1".into(), status: ItemStatus::Completed, output: Some("updated".into()) });
    assert!(matches!(&evs[2], ProviderEvent::ItemStarted { kind: ItemKind::FileChange { path, .. }, .. } if path == "/elsewhere/b.txt"), "{:?}", evs[2]);
    assert!(matches!(&evs[3], ProviderEvent::ItemStarted { kind: ItemKind::FileChange { path, summary }, .. } if path == "nb.ipynb" && summary.contains("notebook")), "{:?}", evs[3]);
}

#[test]
fn a_subagent_nests_what_runs_under_its_tool_use_id() {
    let f = Fake::new(json!({"turns": [[
        tool_use("m1", "ag1", "Agent", json!({"subagent_type": "Explore", "description": "look around", "prompt": "p"}), None),
        // everything with parent_tool_use_id = "ag1" is the subagent's (sdk.d.ts:6483)
        msg_start("sub1", Some("ag1")), text_start("sub1", 0, Some("ag1")), text_delta("sub1", 0, "found it", Some("ag1")), block_stop("sub1", 0, Some("ag1")),
        tool_use("sub2", "g1", "Grep", json!({"pattern": "x"}), Some("ag1")),
        tool_result("g1", json!("hit"), false, Some("ag1")),
        tool_result("ag1", json!([{"type": "text", "text": "report"}]), false, None),
        result_ok()]]}));
    let mut s = f.start();
    s.turn("run-1", "hi");
    let evs = s.until_end();
    assert_eq!(evs[0], ProviderEvent::ItemStarted { run: run("run-1"), item: "ag1".into(), parent: None, kind: ItemKind::Subagent { name: "Explore".into() } });
    assert_eq!(evs[1], ProviderEvent::ItemStarted { run: run("run-1"), item: "sub1:0".into(), parent: Some("ag1".into()), kind: ItemKind::AssistantText });
    assert!(matches!(&evs[2], ProviderEvent::ItemDelta { text, .. } if text == "found it"));
    assert!(matches!(&evs[3], ProviderEvent::ItemCompleted { item, .. } if item == "sub1:0"));
    assert_eq!(evs[4], ProviderEvent::ItemStarted { run: run("run-1"), item: "g1".into(), parent: Some("ag1".into()), kind: ItemKind::ToolCall { name: "Grep".into(), input: r#"{"pattern":"x"}"#.into() } });
    assert!(matches!(&evs[5], ProviderEvent::ItemCompleted { item, output, .. } if item == "g1" && output.as_deref() == Some("hit")));
    assert_eq!(evs[6], ProviderEvent::ItemCompleted { run: run("run-1"), item: "ag1".into(), status: ItemStatus::Completed, output: Some("report".into()) });
}

/// A Bash call that asks, then goes on by the answer.
fn bash_ask_scenario() -> Value {
    json!({"turns": [[
        tool_use("m1", "tu-1", "Bash", json!({"command": "ls -la"}), None),
        ask("p1", {
            let mut r = can_use_tool("Bash", json!({"command": "ls -la"}));
            // sdk.d.ts:2852 PermissionUpdate; the CLI's suggestion for "don't ask again"
            r["permission_suggestions"] = json!([{"type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": "ls:*"}], "behavior": "allow", "destination": "localSettings"}, {"type": "setMode", "mode": "acceptEdits", "destination": "session"}]);
            r
        },
            vec![tool_result("tu-1", json!("listing"), false, None)],
            vec![tool_result("tu-1", json!("The user declined"), true, None)]),
        result_ok()]]})
}

fn decide_bash(decision: Decision) -> (Vec<ProviderEvent>, Value) {
    let f = Fake::new(bash_ask_scenario());
    let mut s = f.start();
    s.turn("run-1", "list");
    let (before, id, kind) = s.until_request();
    assert!(matches!(&before[0], ProviderEvent::ItemStarted { kind: ItemKind::ToolCall { name, .. }, .. } if name == "Bash"));
    assert_eq!(id, "p1");
    assert_eq!(kind, RuntimeRequestKind::CommandApproval { command: "ls -la".into() });
    s.session.respond(&id, &RequestResponse::Decision { decision });
    let rest = s.until_end();
    (rest, f.wait_answer("p1"))
}

#[test]
fn can_use_tool_accept_answers_allow_with_the_original_input() {
    let (rest, answer) = decide_bash(Decision::Accept);
    assert_eq!(answer["subtype"], "success");
    assert_eq!(answer["response"]["behavior"], "allow");
    assert_eq!(answer["response"]["updatedInput"], json!({"command": "ls -la"}));
    assert!(answer["response"].get("updatedPermissions").is_none());
    assert!(matches!(&rest[0], ProviderEvent::ItemCompleted { status: ItemStatus::Completed, output, .. } if output.as_deref() == Some("listing")));
    assert!(matches!(rest.last(), Some(ProviderEvent::RunCompleted { .. })));
}

#[test]
fn can_use_tool_decline_answers_deny_with_a_message_and_no_interrupt() {
    let (rest, answer) = decide_bash(Decision::Decline);
    assert_eq!(answer["response"]["behavior"], "deny");
    assert_eq!(answer["response"]["message"], "User declined tool execution.");
    assert!(answer["response"].get("interrupt").is_none());
    assert!(matches!(&rest[0], ProviderEvent::ItemCompleted { status: ItemStatus::Failed, .. }));
}

#[test]
fn can_use_tool_accept_for_session_sends_the_suggestions_to_the_session_destination() {
    let (_, answer) = decide_bash(Decision::AcceptForSession);
    assert_eq!(answer["response"]["behavior"], "allow");
    // the addRules suggestion moves to "session"; the setMode one is dropped (Studio owns the mode)
    assert_eq!(
        answer["response"]["updatedPermissions"],
        json!([{"type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": "ls:*"}], "behavior": "allow", "destination": "session"}])
    );
}

#[test]
fn accept_for_session_without_suggestions_allows_the_whole_tool_for_the_session() {
    let f = Fake::new(json!({"turns": [[ask("p1", can_use_tool("WebFetch", json!({"url": "https://example.com"})), vec![], vec![]), result_ok()]]}));
    let mut s = f.start();
    s.turn("run-1", "go");
    let (_, id, kind) = s.until_request();
    assert_eq!(kind, RuntimeRequestKind::Permission { what: "WebFetch: https://example.com".into() });
    s.session.respond(&id, &RequestResponse::Decision { decision: Decision::AcceptForSession });
    s.until_end();
    assert_eq!(f.wait_answer("p1")["response"]["updatedPermissions"], json!([{"type": "addRules", "rules": [{"toolName": "WebFetch"}], "behavior": "allow", "destination": "session"}]));
}

#[test]
fn a_suppressed_always_allow_is_not_remembered() {
    let mut req = can_use_tool("Bash", json!({"command": "rm x"}));
    req["suppress_always_allow_rule"] = json!(true); // sdk.d.ts:5622 ff.
    let f = Fake::new(json!({"turns": [[ask("p1", req, vec![], vec![]), result_ok()]]}));
    let mut s = f.start();
    s.turn("run-1", "go");
    let (_, id, _) = s.until_request();
    s.session.respond(&id, &RequestResponse::Decision { decision: Decision::AcceptForSession });
    s.until_end();
    assert!(f.wait_answer("p1")["response"].get("updatedPermissions").is_none());
}

#[test]
fn can_use_tool_cancel_denies_and_interrupts() {
    // deny with interrupt:true makes the CLI abort the turn (sdk.d.ts PermissionResult.interrupt); the fake does it by script.
    let aborted = result_with(json!({"subtype": "error_during_execution", "terminal_reason": "aborted_tools", "errors": ["interrupted"]}));
    let f = Fake::new(json!({"turns": [[ask("p1", can_use_tool("Bash", json!({"command": "ls"})), vec![], vec![aborted])]]}));
    let mut s = f.start();
    s.turn("run-1", "go");
    let (_, id, _) = s.until_request();
    s.session.respond(&id, &RequestResponse::Decision { decision: Decision::Cancel });
    let answer = f.wait_answer("p1");
    assert_eq!(answer["response"]["behavior"], "deny");
    assert_eq!(answer["response"]["interrupt"], true);
    assert_eq!(answer["response"]["message"], "User cancelled tool execution.");
    assert!(matches!(s.until_end().last(), Some(ProviderEvent::RunInterrupted { .. })));
}

#[test]
fn requests_are_classified_by_the_tool() {
    let f = Fake::new(json!({"turns": [[
        ask("p-edit", can_use_tool("Edit", json!({"file_path": "WORK/index.html", "old_string": "a", "new_string": "b"})), vec![], vec![]),
        ask("p-write", { let mut r = can_use_tool("Write", json!({"file_path": "WORK/b.txt", "content": "x"})); r["title"] = json!("Create b.txt"); r }, vec![], vec![]),
        ask("p-mcp", { let mut r = can_use_tool("mcp__studio__screenshot", json!({})); r["title"] = json!("Take a screenshot"); r }, vec![], vec![]),
        result_ok()]]}));
    let text = std::fs::read_to_string(f.dir.0.join("scenario.json")).unwrap().replace("WORK", &f.work.to_string_lossy());
    std::fs::write(f.dir.0.join("scenario.json"), text).unwrap();
    let mut s = f.start();
    s.turn("run-1", "go");
    let accept = RequestResponse::Decision { decision: Decision::Accept };
    let (_, id, kind) = s.until_request();
    assert_eq!(kind, RuntimeRequestKind::FileChangeApproval { path: "index.html".into(), summary: "Edit index.html".into() });
    s.session.respond(&id, &accept);
    let (_, id, kind) = s.until_request();
    assert_eq!(kind, RuntimeRequestKind::FileChangeApproval { path: "b.txt".into(), summary: "Create b.txt".into() });
    s.session.respond(&id, &accept);
    let (_, id, kind) = s.until_request();
    assert_eq!(kind, RuntimeRequestKind::Permission { what: "Take a screenshot".into() });
    s.session.respond(&id, &accept);
    s.until_end();
}

#[test]
fn ask_user_question_is_answered_through_updated_input() {
    let input = json!({"questions": [
        {"question": "Which colour?", "header": "Colour", "options": [{"label": "Red", "description": ""}, {"label": "Blue", "description": ""}], "multiSelect": false},
        {"question": "Which sizes?", "header": "Size", "options": [{"label": "S"}, {"label": "M"}], "multiSelect": true}]});
    let f = Fake::new(json!({"turns": [[ask("q1", can_use_tool("AskUserQuestion", input.clone()), vec![], vec![]), result_ok()]]}));
    let mut s = f.start();
    s.turn("run-1", "go");
    // Both questions arrive together, under the one request id the CLI gave.
    let (_, id, kind) = s.until_request();
    let RuntimeRequestKind::UserQuestion { questions } = &kind else { panic!("{kind:?}") };
    assert_eq!(id, "q1");
    assert_eq!(
        questions,
        &vec![
            Question { id: "q1".into(), header: "Colour".into(), question: "Which colour?".into(), options: vec![QuestionOption { label: "Red".into(), description: "".into() }, QuestionOption { label: "Blue".into(), description: "".into() }], multi_select: false },
            Question { id: "q2".into(), header: "Size".into(), question: "Which sizes?".into(), options: vec![QuestionOption { label: "S".into(), description: "".into() }, QuestionOption { label: "M".into(), description: "".into() }], multi_select: true },
        ]
    );
    assert!(f.answers().is_empty());
    s.session.respond(&id, &RequestResponse::Answers { answers: [("q1".to_string(), vec!["Blue".to_string()]), ("q2".to_string(), vec!["S".to_string(), "M".to_string()])].into() });
    s.until_end();
    let answer = f.wait_answer("q1");
    assert_eq!(answer["response"]["behavior"], "allow");
    assert_eq!(answer["response"]["updatedInput"]["answers"], json!({"Which colour?": "Blue", "Which sizes?": "S, M"}));
    assert_eq!(answer["response"]["updatedInput"]["questions"], input["questions"]);
}

#[test]
fn a_declined_question_is_denied() {
    let input = json!({"questions": [{"question": "Sure?", "options": [{"label": "Yes"}]}]});
    let f = Fake::new(json!({"turns": [[ask("q1", can_use_tool("AskUserQuestion", input), vec![], vec![]), result_ok()]]}));
    let mut s = f.start();
    s.turn("run-1", "go");
    let (_, id, _) = s.until_request();
    s.session.respond(&id, &RequestResponse::Decision { decision: Decision::Decline });
    s.until_end();
    assert_eq!(f.wait_answer("q1")["response"]["behavior"], "deny");
}

#[test]
fn a_request_the_cli_withdrew_is_not_answered_late() {
    // query.py:714-718: control_cancel_request; the CLI has dropped the request, no answer is due.
    let f = Fake::new(json!({"turns": [[
        emit(json!({"type": "control_request", "request_id": "c1", "request": can_use_tool("Bash", json!({"command": "ls"}))})),
        {"sleep": 0.4}, {"cancel": "c1"}, {"until": "user"}, result_ok()]]}));
    let mut s = f.start();
    s.turn("run-1", "go");
    let (_, id, _) = s.until_request();
    std::thread::sleep(Duration::from_millis(1200));
    s.session.respond(&id, &RequestResponse::Decision { decision: Decision::Accept });
    s.session.steer("go on").unwrap();
    s.until_end();
    assert!(f.inputs().iter().all(|m| m["type"] != "control_response"), "{:?}", f.inputs());
}

#[test]
fn interrupt_sends_the_control_request_and_the_aborted_result_ends_the_run() {
    let f = Fake::new(json!({"turns": [
        [msg_start("m1", None), text_start("m1", 0, None), text_delta("m1", 0, "working", None), {"until": "interrupt"},
         result_with(json!({"subtype": "error_during_execution", "terminal_reason": "aborted_streaming", "errors": ["Request was interrupted"]}))],
        hello_turn()]}));
    let mut s = f.start();
    s.turn("run-1", "long");
    s.until(|e| matches!(e, ProviderEvent::ItemDelta { .. }));
    s.session.interrupt();
    let evs = s.until_end();
    // The open item is closed, then the run ends as interrupted (a stopped turn is not a failure).
    assert!(matches!(&evs[0], ProviderEvent::ItemCompleted { run, .. } if run == "run-1"), "{evs:?}");
    assert!(matches!(evs.last(), Some(ProviderEvent::RunInterrupted { run }) if run == "run-1"), "{evs:?}");
    assert_eq!(f.control_requests("interrupt").len(), 1);
    // The session is still usable and the next result belongs to the next run.
    s.turn("run-2", "again");
    let evs = s.until_end();
    assert!(matches!(evs.last(), Some(ProviderEvent::RunCompleted { run, .. }) if run == "run-2"), "{evs:?}");
    // An interrupt with nothing running sends nothing.
    s.session.interrupt();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(f.control_requests("interrupt").len(), 1);
}

#[test]
fn a_late_result_of_an_interrupted_run_is_not_taken_for_the_next_one() {
    // The fake answers the interrupt only after it has read the next user message.
    let f = Fake::new(json!({"turns": [
        [msg_start("m1", None), text_start("m1", 0, None), {"until": "interrupt"}, {"sleep": 0.3},
         emit(json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "terminal_reason": "aborted_streaming", "usage": {}, "user_message_uuids": ["$UUID"]}))],
        [msg_start("m2", None), text_start("m2", 0, None), text_delta("m2", 0, "second", None), block_stop("m2", 0, None), result_ok()]]}));
    let mut s = f.start();
    s.turn("run-1", "long");
    s.until(|e| matches!(e, ProviderEvent::ItemStarted { .. }));
    s.session.interrupt();
    s.turn("run-2", "next");
    let evs = s.until(|e| matches!(e, ProviderEvent::RunCompleted { run, .. } if run == "run-2"));
    let ends: Vec<&ProviderEvent> = evs.iter().filter(|e| matches!(e, ProviderEvent::RunCompleted { .. } | ProviderEvent::RunInterrupted { .. })).collect();
    assert!(matches!(ends[0], ProviderEvent::RunInterrupted { run } if run == "run-1"), "{evs:?}");
    assert!(evs.iter().any(|e| matches!(e, ProviderEvent::ItemDelta { run, text, .. } if run == "run-2" && text == "second")));
}

#[test]
fn a_steer_is_a_user_message_with_priority_next_written_while_the_turn_runs() {
    let f = Fake::new(json!({"turns": [[
        msg_start("m1", None), text_start("m1", 0, None), text_delta("m1", 0, "start", None), {"until": "user"},
        text_delta("m1", 0, " and more", None), block_stop("m1", 0, None), result_ok()]]}));
    let mut s = f.start();
    // Nothing runs yet: a steer has nothing to join.
    assert!(s.session.steer("too early").unwrap_err().contains("no turn"));
    s.turn("run-1", "go");
    s.until(|e| matches!(e, ProviderEvent::ItemDelta { .. }));
    s.session.steer("also do X").unwrap();
    let evs = s.until_end();
    assert!(evs.iter().any(|e| matches!(e, ProviderEvent::ItemDelta { text, .. } if text == " and more")));
    assert!(matches!(evs.last(), Some(ProviderEvent::RunCompleted { run, .. }) if run == "run-1"));
    let steered = f.records().into_iter().find_map(|r| r.get("steered").cloned()).expect("the fake read the steer");
    assert_eq!(steered["message"]["content"], "also do X");
    assert_eq!(steered["priority"], "next");
    assert_eq!(steered["type"], "user");
}

#[test]
fn set_model_and_effort_are_control_requests_sent_on_change() {
    let f = Fake::new(json!({"turns": [[]]}));
    let mut ctx = f.ctx();
    ctx.model = Some("haiku".into());
    let mut s = f.start_with(ctx);
    s.session.set_model(Some("haiku"), None); // no change
    s.session.set_model(Some("opus"), Some("high"));
    let models = f.wait_control("set_model", 1);
    assert_eq!(models[0]["model"], "opus");
    let flags = f.wait_control("apply_flag_settings", 1);
    assert_eq!(flags[0]["settings"], json!({"effortLevel": "high"}));
    s.session.set_model(None, None);
    let models = f.wait_control("set_model", 2);
    assert_eq!(models[1]["model"], Value::Null);
    assert_eq!(f.wait_control("apply_flag_settings", 2)[1]["settings"], json!({"effortLevel": null}));
    assert_eq!(f.control_requests("set_model").len(), 2);
}

#[test]
fn set_mode_is_a_set_permission_mode_request_and_full_access_needs_the_flag_at_start() {
    // Not started in full access: it cannot enter bypassPermissions, the host accepts instead (acceptEdits).
    let f = Fake::new(json!({"turns": [[]]}));
    let mut s = f.start();
    s.session.set_mode(RuntimeMode::AutoAcceptEdits);
    assert_eq!(f.wait_control("set_permission_mode", 1)[0]["mode"], "acceptEdits");
    s.session.set_mode(RuntimeMode::Auto); // the same CLI mode: nothing to send
    s.session.set_mode(RuntimeMode::FullAccess); // not allowed at start: still acceptEdits
    s.session.set_mode(RuntimeMode::ApprovalRequired);
    let modes: Vec<Value> = f.wait_control("set_permission_mode", 2).iter().map(|r| r["mode"].clone()).collect();
    assert_eq!(modes, vec![json!("acceptEdits"), json!("default")]);

    // Started in full access: the CLI has the dangerous flag and may switch.
    let g = Fake::new(json!({"turns": [[]]}));
    let mut ctx = g.ctx();
    ctx.mode = RuntimeMode::FullAccess;
    let mut s = g.start_with(ctx);
    s.session.set_mode(RuntimeMode::AutoAcceptEdits);
    s.session.set_mode(RuntimeMode::FullAccess);
    let modes: Vec<Value> = g.wait_control("set_permission_mode", 2).iter().map(|r| r["mode"].clone()).collect();
    assert_eq!(modes, vec![json!("acceptEdits"), json!("bypassPermissions")]);
}

#[test]
fn an_error_result_fails_the_run_in_plain_words() {
    for (extra, expect) in [
        (json!({"subtype": "error_max_turns"}), "turn limit"),
        (json!({"subtype": "error_max_budget_usd"}), "spending limit"),
        (json!({"subtype": "error_during_execution", "errors": ["tool crashed"]}), "tool crashed"),
        // sdk.d.ts / query.py:160-176: an API failure arrives as subtype success with is_error set
        (json!({"subtype": "success", "result": "API Error: overloaded"}), "overloaded"),
    ] {
        let f = Fake::new(json!({"turns": [[result_with(extra.clone())]]}));
        let mut s = f.start();
        s.turn("run-1", "go");
        let evs = s.until_end();
        match evs.last().unwrap() {
            ProviderEvent::RunFailed { run, message } => {
                assert_eq!(run, "run-1");
                assert!(message.contains(expect), "{extra}: {message}");
            }
            other => panic!("{extra}: {other:?}"),
        }
    }
}

#[test]
fn the_process_dying_mid_turn_fails_the_run_and_closes_the_session() {
    let f = Fake::new(json!({"turns": [[msg_start("m1", None), text_start("m1", 0, None), {"stderr": "Error: not signed in"}, {"exit": 3}]]}));
    let mut s = f.start();
    s.turn("run-1", "go");
    let evs = s.until(is_failed);
    match evs.last().unwrap() {
        // The session itself died; the orchestrator turns this into the run's failure.
        ProviderEvent::SessionFailed { message, resume_rejected } => {
            assert!(!resume_rejected);
            assert!(message.contains("exit status 3") && message.contains("not signed in"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert!(s.closed(), "the events channel stays open after the process died");
    assert!(s.session.send_turn(&run("run-2"), "again").is_err());
    assert!(s.session.steer("x").is_err());
}

#[test]
fn a_refused_resume_is_reported_as_one() {
    let f = Fake::new(json!({"init_on": "never", "turns": [[{"stderr": "No conversation found with session ID: OLD-1"}, {"exit": 1}]]}));
    let mut s = f.start_with(SessionContext { resume_session_id: Some("OLD-1".into()), ..f.ctx() });
    s.turn("run-1", "go");
    let evs = s.until(is_failed);
    assert!(matches!(evs.last(), Some(ProviderEvent::SessionFailed { resume_rejected: true, .. })), "{evs:?}");
}

#[test]
fn a_garbage_line_fails_the_run_once_and_the_session_goes_on() {
    let f = Fake::new(json!({"turns": [
        [msg_start("m1", None), {"raw": "this is not json"}, text_start("m1", 0, None), text_delta("m1", 0, "late", None), result_ok()],
        hello_turn()]}));
    let stats = f.factory.stats();
    let mut s = f.start();
    s.turn("run-1", "go");
    let evs = s.until(is_failed);
    assert!(matches!(evs.last(), Some(ProviderEvent::RunFailed { run, message }) if run == "run-1" && message.contains("could not read")), "{evs:?}");
    s.turn("run-2", "again");
    // The rest of run 1 (and its own result) is swallowed; run 2 completes alone.
    let evs = s.until_end();
    assert!(evs.iter().all(|e| !matches!(e, ProviderEvent::RunCompleted { run, .. } if run == "run-1")), "{evs:?}");
    assert!(matches!(evs.last(), Some(ProviderEvent::RunCompleted { run, .. }) if run == "run-2"), "{evs:?}");
    assert_eq!(stats.malformed_lines.load(Ordering::SeqCst), 1);
}

#[test]
fn unknown_messages_are_counted_and_an_unknown_control_request_gets_an_error_answer() {
    let f = Fake::new(json!({"turns": [[
        emit(json!({"type": "rate_limit_event", "info": {}})),
        emit(json!({"type": "system", "subtype": "task_started"})),
        emit(json!({"type": "something_new"})),
        // query.py:962 and 983: any subtype this host does not handle gets an error response
        ask("h1", json!({"subtype": "hook_callback", "callback_id": "c1", "input": {}}), vec![], vec![]),
        emit(json!({"type": "keep_alive"})),
        result_ok()]]}));
    let stats = f.factory.stats();
    let mut s = f.start();
    s.turn("run-1", "go");
    let evs = s.until_end();
    assert!(matches!(evs.last(), Some(ProviderEvent::RunCompleted { .. })), "{evs:?}");
    let answer = f.wait_answer("h1");
    assert_eq!(answer["subtype"], "error");
    assert!(answer["error"].as_str().unwrap().contains("hook_callback"));
    assert_eq!(stats.unknown_control_requests.load(Ordering::SeqCst), 1);
    assert_eq!(stats.ignored_messages.load(Ordering::SeqCst), 4);
}

#[test]
fn shutdown_closes_stdin_leaves_no_child_and_closes_the_channel() {
    let f = Fake::new(json!({"turns": [hello_turn()]}));
    let mut s = f.start();
    let pid = f.starts()[0]["pid"].as_i64().unwrap();
    assert!(pid_alive(pid));
    s.turn("run-1", "hi");
    s.until_end();
    s.session.shutdown();
    wait_gone(pid);
    assert!(f.wait_records("the end of input", |r| r.iter().any(|x| x["eof"] == true)).len() > 1, "the CLI did not see stdin close");
    assert!(s.closed());
    assert!(s.session.send_turn(&run("run-2"), "x").is_err());
}

#[test]
fn shutdown_kills_a_child_that_does_not_leave() {
    let f = Fake::new(json!({"turns": [[msg_start("m1", None), text_start("m1", 0, None), {"sleep": 60}]]}));
    let mut s = f.start();
    let pid = f.starts()[0]["pid"].as_i64().unwrap();
    s.turn("run-1", "hang");
    s.until(|e| matches!(e, ProviderEvent::ItemStarted { .. }));
    let t0 = Instant::now();
    s.session.shutdown();
    assert!(t0.elapsed() < Duration::from_secs(5), "shutdown took {:?}", t0.elapsed());
    wait_gone(pid);
    // Shutting down is not the process dying: no failure event follows.
    while let Ok(e) = s.rx.try_recv() {
        assert!(!is_failed(&e), "{e:?}");
    }
}

#[test]
fn dropping_a_session_stops_its_child() {
    let f = Fake::new(json!({"turns": [[]]}));
    let s = f.start();
    let pid = f.starts()[0]["pid"].as_i64().unwrap();
    drop(s);
    wait_gone(pid);
}

#[test]
fn a_program_that_is_missing_is_a_plain_error() {
    // A factory only for this test: it runs nothing (the path does not exist).
    let dir = Temp::new();
    let factory = ClaudeFactory::new(dir.0.join("no-such-claude"), dir.0.join("cfg"));
    let err = factory.start(SessionContext { thread: "t".into(), cwd: dir.0.to_string_lossy().into_owned(), model: None, effort: None, mode: RuntimeMode::default(), mcp_servers: vec![], resume_session_id: None }).err().expect("must fail");
    assert!(err.contains("could not be started"), "{err}");
}

// ---- through the real orchestrator ------------------------------------------------------------

fn orchestrator(dir: &Path, f: &Fake) -> Orchestrator {
    let mut opts = Options::new(dir.join("data"));
    opts.checkpoints = false;
    Orchestrator::open(opts, vec![("claude_code".to_string(), f.factory.clone() as Factory)]).unwrap()
}

fn create(o: &Orchestrator, f: &Fake, mode: RuntimeMode) {
    o.dispatch(Envelope::new(
        "create",
        "t1",
        Command::CreateThread { workspace: "ws-1".into(), cwd: f.work.to_string_lossy().into_owned(), provider: "claude_code".into(), title: None, model: Some("haiku".into()), effort: None, mode },
    ))
    .unwrap();
}

fn send(o: &Orchestrator, id: &str, text: &str) {
    o.dispatch(Envelope::new(format!("cmd-{id}"), "t1", Command::SendMessage { message_id: id.into(), text: text.into() })).unwrap();
}

fn wait(o: &Orchestrator, what: &str, f: impl Fn(&ThreadProjection) -> bool) -> ThreadProjection {
    o.wait_for("t1", T, f).unwrap_or_else(|| panic!("timed out waiting for {what}: {:?}", o.projection("t1").map(|p| (p.status, p.runs, p.pending))))
}

fn idle(o: &Orchestrator, runs: usize) -> ThreadProjection {
    wait(o, "idle", |p| p.status == ThreadStatus::Idle && p.active_run().is_none() && p.runs.len() >= runs)
}

#[test]
fn orchestrator_send_stream_complete_and_remember_the_session() {
    let f = Fake::new(json!({"init_on": "first_user", "session_id": "SESS-9", "turns": [hello_turn()]}));
    let o = orchestrator(&f.dir.0, &f);
    create(&o, &f, RuntimeMode::ApprovalRequired);
    send(&o, "m1", "hi there");
    let p = idle(&o, 1);
    assert_eq!(p.runs[0].status, RunStatus::Completed);
    assert_eq!(p.runs[0].usage, Some(Usage { cost_usd: Some(0.01), ..Usage::tokens(96, 9) }));
    assert_eq!(p.provider_session_id.as_deref(), Some("SESS-9"));
    let texts: Vec<String> = p.items.iter().filter_map(|i| if let ItemBody::AssistantText { text, .. } = &i.body { Some(text.clone()) } else { None }).collect();
    assert_eq!(texts, vec!["Hello"]);
    // A second message goes to the same process: one start only.
    send(&o, "m2", "more");
    idle(&o, 2);
    assert_eq!(f.starts().len(), 1);
    assert_eq!(f.inputs().iter().filter(|m| m["type"] == "user").count(), 2);
}

#[test]
fn orchestrator_approval_round_trip() {
    let f = Fake::new(bash_ask_scenario());
    let o = orchestrator(&f.dir.0, &f);
    create(&o, &f, RuntimeMode::ApprovalRequired);
    send(&o, "m1", "list the files");
    let p = wait(&o, "a pending request", |p| !p.pending.is_empty());
    assert_eq!(p.status, ThreadStatus::WaitingForUser);
    assert_eq!(p.pending[0].request, RuntimeRequestKind::CommandApproval { command: "ls -la".into() });
    let id = p.pending[0].request_id.clone();
    o.dispatch(Envelope::new("ok", "t1", Command::RespondToRequest { request_id: id, response: RequestResponse::Decision { decision: Decision::Accept } })).unwrap();
    let p = idle(&o, 1);
    assert_eq!(p.runs[0].status, RunStatus::Completed);
    assert_eq!(f.wait_answer("p1")["response"]["behavior"], "allow");
    let tool = p.items.iter().find_map(|i| if let ItemBody::ToolCall { name, status, output, .. } = &i.body { Some((name.clone(), *status, output.clone())) } else { None }).unwrap();
    assert_eq!(tool, ("Bash".to_string(), ItemStatus::Completed, "listing".to_string()));
}

#[test]
fn orchestrator_auto_mode_answers_commands_itself() {
    // Auto: the CLI runs acceptEdits and asks about Bash; the orchestrator accepts for the person.
    let f = Fake::new(bash_ask_scenario());
    let o = orchestrator(&f.dir.0, &f);
    create(&o, &f, RuntimeMode::Auto);
    send(&o, "m1", "list the files");
    let p = idle(&o, 1);
    assert_eq!(p.runs[0].status, RunStatus::Completed);
    assert_eq!(f.wait_answer("p1")["response"]["behavior"], "allow");
    let argv = f.argv();
    assert_eq!(argv[argv.iter().position(|a| a == "--permission-mode").unwrap() + 1], "acceptEdits");
}

#[test]
fn orchestrator_restart_resumes_with_the_stored_session_id() {
    let f = Fake::new(json!({"init_on": "first_user", "session_id": "SESS-1", "turns": [hello_turn()]}));
    let o = orchestrator(&f.dir.0, &f);
    create(&o, &f, RuntimeMode::ApprovalRequired);
    send(&o, "m1", "first");
    idle(&o, 1);
    let pids: Vec<i64> = f.starts().iter().map(|s| s["pid"].as_i64().unwrap()).collect();
    drop(o);
    // Dropping the orchestrator ends its sessions: the child is gone.
    for pid in &pids {
        wait_gone(*pid);
    }
    let o = orchestrator(&f.dir.0, &f);
    assert_eq!(o.projection("t1").unwrap().provider_session_id.as_deref(), Some("SESS-1"));
    send(&o, "m2", "second");
    idle(&o, 2);
    let starts = f.wait_records("the second start", |r| r.iter().filter(|x| x.get("start").is_some()).count() >= 2);
    let argvs: Vec<String> = starts.iter().filter_map(|r| r.get("start")).map(|s| s["argv"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect::<Vec<_>>().join(" ")).collect();
    assert!(!argvs[0].contains("--resume"), "{}", argvs[0]);
    assert!(argvs[1].contains("--resume SESS-1"), "{}", argvs[1]);
}

// ---- live (never run by default) -----------------------------------------------------------------

/// Runs the user's real `claude` once (haiku, one trivial prompt, one turn). A few cents.
/// `PYRO_LIVE_CLAUDE=1 cargo test -p pyro-studio --test threads_claude live_claude_smoke -- --ignored --nocapture`
#[test]
#[ignore = "runs the real claude CLI (a few cents)"]
fn live_claude_smoke() {
    if std::env::var("PYRO_LIVE_CLAUDE").as_deref() != Ok("1") {
        eprintln!("set PYRO_LIVE_CLAUDE=1 to run the real claude");
        return;
    }
    let dir = Temp::new();
    let factory = ClaudeFactory::from_path(dir.0.join("cfg")).expect("claude is not installed").with_args(["--max-turns".to_string(), "1".to_string()]);
    let h = factory
        .start(SessionContext { thread: "live".into(), cwd: dir.0.to_string_lossy().into_owned(), model: Some("haiku".into()), effort: None, mode: RuntimeMode::ApprovalRequired, mcp_servers: vec![], resume_session_id: None })
        .expect("claude did not start");
    let mut s = Sess { session: h.session, rx: h.events };
    s.turn("run-1", "Reply with the single word: ok");
    let end = Instant::now() + Duration::from_secs(120);
    let mut text = String::new();
    loop {
        let left = end.saturating_duration_since(Instant::now());
        match s.rx.recv_timeout(left).expect("no end of run within two minutes") {
            ProviderEvent::ItemDelta { text: t, .. } => text.push_str(&t),
            ProviderEvent::RunCompleted { usage, .. } => {
                eprintln!("text: {text:?}, usage: {usage:?}");
                break;
            }
            ProviderEvent::RunFailed { message, .. } => panic!("the run failed: {message}"),
            _ => {}
        }
    }
    assert!(text.to_lowercase().contains("ok"), "{text:?}");
    s.session.shutdown();
}
