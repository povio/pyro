//! The Codex adapter against a fake `codex app-server` (tests/fixtures/threads_codex/fake_app_server.py,
//! a python3 script that plays a scripted transcript). No real codex, no network, no screen.
//! Every wait has a timeout. Set CODEX_TEST_KEEP=1 to keep the temp folders (their log.jsonl
//! files can be checked against the generated JSON Schema with validate_schema.py).
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pyro_studio::threads::providers::codex::{mcp_config_args, CodexFactory};
use pyro_studio::threads::*;
use serde_json::{json, Value};

static NEXT: AtomicU32 = AtomicU32::new(0);
const T: Duration = Duration::from_secs(10);

struct Temp(PathBuf);

impl Temp {
    fn new() -> Temp {
        let dir = std::env::temp_dir().join(format!("pst-codex-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("work")).unwrap();
        Temp(dir.canonicalize().unwrap())
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        if std::env::var_os("CODEX_TEST_KEEP").is_none() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/threads_codex").join(name)
}

// ---- the rig: a factory that runs the fake server with a scenario ----------------------------

struct Rig {
    dir: Temp,
    log: PathBuf,
    factory: CodexFactory,
}

impl Rig {
    fn new(script: Value) -> Rig {
        let dir = Temp::new();
        let log = dir.0.join("log.jsonl");
        let script_path = dir.0.join("script.json");
        std::fs::write(&script_path, script.to_string()).unwrap();
        let factory = CodexFactory::new()
            .program("python3")
            .pre_args(["-I".into(), fixture("fake_app_server.py").into_os_string()])
            .env("FAKE_CODEX_LOG", log.to_string_lossy())
            .env("FAKE_CODEX_SCRIPT", script_path.to_string_lossy());
        Rig { dir, log, factory }
    }

    /// A rig whose every turn is `actions`.
    fn turn(actions: Vec<Value>) -> Rig {
        Rig::new(json!({"turns": [actions]}))
    }

    fn cwd(&self) -> String {
        self.dir.0.join("work").to_string_lossy().into_owned()
    }

    fn ctx(&self, mode: RuntimeMode) -> SessionContext {
        SessionContext { thread: "t1".into(), cwd: self.cwd(), model: None, effort: None, mode, mcp_servers: vec![], resume_session_id: None }
    }

    fn start(&self, ctx: SessionContext) -> Live {
        let handle = self.factory.start(ctx).expect("the session starts");
        Live { session: handle.session, events: handle.events }
    }

    fn lines(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.log).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    /// The params of the requests the client sent with this method.
    fn requests(&self, method: &str) -> Vec<Value> {
        self.lines().iter().filter(|l| l["dir"] == "recv" && l["msg"]["method"] == method).map(|l| l["msg"]["params"].clone()).collect()
    }

    /// What the client answered to server requests: (id, result).
    fn answers(&self) -> Vec<(Value, Value)> {
        self.lines().iter().filter(|l| l["dir"] == "recv" && l["msg"].get("method").is_none() && l["msg"].get("id").is_some()).map(|l| (l["msg"]["id"].clone(), l["msg"]["result"].clone())).collect()
    }

    fn argv(&self) -> Vec<String> {
        let first = self.lines().into_iter().find(|l| l["dir"] == "argv").expect("the fake logged its argv");
        first["msg"]["argv"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect()
    }

    fn pid(&self) -> i32 {
        let first = self.lines().into_iter().find(|l| l["dir"] == "argv").expect("the fake logged its pid");
        first["msg"]["pid"].as_i64().unwrap() as i32
    }

    fn sleeper_pid(&self) -> Option<i32> {
        self.lines().iter().find_map(|l| l["msg"]["sleeper_pid"].as_i64()).map(|p| p as i32)
    }
}

struct Live {
    session: Box<dyn ProviderSession>,
    events: Receiver<ProviderEvent>,
}

impl Live {
    /// Events up to and including the first one `done` accepts.
    fn until(&self, what: &str, done: impl Fn(&ProviderEvent) -> bool) -> Vec<ProviderEvent> {
        let mut seen = Vec::new();
        let end = Instant::now() + T;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(e) => {
                    let stop = done(&e);
                    seen.push(e);
                    if stop {
                        return seen;
                    }
                }
                Err(e) => panic!("waiting for {what}: {e:?}; saw {seen:#?}"),
            }
        }
    }

    fn to_end(&self) -> Vec<ProviderEvent> {
        self.until("the end of the run", |e| matches!(e, ProviderEvent::RunCompleted { .. } | ProviderEvent::RunFailed { .. } | ProviderEvent::RunInterrupted { .. } | ProviderEvent::SessionFailed { .. }))
    }

    fn closed(&self) -> bool {
        let end = Instant::now() + T;
        while Instant::now() < end {
            match self.events.recv_timeout(Duration::from_millis(50)) {
                Err(RecvTimeoutError::Disconnected) => return true,
                _ => {}
            }
        }
        false
    }
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn gone_soon(pid: i32) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if !alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

// ---- message builders: shapes follow the generated JSON Schema ------------------------------

fn note(method: &str, params: Value) -> Value {
    json!({"send": {"method": method, "params": params}})
}

fn item_started(item: Value) -> Value {
    note("item/started", json!({"item": item, "startedAtMs": 1, "threadId": "$THREAD", "turnId": "$TURN"}))
}

fn item_completed(item: Value) -> Value {
    note("item/completed", json!({"item": item, "completedAtMs": 2, "threadId": "$THREAD", "turnId": "$TURN"}))
}

fn delta(method: &str, item: &str, text: &str) -> Value {
    let mut p = json!({"delta": text, "itemId": item, "threadId": "$THREAD", "turnId": "$TURN"});
    if method.contains("summaryTextDelta") {
        p["summaryIndex"] = json!(0);
    }
    if method.contains("reasoning/textDelta") {
        p["contentIndex"] = json!(0);
    }
    note(method, p)
}

fn text_delta(item: &str, text: &str) -> Value {
    delta("item/agentMessage/delta", item, text)
}

fn turn_done(status: &str) -> Value {
    note("turn/completed", json!({"threadId": "$THREAD", "turn": {"id": "$TURN", "items": [], "status": status}}))
}

fn turn_failed(message: &str) -> Value {
    note("turn/completed", json!({"threadId": "$THREAD", "turn": {"id": "$TURN", "items": [], "status": "failed", "error": {"message": message}}}))
}

fn usage_update(last: (u64, u64), total: (u64, u64)) -> Value {
    let b = |(i, o): (u64, u64)| json!({"cachedInputTokens": 0, "inputTokens": i, "outputTokens": o, "reasoningOutputTokens": 0, "totalTokens": i + o});
    note("thread/tokenUsage/updated", json!({"threadId": "$THREAD", "turnId": "$TURN", "tokenUsage": {"last": b(last), "total": b(total)}}))
}

fn server_request(id: Value, method: &str, params: Value) -> Value {
    json!({"send": {"id": id, "method": method, "params": params}})
}

fn agent_message(id: &str, text: &str) -> Value {
    json!({"type": "agentMessage", "id": id, "text": text})
}

fn command_item(id: &str, command: &str, status: &str, output: Option<&str>) -> Value {
    let mut i = json!({"type": "commandExecution", "id": id, "command": command, "commandActions": [], "cwd": "/tmp/work", "status": status});
    if let Some(o) = output {
        i["aggregatedOutput"] = json!(o);
        i["exitCode"] = json!(0);
    }
    i
}

fn file_item(id: &str, path: &str, diff: &str, status: &str) -> Value {
    json!({"type": "fileChange", "id": id, "changes": [{"path": path, "kind": {"type": "add"}, "diff": diff}], "status": status})
}

fn text_turn(text: &str) -> Vec<Value> {
    vec![item_started(agent_message("m1", "")), text_delta("m1", text), item_completed(agent_message("m1", text)), turn_done("completed")]
}

fn done() -> Vec<Value> {
    vec![turn_done("completed")]
}

fn run(id: &str) -> RunId {
    id.to_string()
}

fn kinds_of(events: &[ProviderEvent]) -> Vec<ItemKind> {
    events.iter().filter_map(|e| if let ProviderEvent::ItemStarted { kind, .. } = e { Some(kind.clone()) } else { None }).collect()
}

fn text_of_item(events: &[ProviderEvent], item: &str) -> String {
    events.iter().filter_map(|e| if let ProviderEvent::ItemDelta { item: i, text, .. } = e { (i == item).then(|| text.clone()) } else { None }).collect()
}

// ---- handshake and threads -----------------------------------------------------------------

#[test]
fn handshake_then_new_thread() {
    let rig = Rig::turn(text_turn("hi"));
    let mut live = rig.start(SessionContext { model: Some("gpt-x".into()), ..rig.ctx(RuntimeMode::Auto) });
    live.session.send_turn(&run("run-1"), "hello").unwrap();
    let events = live.to_end();
    assert_eq!(events[0], ProviderEvent::SessionStarted { session_id: "thr-fake-1".into() });
    let reqs: Vec<Value> = rig.lines().iter().filter(|l| l["dir"] == "recv").map(|l| l["msg"].clone()).collect();
    assert_eq!(reqs[0]["method"], "initialize");
    assert_eq!(reqs[0]["params"]["clientInfo"]["name"], "pyro-studio");
    assert_eq!(reqs[0]["params"]["capabilities"]["experimentalApi"], true);
    assert_eq!(reqs[1], json!({"method": "initialized"}));
    assert_eq!(reqs[2]["method"], "thread/start");
    let p = &reqs[2]["params"];
    assert_eq!((p["cwd"].as_str(), p["model"].as_str(), p["approvalPolicy"].as_str(), p["sandbox"].as_str(), p["ephemeral"].as_bool()), (Some(rig.cwd().as_str()), Some("gpt-x"), Some("on-request"), Some("workspace-write"), Some(false)));
    assert!(rig.requests("thread/resume").is_empty());
    assert_eq!(rig.argv(), vec!["app-server"]);
    live.session.shutdown();
}

#[test]
fn resume_uses_the_id_it_was_given() {
    let rig = Rig::new(json!({"turns": [text_turn("again")], "thread_id": "unused"}));
    let mut live = rig.start(SessionContext { resume_session_id: Some("thr-old".into()), ..rig.ctx(RuntimeMode::Auto) });
    live.session.send_turn(&run("run-1"), "go on").unwrap();
    let events = live.to_end();
    assert_eq!(events[0], ProviderEvent::SessionStarted { session_id: "thr-old".into() });
    assert!(matches!(events.last(), Some(ProviderEvent::RunCompleted { .. })));
    assert!(rig.requests("thread/start").is_empty());
    let resumes = rig.requests("thread/resume");
    assert_eq!(resumes.len(), 1);
    assert_eq!(resumes[0]["threadId"], "thr-old");
    assert_eq!(rig.requests("turn/start")[0]["threadId"], "thr-old");
}

#[test]
fn a_resume_codex_refuses_fails_the_waiting_turn_in_words() {
    let rig = Rig::new(json!({"resume_error": "no rollout found for thread id thr-gone"}));
    let mut live = rig.start(SessionContext { resume_session_id: Some("thr-gone".into()), ..rig.ctx(RuntimeMode::Auto) });
    live.session.send_turn(&run("run-1"), "hello").unwrap();
    let events = live.to_end();
    match events.last().unwrap() {
        ProviderEvent::SessionFailed { message, resume_rejected } => {
            assert!(*resume_rejected, "a refused resume says so");
            assert!(message.contains("could not continue the earlier conversation") && message.contains("no rollout found"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert!(live.closed(), "the session ends");
    live.session.shutdown();
}

#[test]
fn a_refused_handshake_fails_the_waiting_turn() {
    let rig = Rig::new(json!({"start_error": "not signed in"}));
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "hello").unwrap();
    let events = live.to_end();
    assert!(matches!(events.last(), Some(ProviderEvent::SessionFailed { message, resume_rejected: false }) if message.contains("not signed in")), "{events:?}");
    assert!(live.closed());
}

#[test]
fn a_program_or_folder_that_is_not_there_is_refused_in_words() {
    let rig = Rig::turn(vec![]);
    let e = CodexFactory::new().program("/nonexistent/codex-binary").start(rig.ctx(RuntimeMode::Auto)).err().unwrap();
    assert!(e.contains("Codex could not be started") && e.contains("PATH"), "{e}");
    let e = rig.factory.start(SessionContext { cwd: "/nonexistent/folder".into(), ..rig.ctx(RuntimeMode::Auto) }).err().unwrap();
    assert!(e.contains("does not exist"), "{e}");
}

// ---- items ---------------------------------------------------------------------------------

#[test]
fn streamed_text_and_text_that_arrives_whole() {
    let rig = Rig::turn(vec![
        item_started(agent_message("m1", "")),
        text_delta("m1", "Hel"),
        text_delta("m1", "lo"),
        item_completed(agent_message("m1", "Hello")),
        // No item/started and no deltas: the text comes with the completion.
        item_completed(agent_message("m2", "Whole")),
        turn_done("completed"),
    ]);
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "hi").unwrap();
    let events = live.to_end();
    assert_eq!(kinds_of(&events), vec![ItemKind::AssistantText, ItemKind::AssistantText]);
    assert_eq!(text_of_item(&events, "run-1:m1"), "Hello");
    assert_eq!(text_of_item(&events, "run-1:m2"), "Whole");
    assert!(events.contains(&ProviderEvent::ItemCompleted { run: "run-1".into(), item: "run-1:m1".into(), status: ItemStatus::Completed, output: None }));
    assert!(matches!(events.last(), Some(ProviderEvent::RunCompleted { run, .. }) if run == "run-1"));
}

#[test]
fn reasoning_streams_as_reasoning() {
    let reasoning = |text: &str| json!({"type": "reasoning", "id": "r1", "summary": [text], "content": []});
    let rig = Rig::turn(vec![
        item_started(reasoning("")),
        delta("item/reasoning/summaryTextDelta", "r1", "Think"),
        note("item/reasoning/summaryPartAdded", json!({"itemId": "r1", "summaryIndex": 1, "threadId": "$THREAD", "turnId": "$TURN"})),
        delta("item/reasoning/summaryTextDelta", "r1", "More"),
        item_completed(reasoning("Think")),
        turn_done("completed"),
    ]);
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "hi").unwrap();
    let events = live.to_end();
    assert_eq!(kinds_of(&events), vec![ItemKind::Reasoning]);
    assert_eq!(text_of_item(&events, "run-1:r1"), "Think\n\nMore");
}

#[test]
fn command_items_carry_the_command_and_its_output() {
    let rig = Rig::turn(vec![
        item_started(command_item("c1", "ls -la", "inProgress", None)),
        delta("item/commandExecution/outputDelta", "c1", "total 0\n"),
        item_completed(command_item("c1", "ls -la", "completed", Some("total 0\n"))),
        item_started(command_item("c2", "false", "inProgress", None)),
        item_completed(command_item("c2", "false", "declined", Some(""))),
        turn_done("completed"),
    ]);
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "list").unwrap();
    let events = live.to_end();
    assert_eq!(kinds_of(&events), vec![ItemKind::ToolCall { name: "shell".into(), input: "ls -la".into() }, ItemKind::ToolCall { name: "shell".into(), input: "false".into() }]);
    assert_eq!(text_of_item(&events, "run-1:c1"), "total 0\n");
    assert!(events.contains(&ProviderEvent::ItemCompleted { run: "run-1".into(), item: "run-1:c1".into(), status: ItemStatus::Completed, output: Some("total 0\n".into()) }));
    assert!(events.contains(&ProviderEvent::ItemCompleted { run: "run-1".into(), item: "run-1:c2".into(), status: ItemStatus::Failed, output: None }));
}

#[test]
fn file_changes_become_file_change_items_with_the_patch() {
    let rig = Rig::turn(vec![
        item_started(file_item("f1", "/tmp/work/a.txt", "hello\n", "inProgress")),
        item_completed(file_item("f1", "/tmp/work/a.txt", "hello\n", "completed")),
        turn_done("completed"),
    ]);
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "write").unwrap();
    let events = live.to_end();
    match &kinds_of(&events)[0] {
        ItemKind::FileChange { path, summary } => {
            assert_eq!(path, "/tmp/work/a.txt");
            assert!(summary.starts_with("add /tmp/work/a.txt") && summary.contains("hello"), "{summary}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn mcp_tool_calls_and_sub_agents() {
    let mcp = |status: &str, result: Option<Value>| {
        let mut i = json!({"type": "mcpToolCall", "id": "t1", "server": "studio", "tool": "get_page", "arguments": {"id": 3}, "status": status});
        if let Some(r) = result {
            i["result"] = r;
        }
        i
    };
    let agent = |status: &str| json!({"type": "collabAgentToolCall", "id": "s1", "agentsStates": {}, "receiverThreadIds": [], "senderThreadId": "$THREAD", "status": status, "tool": "spawnAgent"});
    let rig = Rig::turn(vec![
        item_started(mcp("inProgress", None)),
        item_completed(mcp("completed", Some(json!({"content": [{"type": "text", "text": "page 3"}]})))),
        item_started(agent("inProgress")),
        item_completed(agent("completed")),
        turn_done("completed"),
    ]);
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "go").unwrap();
    let events = live.to_end();
    assert_eq!(kinds_of(&events), vec![ItemKind::ToolCall { name: "studio.get_page".into(), input: "{\"id\":3}".into() }, ItemKind::Subagent { name: "spawnAgent".into() }]);
    assert!(events.contains(&ProviderEvent::ItemCompleted { run: "run-1".into(), item: "run-1:t1".into(), status: ItemStatus::Completed, output: Some("page 3".into()) }));
    assert!(events.contains(&ProviderEvent::ItemCompleted { run: "run-1".into(), item: "run-1:s1".into(), status: ItemStatus::Completed, output: None }));
}

#[test]
fn unknown_things_and_garbage_are_tolerated_and_counted() {
    let rig = Rig::turn(vec![
        json!({"raw": "this is not json {"}),
        json!({"raw": "[1, 2]"}),
        note("brand/new/notification", json!({"x": 1})),
        item_started(json!({"type": "holographicThing", "id": "h1"})),
        note("thread/status/changed", json!({"threadId": "$THREAD", "status": {"type": "idle"}})),
        text_turn("still here").into_iter().next().unwrap(),
        text_delta("m1", "still here"),
        item_completed(agent_message("m1", "still here")),
        turn_done("completed"),
    ]);
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "hi").unwrap();
    let events = live.to_end();
    assert_eq!(text_of_item(&events, "run-1:m1"), "still here");
    assert!(matches!(events.last(), Some(ProviderEvent::RunCompleted { .. })));
    let stats = rig.factory.stats();
    assert_eq!(stats.malformed_lines.load(Ordering::SeqCst), 2);
    assert_eq!(stats.unknown_notifications.load(Ordering::SeqCst), 1);
    assert_eq!(stats.unknown_items.load(Ordering::SeqCst), 1);
}

// ---- approvals -----------------------------------------------------------------------------

fn command_approval_turn() -> Vec<Value> {
    vec![
        item_started(command_item("c1", "rm -rf build", "inProgress", None)),
        server_request(json!("srv-1"), "item/commandExecution/requestApproval", json!({"itemId": "c1", "startedAtMs": 1, "threadId": "$THREAD", "turnId": "$TURN", "command": "rm -rf build", "reason": "outside the sandbox"})),
        json!({"await": "srv-1"}),
        item_completed(command_item("c1", "rm -rf build", "completed", Some(""))),
        turn_done("completed"),
    ]
}

fn approve_with(response: RequestResponse) -> Value {
    let rig = Rig::turn(command_approval_turn());
    let mut live = rig.start(rig.ctx(RuntimeMode::ApprovalRequired));
    live.session.send_turn(&run("run-1"), "clean").unwrap();
    let before = live.until("the request", |e| matches!(e, ProviderEvent::RequestOpened { .. }));
    let Some(ProviderEvent::RequestOpened { run, request_id, request }) = before.last().cloned() else { unreachable!() };
    assert_eq!((run.as_str(), request_id.as_str()), ("run-1", "codex-srv-1"));
    assert_eq!(request, RuntimeRequestKind::CommandApproval { command: "rm -rf build".into() });
    live.session.respond(&request_id, &response);
    let rest = live.to_end();
    assert!(matches!(rest.last(), Some(ProviderEvent::RunCompleted { .. })), "{rest:?}");
    let answers = rig.answers();
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].0, json!("srv-1"));
    answers[0].1.clone()
}

fn decision(d: Decision) -> RequestResponse {
    RequestResponse::Decision { decision: d }
}

#[test]
fn command_approval_accept() {
    assert_eq!(approve_with(decision(Decision::Accept)), json!({"decision": "accept"}));
}

#[test]
fn command_approval_decline() {
    assert_eq!(approve_with(decision(Decision::Decline)), json!({"decision": "decline"}));
}

#[test]
fn command_approval_accept_for_session_and_cancel() {
    assert_eq!(approve_with(decision(Decision::AcceptForSession)), json!({"decision": "acceptForSession"}));
    assert_eq!(approve_with(decision(Decision::Cancel)), json!({"decision": "cancel"}));
    // Answers make no sense for a command: it is declined.
    assert_eq!(approve_with(RequestResponse::answer("x")), json!({"decision": "decline"}));
}

#[test]
fn file_change_approval_names_the_file_and_numeric_ids_work() {
    let rig = Rig::turn(vec![
        item_started(file_item("f1", "/tmp/work/a.txt", "hello\n", "inProgress")),
        server_request(json!(41), "item/fileChange/requestApproval", json!({"itemId": "f1", "startedAtMs": 1, "threadId": "$THREAD", "turnId": "$TURN", "reason": "write a.txt"})),
        json!({"await": 41}),
        turn_done("completed"),
    ]);
    let mut live = rig.start(rig.ctx(RuntimeMode::ApprovalRequired));
    live.session.send_turn(&run("run-1"), "write").unwrap();
    let before = live.until("the request", |e| matches!(e, ProviderEvent::RequestOpened { .. }));
    let Some(ProviderEvent::RequestOpened { request_id, request, .. }) = before.last().cloned() else { unreachable!() };
    assert_eq!(request_id, "codex-41");
    assert_eq!(request, RuntimeRequestKind::FileChangeApproval { path: "/tmp/work/a.txt".into(), summary: "write a.txt".into() });
    live.session.respond(&request_id, &decision(Decision::Accept));
    live.to_end();
    assert_eq!(rig.answers(), vec![(json!(41), json!({"decision": "accept"}))]);
}

#[test]
fn permission_requests_grant_what_was_asked_or_nothing() {
    let wanted = json!({"network": {"enabled": true}, "fileSystem": {"write": ["/tmp/other"]}});
    let turn = |wanted: &Value| {
        vec![
            server_request(json!("p1"), "item/permissions/requestApproval", json!({"cwd": "/tmp/work", "itemId": "x1", "permissions": wanted, "reason": "needs the network", "startedAtMs": 1, "threadId": "$THREAD", "turnId": "$TURN"})),
            json!({"await": "p1"}),
            turn_done("completed"),
        ]
    };
    for (response, expected) in [
        (decision(Decision::AcceptForSession), json!({"permissions": wanted, "scope": "session"})),
        (decision(Decision::Accept), json!({"permissions": wanted, "scope": "turn"})),
        (decision(Decision::Decline), json!({"permissions": {}})),
    ] {
        let rig = Rig::turn(turn(&wanted));
        let mut live = rig.start(rig.ctx(RuntimeMode::ApprovalRequired));
        live.session.send_turn(&run("run-1"), "go").unwrap();
        let before = live.until("the request", |e| matches!(e, ProviderEvent::RequestOpened { .. }));
        let Some(ProviderEvent::RequestOpened { request_id, request, .. }) = before.last().cloned() else { unreachable!() };
        let RuntimeRequestKind::Permission { what } = request else { panic!("{request:?}") };
        assert!(what.contains("needs the network") && what.contains("write /tmp/other") && what.contains("network"), "{what}");
        live.session.respond(&request_id, &response);
        live.to_end();
        assert_eq!(rig.answers()[0].1, expected);
    }
}

#[test]
fn questions_are_answered_by_question_id() {
    let rig = Rig::turn(vec![
        server_request(
            json!("q1"),
            "item/tool/requestUserInput",
            json!({"isBlocking": true, "itemId": "x1", "threadId": "$THREAD", "turnId": "$TURN", "questions": [
                {"header": "Pick", "id": "which", "question": "Which one?", "options": [{"label": "A", "description": "first"}, {"label": "B", "description": "second"}]},
                {"header": "Why", "id": "why", "question": "Why?"}]}),
        ),
        json!({"await": "q1"}),
        turn_done("completed"),
    ]);
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "go").unwrap();
    let before = live.until("the question", |e| matches!(e, ProviderEvent::RequestOpened { .. }));
    let Some(ProviderEvent::RequestOpened { request_id, request, .. }) = before.last().cloned() else { unreachable!() };
    let opt = |label: &str, description: &str| QuestionOption { label: label.into(), description: description.into() };
    assert_eq!(
        request,
        RuntimeRequestKind::UserQuestion {
            questions: vec![
                Question { id: "which".into(), header: "Pick".into(), question: "Which one?".into(), options: vec![opt("A", "first"), opt("B", "second")], multi_select: false },
                Question { id: "why".into(), header: "Why".into(), question: "Why?".into(), options: vec![], multi_select: false },
            ]
        }
    );
    live.session.respond(&request_id, &RequestResponse::Answers { answers: [("which".to_string(), vec!["B".to_string()]), ("why".to_string(), vec!["because".to_string()])].into() });
    live.to_end();
    assert_eq!(rig.answers()[0].1, json!({"answers": {"which": {"answers": ["B"]}, "why": {"answers": ["because"]}}}));
}

#[test]
fn requests_codex_makes_that_nobody_handles_are_refused() {
    let rig = Rig::turn(vec![
        server_request(json!("r1"), "account/chatgptAuthTokens/refresh", json!({"reason": "unauthorized"})),
        json!({"await": "r1"}),
        turn_done("completed"),
    ]);
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "go").unwrap();
    assert!(matches!(live.to_end().last(), Some(ProviderEvent::RunCompleted { .. })));
    assert_eq!(rig.factory.stats().unknown_requests.load(Ordering::SeqCst), 1);
    let refused = rig.lines().into_iter().find(|l| l["dir"] == "recv" && l["msg"].get("error").is_some()).expect("an error answer");
    assert_eq!(refused["msg"]["id"], "r1");
}

// ---- interrupt, steer ----------------------------------------------------------------------

#[test]
fn interrupt_stops_the_turn_and_the_session_goes_on() {
    let first = vec![item_started(agent_message("m1", "")), text_delta("m1", "Working"), json!({"wait_interrupt": true}), text_delta("m1", "NEVER SEEN")];
    let rig = Rig::new(json!({"turns": [first, text_turn("second run")], "on_interrupt": [turn_done("interrupted")]}));
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "long job").unwrap();
    live.until("the first words", |e| matches!(e, ProviderEvent::ItemDelta { .. }));
    live.session.interrupt();
    live.session.send_turn(&run("run-2"), "again").unwrap();
    let events = live.to_end();
    assert!(events.iter().all(|e| !matches!(e, ProviderEvent::RunFailed { run, .. } | ProviderEvent::RunCompleted { run, .. } if run == "run-1")), "{events:?}");
    assert!(matches!(events.last(), Some(ProviderEvent::RunCompleted { run, .. }) if run == "run-2"), "{events:?}");
    assert_eq!(text_of_item(&events, "run-2:m1"), "second run");
    let interrupts = rig.requests("turn/interrupt");
    assert_eq!(interrupts, vec![json!({"threadId": "thr-fake-1", "turnId": "turn-1"})]);
}

#[test]
fn interrupt_cancels_what_waits_for_an_answer() {
    let rig = Rig::new(json!({"turns": [command_approval_turn()], "on_interrupt": []}));
    let mut live = rig.start(rig.ctx(RuntimeMode::ApprovalRequired));
    live.session.send_turn(&run("run-1"), "clean").unwrap();
    live.until("the request", |e| matches!(e, ProviderEvent::RequestOpened { .. }));
    live.session.interrupt();
    let end = Instant::now() + T;
    while rig.answers().is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(rig.answers(), vec![(json!("srv-1"), json!({"decision": "cancel"}))]);
}

#[test]
fn steer_goes_into_the_turn_in_progress() {
    let rig = Rig::turn(vec![item_started(agent_message("m1", "")), text_delta("m1", "Working"), json!({"wait_steer": true}), turn_done("completed")]);
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    assert!(live.session.steer("too early").unwrap_err().contains("no turn in progress"));
    live.session.send_turn(&run("run-1"), "job").unwrap();
    live.until("the first words", |e| matches!(e, ProviderEvent::ItemDelta { .. }));
    live.session.steer("also do this").unwrap();
    live.to_end();
    assert_eq!(rig.requests("turn/steer"), vec![json!({"threadId": "thr-fake-1", "expectedTurnId": "turn-1", "input": [{"type": "text", "text": "also do this"}]})]);
}

#[test]
fn a_steer_codex_refuses_comes_back_as_a_notice_without_waiting() {
    let rig = Rig::new(json!({"turns": [[text_delta("m1", "Working"), json!({"wait_steer": true}), turn_done("completed")]], "steer_error": "cannot steer a review turn"}));
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "job").unwrap();
    live.until("the first words", |e| matches!(e, ProviderEvent::ItemDelta { .. }));
    // `steer` returns at once; Codex's refusal arrives as a notice event.
    let started = Instant::now();
    live.session.steer("x").unwrap();
    assert!(started.elapsed() < Duration::from_millis(500), "steer must not wait for Codex");
    let seen = live.until("the notice", |e| matches!(e, ProviderEvent::Notice { .. }));
    assert!(matches!(seen.last(), Some(ProviderEvent::Notice { run: Some(r), text }) if r == "run-1" && text.contains("cannot steer a review turn")), "{seen:?}");
    live.session.interrupt();
}

#[test]
fn a_turn_the_agent_cancels_ends_as_interrupted_not_failed() {
    let rig = Rig::turn(vec![item_started(agent_message("m1", "")), text_delta("m1", "Wor"), turn_done("interrupted")]);
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "job").unwrap();
    let events = live.to_end();
    assert_eq!(events.last(), Some(&ProviderEvent::RunInterrupted { run: "run-1".into() }), "{events:?}");
    live.session.shutdown();
}

#[test]
fn a_plan_item_is_a_plan_and_streams() {
    let plan = |text: &str| json!({"type": "plan", "id": "p1", "text": text});
    let rig = Rig::turn(vec![item_started(plan("")), delta("item/plan/delta", "p1", "1. read\n"), delta("item/plan/delta", "p1", "2. write"), item_completed(plan("1. read\n2. write")), turn_done("completed")]);
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "plan it").unwrap();
    let events = live.to_end();
    assert_eq!(kinds_of(&events), vec![ItemKind::Plan { text: String::new() }]);
    assert_eq!(text_of_item(&events, "run-1:p1"), "1. read\n2. write");
    live.session.shutdown();
}

// ---- settings per turn ---------------------------------------------------------------------

#[test]
fn model_and_effort_go_on_each_turn_start() {
    let rig = Rig::turn(done());
    let mut live = rig.start(SessionContext { model: Some("gpt-a".into()), effort: Some("high".into()), ..rig.ctx(RuntimeMode::Auto) });
    live.session.send_turn(&run("run-1"), "one").unwrap();
    live.to_end();
    live.session.set_model(Some("gpt-b"), Some("low"));
    live.session.send_turn(&run("run-2"), "two").unwrap();
    live.to_end();
    live.session.set_model(None, None);
    live.session.send_turn(&run("run-3"), "three").unwrap();
    live.to_end();
    let turns = rig.requests("turn/start");
    assert_eq!((turns[0]["model"].as_str(), turns[0]["effort"].as_str()), (Some("gpt-a"), Some("high")));
    assert_eq!((turns[1]["model"].as_str(), turns[1]["effort"].as_str()), (Some("gpt-b"), Some("low")));
    assert!(turns[2].get("model").is_none() && turns[2].get("effort").is_none(), "{}", turns[2]);
    assert_eq!(turns[0]["input"], json!([{"type": "text", "text": "one"}]));
    assert_eq!(rig.requests("thread/start")[0]["model"], "gpt-a");
}

#[test]
fn runtime_mode_maps_to_approval_policy_and_sandbox_and_applies_from_the_next_turn() {
    let expected = [
        (RuntimeMode::ApprovalRequired, "untrusted", "read-only", "readOnly"),
        (RuntimeMode::AutoAcceptEdits, "untrusted", "workspace-write", "workspaceWrite"),
        (RuntimeMode::Auto, "on-request", "workspace-write", "workspaceWrite"),
        (RuntimeMode::FullAccess, "never", "danger-full-access", "dangerFullAccess"),
    ];
    let rig = Rig::turn(done());
    let mut live = rig.start(rig.ctx(RuntimeMode::ApprovalRequired));
    for (n, (mode, approval, sandbox, policy)) in expected.iter().enumerate() {
        live.session.set_mode(*mode);
        live.session.send_turn(&format!("run-{}", n + 1), "go").unwrap();
        live.to_end();
        let turn = &rig.requests("turn/start")[n];
        assert_eq!((turn["approvalPolicy"].as_str(), turn["sandboxPolicy"]["type"].as_str()), (Some(*approval), Some(*policy)), "{mode:?}");
        // A fresh session in the same mode starts the thread with the matching sandbox.
        let other = Rig::turn(done());
        let mut s = other.start(other.ctx(*mode));
        s.session.send_turn(&run("run-1"), "go").unwrap();
        s.to_end();
        let start = &other.requests("thread/start")[0];
        assert_eq!((start["approvalPolicy"].as_str(), start["sandbox"].as_str()), (Some(*approval), Some(*sandbox)), "{mode:?}");
    }
}

#[test]
fn mcp_servers_become_config_overrides() {
    let rig = Rig::turn(done());
    let mut env = std::collections::BTreeMap::new();
    env.insert("TOKEN".to_string(), "a\"b\\c".to_string());
    env.insert("odd key".to_string(), "v".to_string());
    let servers = vec![
        McpServerConfig { name: "studio".into(), command: "/opt/pyro studio/bin".into(), args: vec!["mcp".into(), "--socket".into(), "/tmp/s.sock".into()], env },
        McpServerConfig { name: "plain.name".into(), command: "node".into(), args: vec![], env: Default::default() },
    ];
    let mut live = rig.start(SessionContext { mcp_servers: servers.clone(), ..rig.ctx(RuntimeMode::Auto) });
    live.session.send_turn(&run("run-1"), "go").unwrap();
    live.to_end();
    let argv = rig.argv();
    assert_eq!(
        argv,
        vec![
            "app-server",
            "-c",
            "mcp_servers.studio.command=\"/opt/pyro studio/bin\"",
            "-c",
            "mcp_servers.studio.args=[\"mcp\", \"--socket\", \"/tmp/s.sock\"]",
            "-c",
            "mcp_servers.studio.env={TOKEN = \"a\\\"b\\\\c\", \"odd key\" = \"v\"}",
            "-c",
            "mcp_servers.\"plain.name\".command=\"node\"",
            "-c",
            "mcp_servers.\"plain.name\".args=[]",
        ]
    );
    assert_eq!(mcp_config_args(&servers), argv[1..].to_vec());
}

// ---- usage, failure, shutdown --------------------------------------------------------------

#[test]
fn usage_is_what_the_turn_used_not_the_threads_total() {
    let turn1 = vec![usage_update((100, 20), (100, 20)), turn_done("completed")];
    // Two model calls in the second turn; the thread total keeps growing.
    let turn2 = vec![usage_update((100, 20), (200, 40)), usage_update((50, 10), (250, 50)), turn_done("completed")];
    let rig = Rig::new(json!({"turns": [turn1, turn2]}));
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "one").unwrap();
    assert!(matches!(live.to_end().last(), Some(ProviderEvent::RunCompleted { usage, .. }) if *usage == Usage::tokens(100, 20)));
    live.session.send_turn(&run("run-2"), "two").unwrap();
    assert!(matches!(live.to_end().last(), Some(ProviderEvent::RunCompleted { usage, .. }) if *usage == Usage::tokens(150, 30)));
}

#[test]
fn a_failed_turn_says_why() {
    let rig = Rig::turn(vec![
        note("error", json!({"error": {"message": "stream hiccup"}, "threadId": "$THREAD", "turnId": "$TURN", "willRetry": true})),
        item_started(agent_message("m1", "")),
        turn_failed("You have hit your usage limit."),
    ]);
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "go").unwrap();
    let events = live.to_end();
    assert_eq!(events.last(), Some(&ProviderEvent::RunFailed { run: "run-1".into(), message: "You have hit your usage limit.".into() }));
    // The item that never finished is closed as failed before the run ends.
    assert!(events.contains(&ProviderEvent::ItemCompleted { run: "run-1".into(), item: "run-1:m1".into(), status: ItemStatus::Failed, output: None }));
}

#[test]
fn a_process_that_dies_mid_turn_fails_the_run_with_what_it_said() {
    let rig = Rig::turn(vec![item_started(agent_message("m1", "")), text_delta("m1", "Hal"), json!({"stderr": "fatal: model provider unreachable"}), json!({"exit": 3})]);
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "go").unwrap();
    let events = live.to_end();
    match events.last().unwrap() {
        // The session itself died: the orchestrator turns this into the run's failure.
        ProviderEvent::SessionFailed { message, resume_rejected } => {
            assert!(!resume_rejected);
            assert!(message.contains("exit code 3") && message.contains("model provider unreachable"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert!(live.closed(), "the event stream closes");
    assert!(live.session.send_turn(&run("run-2"), "again").is_err());
    live.session.shutdown();
}

#[test]
fn shutdown_ends_the_process_and_what_it_started() {
    let rig = Rig::turn(vec![json!({"spawn_sleeper": true}), item_started(agent_message("m1", "")), text_delta("m1", "x"), json!({"sleep": 60})]);
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "go").unwrap();
    live.until("a delta", |e| matches!(e, ProviderEvent::ItemDelta { .. }));
    let (pid, sleeper) = (rig.pid(), rig.sleeper_pid().expect("the sleeper started"));
    assert!(alive(pid) && alive(sleeper));
    let started = Instant::now();
    live.session.shutdown();
    assert!(started.elapsed() < Duration::from_secs(8), "shutdown is quick");
    assert!(gone_soon(pid), "codex is gone");
    assert!(gone_soon(sleeper), "what codex started is gone");
    assert!(live.closed());
    // Twice is fine.
    live.session.shutdown();
}

#[test]
fn dropping_a_session_ends_the_process() {
    let rig = Rig::turn(vec![json!({"sleep": 60})]);
    let mut live = rig.start(rig.ctx(RuntimeMode::Auto));
    live.session.send_turn(&run("run-1"), "go").unwrap();
    let end = Instant::now() + T;
    while rig.lines().is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let pid = rig.pid();
    drop(std::mem::replace(&mut live.session, Box::new(NoSession)));
    assert!(gone_soon(pid));
}

struct NoSession;

impl ProviderSession for NoSession {
    fn send_turn(&mut self, _: &RunId, _: &str) -> Result<(), String> {
        Err("no".into())
    }
    fn steer(&mut self, _: &str) -> Result<(), String> {
        Err("no".into())
    }
    fn interrupt(&mut self) {}
    fn respond(&mut self, _: &RequestId, _: &RequestResponse) {}
    fn set_model(&mut self, _: Option<&str>, _: Option<&str>) {}
    fn set_mode(&mut self, _: RuntimeMode) {}
    fn shutdown(&mut self) {}
}

// ---- through the real orchestrator ---------------------------------------------------------

fn open(dir: &Path, rig: &Rig) -> Orchestrator {
    let mut opts = Options::new(dir.join("data"));
    opts.checkpoints = false;
    Orchestrator::open(opts, vec![("codex".to_string(), Arc::new(rig.factory.clone()) as Factory)]).unwrap()
}

fn create(o: &Orchestrator, cwd: &str, mode: RuntimeMode) {
    o.dispatch(Envelope::new("create-t1", "t1", Command::CreateThread { workspace: "ws-1".into(), cwd: cwd.into(), provider: "codex".into(), title: None, model: Some("gpt-x".into()), effort: Some("medium".into()), mode })).unwrap();
}

fn send(o: &Orchestrator, id: &str) {
    o.dispatch(Envelope::new(format!("cmd-{id}"), "t1", Command::SendMessage { message_id: id.into(), text: format!("text of {id}") })).unwrap();
}

fn wait(o: &Orchestrator, what: &str, f: impl Fn(&ThreadProjection) -> bool) -> ThreadProjection {
    o.wait_for("t1", T, f).unwrap_or_else(|| panic!("timed out waiting for {what}: {:?}", o.projection("t1").map(|p| (p.status, p.runs, p.pending))))
}

fn idle(o: &Orchestrator) -> ThreadProjection {
    wait(o, "idle", |p| p.status == ThreadStatus::Idle && p.active_run().is_none() && !p.runs.is_empty())
}

fn assistant_texts(p: &ThreadProjection) -> Vec<String> {
    p.items.iter().filter_map(|i| if let ItemBody::AssistantText { text, .. } = &i.body { Some(text.clone()) } else { None }).collect()
}

#[test]
fn orchestrator_send_text_completed() {
    let rig = Rig::turn(vec![usage_update((7, 3), (7, 3)), item_started(agent_message("m1", "")), text_delta("m1", "Hel"), text_delta("m1", "lo"), item_completed(agent_message("m1", "Hello")), turn_done("completed")]);
    let o = open(&rig.dir.0, &rig);
    create(&o, &rig.cwd(), RuntimeMode::Auto);
    send(&o, "m1");
    let p = idle(&o);
    assert_eq!(assistant_texts(&p), vec!["Hello"]);
    assert_eq!(p.runs[0].status, RunStatus::Completed);
    assert_eq!(p.runs[0].usage, Some(Usage::tokens(7, 3)));
    assert_eq!(p.provider_session_id.as_deref(), Some("thr-fake-1"));
    let turn = &rig.requests("turn/start")[0];
    assert_eq!((turn["model"].as_str(), turn["effort"].as_str()), (Some("gpt-x"), Some("medium")));
}

#[test]
fn orchestrator_approval_round_trip() {
    let mut turn = command_approval_turn();
    turn.insert(turn.len() - 1, item_started(agent_message("m1", "")));
    turn.insert(turn.len() - 1, text_delta("m1", "Cleaned."));
    let rig = Rig::turn(turn);
    let o = open(&rig.dir.0, &rig);
    create(&o, &rig.cwd(), RuntimeMode::ApprovalRequired);
    send(&o, "m1");
    let p = wait(&o, "the request", |p| p.status == ThreadStatus::WaitingForUser && !p.pending.is_empty());
    assert_eq!(p.pending[0].request, RuntimeRequestKind::CommandApproval { command: "rm -rf build".into() });
    let id = p.pending[0].request_id.clone();
    o.dispatch(Envelope::new("answer-1", "t1", Command::RespondToRequest { request_id: id, response: decision(Decision::Decline) })).unwrap();
    let p = idle(&o);
    assert_eq!(assistant_texts(&p), vec!["Cleaned."]);
    assert_eq!(rig.answers(), vec![(json!("srv-1"), json!({"decision": "decline"}))]);
}

#[test]
fn orchestrator_auto_mode_answers_commands_itself() {
    let rig = Rig::turn(command_approval_turn());
    let o = open(&rig.dir.0, &rig);
    create(&o, &rig.cwd(), RuntimeMode::Auto);
    send(&o, "m1");
    idle(&o);
    assert_eq!(rig.answers(), vec![(json!("srv-1"), json!({"decision": "accept"}))]);
}

#[test]
fn orchestrator_restart_hands_over_the_resume_id() {
    let first = Rig::new(json!({"turns": [text_turn("one")], "thread_id": "thr-abc"}));
    let data_dir = first.dir.0.clone();
    {
        let o = open(&data_dir, &first);
        create(&o, &first.cwd(), RuntimeMode::Auto);
        send(&o, "m1");
        let p = idle(&o);
        assert_eq!(p.provider_session_id.as_deref(), Some("thr-abc"));
        assert!(first.requests("thread/resume").is_empty());
    }
    // A new app, a new codex process, the same thread folder.
    let second = Rig::new(json!({"turns": [text_turn("two")]}));
    let o = open(&data_dir, &second);
    send(&o, "m2");
    let p = idle(&o);
    assert_eq!(assistant_texts(&p), vec!["one", "two"]);
    assert_eq!(second.requests("thread/resume").iter().map(|r| r["threadId"].clone()).collect::<Vec<_>>(), vec![json!("thr-abc")]);
    assert!(second.requests("thread/start").is_empty());
}

// ---- the real CLI --------------------------------------------------------------------------

/// Runs the real `codex` (signed in, on the PATH) with a trivial prompt. Not part of any run:
/// `cargo test --test threads_codex live_codex_smoke -- --ignored --nocapture`.
#[test]
#[ignore = "talks to the real Codex CLI and a model"]
fn live_codex_smoke() {
    let dir = Temp::new();
    let factory = CodexFactory::new();
    let mut handle = factory.start(SessionContext { thread: "live".into(), cwd: dir.0.join("work").to_string_lossy().into_owned(), model: None, effort: None, mode: RuntimeMode::ApprovalRequired, mcp_servers: vec![], resume_session_id: None }).expect("codex starts");
    handle.session.send_turn(&"run-1".to_string(), "Reply with the single word: pong").unwrap();
    let mut events = Vec::new();
    loop {
        let Ok(e) = handle.events.recv_timeout(Duration::from_secs(120)) else { break };
        let finished = matches!(e, ProviderEvent::RunCompleted { .. } | ProviderEvent::RunFailed { .. });
        // Nothing may be asked: this thread must never touch files or run commands.
        if let ProviderEvent::RequestOpened { request_id, .. } = &e {
            handle.session.respond(request_id, &decision(Decision::Decline));
            handle.session.shutdown();
            panic!("the smoke prompt asked for something: {e:?}");
        }
        events.push(e);
        if finished {
            break;
        }
    }
    handle.session.shutdown();
    assert!(matches!(events.first(), Some(ProviderEvent::SessionStarted { .. })), "{events:?}");
    assert!(matches!(events.last(), Some(ProviderEvent::RunCompleted { .. })), "{events:?}");
    let said: String = events.iter().filter_map(|e| if let ProviderEvent::ItemDelta { text, .. } = e { Some(text.as_str()) } else { None }).collect();
    assert!(said.to_lowercase().contains("pong"), "{said}");
}
