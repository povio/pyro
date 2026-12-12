//! The Antigravity adapter against a fake ACP agent (a python3 script that plays scenarios with
//! the message shapes of the Agent Client Protocol; see the comments in
//! tests/fixtures/threads_antigravity/fake_acp_agent.py). Never the real agy, no network, no
//! screen. Every wait has a timeout and every test ends with the agent process gone.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pyro_studio::threads::providers::antigravity::AntigravityFactory;
use pyro_studio::threads::*;
use serde_json::{json, Value};

static NEXT: AtomicU32 = AtomicU32::new(0);
const T: Duration = Duration::from_secs(10);

struct Temp(PathBuf);

impl Temp {
    fn new() -> Temp {
        let dir = std::env::temp_dir().join(format!("pst-agy-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Temp(dir.canonicalize().unwrap())
    }

    fn log(&self, name: &str) -> PathBuf {
        self.0.join(format!("{name}.log"))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn script() -> String {
    format!("{}/tests/fixtures/threads_antigravity/fake_acp_agent.py", env!("CARGO_MANIFEST_DIR"))
}

fn factory(scenario: Value, log: &Path) -> AntigravityFactory {
    AntigravityFactory::new()
        .with_program("python3", vec!["-I".into(), script()])
        .with_env("FAKE_ACP_SCENARIO", &scenario.to_string())
        .with_env("FAKE_ACP_LOG", &log.to_string_lossy())
        .with_timeouts(Duration::from_secs(10), Duration::from_secs(3))
}

fn ctx(t: &Temp) -> SessionContext {
    SessionContext { thread: "t1".into(), cwd: t.0.to_string_lossy().into_owned(), model: None, effort: None, mode: RuntimeMode::ApprovalRequired, mcp_servers: vec![], resume_session_id: None }
}

fn run() -> RunId {
    "run-1".to_string()
}

/// Events until `done` accepts one (inclusive).
fn until(h: &SessionHandle, done: impl Fn(&ProviderEvent) -> bool) -> Vec<ProviderEvent> {
    let mut out = vec![];
    let end = Instant::now() + T;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        match h.events.recv_timeout(left) {
            Ok(e) => {
                let stop = done(&e);
                out.push(e);
                if stop {
                    return out;
                }
            }
            Err(e) => panic!("no event ({e:?}); got so far: {out:#?}"),
        }
    }
}

fn is_end(e: &ProviderEvent) -> bool {
    matches!(e, ProviderEvent::RunCompleted { .. } | ProviderEvent::RunFailed { .. } | ProviderEvent::RunInterrupted { .. } | ProviderEvent::SessionFailed { .. })
}

fn until_end(h: &SessionHandle) -> Vec<ProviderEvent> {
    until(h, is_end)
}

fn deltas(events: &[ProviderEvent]) -> String {
    events.iter().filter_map(|e| if let ProviderEvent::ItemDelta { text, .. } = e { Some(text.as_str()) } else { None }).collect()
}

fn failure(events: &[ProviderEvent]) -> String {
    match events.last() {
        Some(ProviderEvent::RunFailed { message, .. } | ProviderEvent::SessionFailed { message, .. }) => message.clone(),
        other => panic!("expected a failed run or session, got {other:?}"),
    }
}

/// Every message the fake received, in order.
fn recvs(log: &Path) -> Vec<Value> {
    std::fs::read_to_string(log).unwrap_or_default().lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter_map(|v| v.get("recv").cloned()).collect()
}

fn calls(log: &Path, method: &str) -> Vec<Value> {
    recvs(log).into_iter().filter(|m| m["method"] == method).map(|m| m["params"].clone()).collect()
}

fn replies(log: &Path) -> Vec<Value> {
    recvs(log).into_iter().filter(|m| m.get("method").is_none()).collect()
}

fn agent_pid(log: &Path) -> i32 {
    let text = std::fs::read_to_string(log).expect("the fake wrote its log");
    let first: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    first["started"]["pid"].as_i64().unwrap() as i32
}

fn started(log: &Path) -> Value {
    let text = std::fs::read_to_string(log).unwrap();
    serde_json::from_str::<Value>(text.lines().next().unwrap()).unwrap()["started"].clone()
}

fn assert_gone(pid: i32) {
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        // SAFETY: signal 0 only checks that the process exists.
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        if !alive {
            return;
        }
        assert!(Instant::now() < end, "the agent process {pid} is still running");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Starts a session and waits for the answer to the handshake.
fn open(t: &Temp, scenario: Value, name: &str, tweak: impl FnOnce(&mut SessionContext)) -> (SessionHandle, PathBuf) {
    let log = t.log(name);
    let mut c = ctx(t);
    tweak(&mut c);
    let h = factory(scenario, &log).start(c).expect("the session starts");
    (h, log)
}

fn started_id(h: &SessionHandle) -> String {
    match until(h, |e| matches!(e, ProviderEvent::SessionStarted { .. })).pop() {
        Some(ProviderEvent::SessionStarted { session_id }) => session_id,
        other => panic!("{other:?}"),
    }
}

fn finish(mut h: SessionHandle, log: &Path) {
    let pid = agent_pid(log);
    h.session.shutdown();
    assert_gone(pid);
}

fn text_op(s: &str) -> Value {
    json!({"text": s})
}

// ----- handshake ------------------------------------------------------------------------------

#[test]
fn initialize_then_new_session_with_cwd_and_no_client_capabilities() {
    let t = Temp::new();
    let (h, log) = open(&t, json!({}), "a", |_| {});
    assert_eq!(started_id(&h), "sess-new-1");
    let init = &calls(&log, "initialize")[0];
    assert_eq!(init["protocolVersion"], 1);
    assert_eq!(init["clientCapabilities"], json!({"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false}));
    assert_eq!(init["clientInfo"]["name"], "pyro-studio");
    assert_eq!(calls(&log, "authenticate"), vec![json!({"methodId": "oauth-personal"})]);
    let new = &calls(&log, "session/new")[0];
    assert_eq!(new["cwd"], t.0.to_string_lossy().as_ref());
    assert_eq!(new["mcpServers"], json!([]));
    let info = started(&log);
    assert_eq!(info["argv"].as_array().unwrap().len(), 0, "the script gets no extra arguments: {info}");
    assert_eq!(info["browser"], "true", "a sign-in must not open a browser");
    assert_eq!(info["cwd"], t.0.to_string_lossy().as_ref());
    finish(h, &log);
}

#[test]
fn authentication_is_skipped_when_off_and_retried_when_the_session_asks_for_it() {
    let t = Temp::new();
    let log = t.log("off");
    let mut h = factory(json!({}), &log).with_auth_method(None).start(ctx(&t)).unwrap();
    started_id(&h);
    assert!(calls(&log, "authenticate").is_empty());
    h.session.shutdown();

    // The agent lists no method but answers "auth required" (-32000) until authenticated.
    let (h, log) = open(&t, json!({"authMethods": [], "new_auth_required": true}), "retry", |_| {});
    assert_eq!(started_id(&h), "sess-new-1");
    assert_eq!(calls(&log, "authenticate").len(), 1);
    assert_eq!(calls(&log, "session/new").len(), 2);
    finish(h, &log);
}

#[test]
fn a_sign_in_prompt_on_stdout_fails_the_turn_in_plain_words() {
    let t = Temp::new();
    let (mut h, log) = open(&t, json!({"login_banner": true}), "login", |_| {});
    h.session.send_turn(&run(), "hi").unwrap();
    let message = failure(&until_end(&h));
    assert!(message.contains("not signed in"), "{message}");
    assert_gone(agent_pid(&log));
    assert!(h.session.send_turn(&"run-2".into(), "again").is_err(), "a dead session refuses work");
}

#[test]
fn an_agent_that_dies_at_start_fails_the_waiting_turn_with_its_last_words() {
    let t = Temp::new();
    let (mut h, _log) = open(&t, json!({"die_on_init": true}), "die", |_| {});
    h.session.send_turn(&run(), "hi").unwrap();
    let message = failure(&until_end(&h));
    assert!(message.contains("ended unexpectedly") && message.contains("cannot start"), "{message}");
}

#[test]
fn an_agent_that_never_answers_initialize_times_out() {
    let t = Temp::new();
    let log = t.log("hang");
    let mut h = factory(json!({"hang_on_init": true}), &log).with_timeouts(Duration::from_secs(1), Duration::from_secs(1)).start(ctx(&t)).unwrap();
    h.session.send_turn(&run(), "hi").unwrap();
    let message = failure(&until_end(&h));
    assert!(message.contains("did not answer within 1 seconds"), "{message}");
    assert_gone(agent_pid(&log));
}

#[test]
fn a_missing_program_is_a_start_error() {
    let t = Temp::new();
    let err = AntigravityFactory::new().with_program("/nonexistent/agy-nope", vec![]).start(ctx(&t)).err().expect("fails");
    assert!(err.contains("could not be started"), "{err}");
}

// ----- resume ---------------------------------------------------------------------------------

#[test]
fn resume_uses_session_resume_with_the_stored_id() {
    let t = Temp::new();
    let (h, log) = open(&t, json!({}), "res", |c| c.resume_session_id = Some("old-7".into()));
    assert_eq!(started_id(&h), "old-7");
    let r = &calls(&log, "session/resume")[0];
    assert_eq!(r["sessionId"], "old-7");
    assert_eq!(r["cwd"], t.0.to_string_lossy().as_ref());
    assert!(calls(&log, "session/new").is_empty());
    finish(h, &log);
}

#[test]
fn resume_falls_back_to_session_load_and_ignores_the_replayed_history() {
    let t = Temp::new();
    let replay = json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "OLD HISTORY"}});
    let scn = json!({"agentCapabilities": {"loadSession": true}, "load_replay": [replay]});
    let (mut h, log) = open(&t, scn, "load", |c| c.resume_session_id = Some("old-8".into()));
    assert_eq!(started_id(&h), "old-8");
    assert_eq!(calls(&log, "session/load")[0]["sessionId"], "old-8");
    h.session.send_turn(&run(), "hi").unwrap();
    let events = until_end(&h);
    assert!(!deltas(&events).contains("OLD"), "{events:?}");
    finish(h, &log);
}

#[test]
fn a_conversation_the_agent_no_longer_has_starts_a_new_one() {
    let t = Temp::new();
    let (h, log) = open(&t, json!({"resume_fails": true}), "gone", |c| c.resume_session_id = Some("old-9".into()));
    assert_eq!(started_id(&h), "sess-new-1");
    assert_eq!(calls(&log, "session/resume").len(), 1);
    assert_eq!(calls(&log, "session/new").len(), 1);
    finish(h, &log);
}

// ----- updates --------------------------------------------------------------------------------

#[test]
fn message_chunks_stream_into_one_assistant_item() {
    let t = Temp::new();
    let scn = json!({"prompts": [[text_op("Hel"), text_op("lo "), text_op("there")]]});
    let (mut h, log) = open(&t, scn, "text", |_| {});
    h.session.send_turn(&run(), "say hi").unwrap();
    let events = until_end(&h);
    assert_eq!(deltas(&events), "Hello there");
    let started: Vec<_> = events.iter().filter(|e| matches!(e, ProviderEvent::ItemStarted { kind: ItemKind::AssistantText, .. })).collect();
    assert_eq!(started.len(), 1);
    let n = events.len();
    assert!(matches!(events[n - 2], ProviderEvent::ItemCompleted { status: ItemStatus::Completed, .. }), "the item closes before the run ends: {events:?}");
    assert!(matches!(events[n - 1], ProviderEvent::RunCompleted { .. }));
    let prompt = &calls(&log, "session/prompt")[0];
    assert_eq!(prompt["sessionId"], "sess-new-1");
    assert_eq!(prompt["prompt"], json!([{"type": "text", "text": "say hi"}]));
    finish(h, &log);
}

#[test]
fn thought_chunks_are_reasoning_and_switch_items_with_the_text() {
    let t = Temp::new();
    let scn = json!({"prompts": [[{"thought": "hm"}, {"thought": "mm"}, text_op("answer")]]});
    let (mut h, log) = open(&t, scn, "thought", |_| {});
    h.session.send_turn(&run(), "q").unwrap();
    let events = until_end(&h);
    let kinds: Vec<_> = events.iter().filter_map(|e| if let ProviderEvent::ItemStarted { kind, .. } = e { Some(kind.clone()) } else { None }).collect();
    assert_eq!(kinds, vec![ItemKind::Reasoning, ItemKind::AssistantText]);
    let mut ids: Vec<_> = events.iter().filter_map(|e| if let ProviderEvent::ItemStarted { item, .. } = e { Some(item.clone()) } else { None }).collect();
    ids.dedup();
    assert_eq!(ids.len(), 2);
    finish(h, &log);
}

#[test]
fn a_tool_call_runs_from_pending_to_completed_with_its_output() {
    let t = Temp::new();
    let ops = json!([
        {"update": {"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "Run ls", "kind": "execute", "status": "pending", "rawInput": {"command": "ls"}}},
        {"update": {"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "in_progress"}},
        {"update": {"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "completed", "content": [{"type": "content", "content": {"type": "text", "text": "a.txt"}}]}},
        {"update": {"sessionUpdate": "tool_call", "toolCallId": "c2", "title": "Read x", "kind": "read", "status": "pending"}},
        {"update": {"sessionUpdate": "tool_call_update", "toolCallId": "c2", "status": "failed", "rawOutput": "no such file"}},
        {"update": {"sessionUpdate": "tool_call_update", "toolCallId": "c2", "status": "completed"}}
    ]);
    let (mut h, log) = open(&t, json!({"prompts": [ops]}), "tool", |_| {});
    h.session.send_turn(&run(), "go").unwrap();
    let events = until_end(&h);
    let started: Vec<_> = events.iter().filter_map(|e| if let ProviderEvent::ItemStarted { kind, .. } = e { Some(kind.clone()) } else { None }).collect();
    assert_eq!(started, vec![ItemKind::ToolCall { name: "Run ls".into(), input: r#"{"command":"ls"}"#.into() }, ItemKind::ToolCall { name: "Read x".into(), input: String::new() }]);
    let done: Vec<_> = events.iter().filter_map(|e| if let ProviderEvent::ItemCompleted { status, output, .. } = e { Some((*status, output.clone())) } else { None }).collect();
    assert_eq!(done, vec![(ItemStatus::Completed, Some("a.txt".into())), (ItemStatus::Failed, Some("no such file".into()))], "a finished call stays finished");
    finish(h, &log);
}

#[test]
fn an_edit_tool_call_with_a_diff_is_a_file_change() {
    let t = Temp::new();
    let ops = json!([
        {"update": {"sessionUpdate": "tool_call", "toolCallId": "e1", "title": "Edit src/a.rs", "kind": "edit", "status": "pending", "locations": [{"path": "/w/src/a.rs", "line": 3}],
            "content": [{"type": "diff", "path": "/w/src/a.rs", "oldText": "a", "newText": "b"}]}},
        {"update": {"sessionUpdate": "tool_call_update", "toolCallId": "e1", "status": "completed"}}
    ]);
    let (mut h, log) = open(&t, json!({"prompts": [ops]}), "edit", |_| {});
    h.session.send_turn(&run(), "edit").unwrap();
    let events = until_end(&h);
    assert!(events.contains(&ProviderEvent::ItemStarted { run: run(), item: "run-1-i1".into(), parent: None, kind: ItemKind::FileChange { path: "/w/src/a.rs".into(), summary: "Edit src/a.rs".into() } }), "{events:?}");
    assert!(events.iter().any(|e| matches!(e, ProviderEvent::ItemCompleted { status: ItemStatus::Completed, .. })));
    finish(h, &log);
}

#[test]
fn a_plan_is_shown_once_per_change_and_unknown_updates_are_tolerated() {
    let t = Temp::new();
    let plan = |s: &str| json!({"update": {"sessionUpdate": "plan", "entries": [{"content": "step one", "priority": "high", "status": s}]}});
    let ops = json!([
        plan("pending"), plan("pending"), plan("completed"),
        {"update": {"sessionUpdate": "usage_update", "used": 10, "size": 100}},
        {"update": {"sessionUpdate": "something_from_the_future", "x": 1}},
        {"update": {"sessionUpdate": "available_commands_update", "availableCommands": []}},
        text_op("done")
    ]);
    let (mut h, log) = open(&t, json!({"prompts": [ops]}), "plan", |_| {});
    h.session.send_turn(&run(), "plan").unwrap();
    let events = until_end(&h);
    let plans: Vec<_> = events.iter().filter_map(|e| if let ProviderEvent::ItemStarted { kind: ItemKind::Plan { text }, .. } = e { Some(text.clone()) } else { None }).collect();
    assert_eq!(plans, vec!["[ ] step one".to_string(), "[x] step one".to_string()]);
    assert_eq!(deltas(&events), "done");
    // The context window the agent reported rides on the run's usage.
    assert!(matches!(events.last(), Some(ProviderEvent::RunCompleted { usage: Usage { context_used: Some(10), context_size: Some(100), .. }, .. })), "{events:?}");
    finish(h, &log);
}

// ----- permissions ----------------------------------------------------------------------------

fn permission_script(kind: &str, title: &str, raw: Value) -> Value {
    let options = json!([
        {"optionId": "allow-once", "name": "Allow", "kind": "allow_once"},
        {"optionId": "allow-always", "name": "Always", "kind": "allow_always"},
        {"optionId": "reject-once", "name": "Reject", "kind": "reject_once"}
    ]);
    json!({"prompts": [[
        {"request": {"method": "session/request_permission", "params": {
            "toolCall": {"toolCallId": "p1", "title": title, "kind": kind, "status": "pending", "rawInput": raw, "locations": [{"path": "/w/f.txt"}]},
            "options": options}},
         "then": {
            "selected:allow-once": [text_op("once")],
            "selected:allow-always": [text_op("always")],
            "selected:reject-once": [text_op("rejected")],
            "cancelled": [text_op("cancelled")]}}
    ]]})
}

fn decide(kind: &str, decision: Decision) -> (String, Value) {
    let t = Temp::new();
    let (mut h, log) = open(&t, permission_script(kind, "Run ls -la", json!({"command": "ls -la"})), "perm", |_| {});
    h.session.send_turn(&run(), "go").unwrap();
    let opened = until(&h, |e| matches!(e, ProviderEvent::RequestOpened { .. })).pop().unwrap();
    let ProviderEvent::RequestOpened { request_id, request, .. } = opened else { unreachable!() };
    h.session.respond(&request_id, &RequestResponse::Decision { decision });
    let events = until_end(&h);
    let reply = replies(&log).into_iter().next().expect("the fake got an answer");
    finish(h, &log);
    (deltas(&events), json!({"request": serde_json::to_value(&request).unwrap(), "reply": reply["result"]}))
}

#[test]
fn an_execute_permission_is_a_command_approval_and_accept_picks_allow_once() {
    let (text, seen) = decide("execute", Decision::Accept);
    assert_eq!(text, "once");
    assert_eq!(seen["request"], json!({"type": "command_approval", "command": "ls -la"}));
    assert_eq!(seen["reply"], json!({"outcome": {"outcome": "selected", "optionId": "allow-once"}}));
}

#[test]
fn decline_picks_reject_once_and_accept_for_session_picks_allow_always() {
    assert_eq!(decide("execute", Decision::Decline).0, "rejected");
    assert_eq!(decide("execute", Decision::AcceptForSession).0, "always");
}

#[test]
fn cancel_answers_cancelled() {
    let (text, seen) = decide("execute", Decision::Cancel);
    assert_eq!(text, "cancelled");
    assert_eq!(seen["reply"], json!({"outcome": {"outcome": "cancelled"}}));
}

#[test]
fn edit_and_other_kinds_map_to_file_change_and_generic_requests() {
    let (_, seen) = decide("edit", Decision::Accept);
    assert_eq!(seen["request"], json!({"type": "file_change_approval", "path": "/w/f.txt", "summary": "Run ls -la"}));
    let (_, seen) = decide("fetch", Decision::Accept);
    assert_eq!(seen["request"], json!({"type": "permission", "what": "Run ls -la"}));
}

#[test]
fn interrupting_while_a_request_waits_answers_it_cancelled_and_sends_session_cancel() {
    let t = Temp::new();
    let scn = permission_script("execute", "Run rm", json!({"command": "rm x"}));
    let (mut h, log) = open(&t, scn, "permcancel", |_| {});
    h.session.send_turn(&run(), "go").unwrap();
    until(&h, |e| matches!(e, ProviderEvent::RequestOpened { .. }));
    h.session.interrupt();
    let end = Instant::now() + T;
    while calls(&log, "session/cancel").is_empty() {
        assert!(Instant::now() < end, "no session/cancel");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(replies(&log)[0]["result"], json!({"outcome": {"outcome": "cancelled"}}));
    finish(h, &log);
}

// ----- interrupt and steer --------------------------------------------------------------------

#[test]
fn interrupt_sends_session_cancel_is_silent_and_the_next_turn_waits_for_the_answer() {
    let t = Temp::new();
    let scn = json!({"prompts": [[text_op("working"), {"wait_cancel": true}, text_op("LATE")], [text_op("again")]]});
    let (mut h, log) = open(&t, scn, "cancel", |_| {});
    h.session.send_turn(&run(), "long").unwrap();
    until(&h, |e| matches!(e, ProviderEvent::ItemDelta { .. }));
    h.session.interrupt();
    h.session.send_turn(&"run-2".into(), "next").unwrap();
    let events = until_end(&h);
    // Nothing of run-1 comes after the interrupt; the answer `cancelled` is not a failure.
    assert!(events.iter().all(|e| !matches!(e, ProviderEvent::RunFailed { .. })), "{events:?}");
    assert!(events.iter().all(|e| match e {
        ProviderEvent::ItemDelta { run, .. } | ProviderEvent::RunCompleted { run, .. } => run == "run-2",
        _ => true,
    }));
    assert_eq!(deltas(&events), "again");
    let methods: Vec<_> = recvs(&log).into_iter().filter_map(|m| m["method"].as_str().map(str::to_string)).collect();
    let cancel_at = methods.iter().position(|m| m == "session/cancel").expect("cancel sent");
    let second_prompt = methods.iter().rposition(|m| m == "session/prompt").unwrap();
    assert!(cancel_at < second_prompt, "{methods:?}");
    finish(h, &log);
}

#[test]
fn a_second_prompt_steers_the_turn_and_the_run_ends_once() {
    let t = Temp::new();
    let scn = json!({"prompts": [[text_op("a"), {"wait_steer": true}, text_op("b")]]});
    let (mut h, log) = open(&t, scn, "steer", |_| {});
    h.session.send_turn(&run(), "first").unwrap();
    until(&h, |e| matches!(e, ProviderEvent::ItemDelta { .. }));
    h.session.steer("also this").unwrap();
    let events = until_end(&h);
    assert!(matches!(events.last(), Some(ProviderEvent::RunCompleted { .. })), "{events:?}");
    assert_eq!(events.iter().filter(|e| is_end(e)).count(), 1);
    assert!(deltas(&events).ends_with('b'));
    let prompts = calls(&log, "session/prompt");
    assert_eq!(prompts.len(), 2);
    assert_eq!(prompts[1]["prompt"][0]["text"], "also this");
    assert!(h.events.recv_timeout(Duration::from_millis(300)).is_err(), "no event after the end");
    finish(h, &log);
}

#[test]
fn steering_an_idle_session_is_refused_in_plain_words() {
    let t = Temp::new();
    let (mut h, log) = open(&t, json!({}), "idle", |_| {});
    started_id(&h);
    let err = h.session.steer("x").unwrap_err();
    assert!(err.contains("no turn in progress"), "{err}");
    h.session.send_turn(&run(), "hi").unwrap();
    until_end(&h);
    assert!(h.session.steer("late").is_err(), "a finished turn cannot be steered");
    finish(h, &log);
}

// ----- session settings -----------------------------------------------------------------------

#[test]
fn mcp_servers_go_into_session_new_as_stdio_configs() {
    let t = Temp::new();
    let server = McpServerConfig { name: "studio".into(), command: "/bin/studio-mcp".into(), args: vec!["--stdio".into()], env: [("TOKEN".to_string(), "abc".to_string())].into() };
    let (h, log) = open(&t, json!({}), "mcp", |c| c.mcp_servers = vec![server]);
    started_id(&h);
    assert_eq!(calls(&log, "session/new")[0]["mcpServers"], json!([{"name": "studio", "command": "/bin/studio-mcp", "args": ["--stdio"], "env": [{"name": "TOKEN", "value": "abc"}]}]));
    finish(h, &log);
}

fn wait_for_call(log: &Path, method: &str, count: usize) -> Vec<Value> {
    let end = Instant::now() + T;
    loop {
        let c = calls(log, method);
        if c.len() >= count {
            return c;
        }
        assert!(Instant::now() < end, "no {method} (have {c:?})");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn modes_map_auto_to_auto_and_everything_else_to_default() {
    let t = Temp::new();
    let modes = json!({"modes": {"currentModeId": "default", "availableModes": [{"id": "default", "name": "Default"}, {"id": "auto", "name": "Auto"}]}});
    let (mut h, log) = open(&t, json!({"session": modes}), "mode", |c| c.mode = RuntimeMode::Auto);
    started_id(&h);
    assert_eq!(wait_for_call(&log, "session/set_mode", 1)[0]["modeId"], "auto", "the mode applies at start");
    h.session.set_mode(RuntimeMode::FullAccess);
    assert_eq!(wait_for_call(&log, "session/set_mode", 2)[1]["modeId"], "default", "agy has no yolo: the orchestrator decides");
    h.session.set_mode(RuntimeMode::AutoAcceptEdits);
    h.session.set_mode(RuntimeMode::Auto);
    assert_eq!(wait_for_call(&log, "session/set_mode", 3)[2]["modeId"], "auto");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(calls(&log, "session/set_mode").len(), 3, "a mode that is already set is not sent again");
    finish(h, &log);
}

#[test]
fn a_mode_config_option_is_used_when_the_agent_has_one_and_no_mode_when_it_has_none() {
    let t = Temp::new();
    let opts = json!({"configOptions": [{"id": "mode", "category": "mode", "type": "select", "currentValue": "default", "options": [{"value": "default", "name": "D"}, {"value": "auto", "name": "A"}]}]});
    let (h, log) = open(&t, json!({"session": opts}), "modeopt", |c| c.mode = RuntimeMode::Auto);
    started_id(&h);
    let c = &wait_for_call(&log, "session/set_config_option", 1)[0];
    assert_eq!((c["configId"].as_str(), c["value"].as_str()), (Some("mode"), Some("auto")));
    assert!(calls(&log, "session/set_mode").is_empty());
    finish(h, &log);

    let (h, log) = open(&t, json!({}), "nomode", |c| c.mode = RuntimeMode::Auto);
    started_id(&h);
    std::thread::sleep(Duration::from_millis(200));
    assert!(calls(&log, "session/set_mode").is_empty() && calls(&log, "session/set_config_option").is_empty());
    finish(h, &log);
}

#[test]
fn model_and_effort_apply_as_far_as_the_agent_lists_them() {
    let t = Temp::new();
    let session = json!({
        "models": {"currentModelId": "m-a", "availableModels": [{"modelId": "m-a", "name": "A"}, {"modelId": "m-b", "name": "B"}]},
        "configOptions": [{"id": "effort", "category": "thought_level", "type": "select", "currentValue": "low", "options": [{"value": "low", "name": "L"}, {"value": "high", "name": "H"}]}]
    });
    let (mut h, log) = open(&t, json!({"session": session}), "model", |c| {
        c.model = Some("m-b".into());
        c.effort = Some("high".into());
    });
    started_id(&h);
    assert_eq!(wait_for_call(&log, "session/set_model", 1)[0], json!({"sessionId": "sess-new-1", "modelId": "m-b"}));
    let c = &wait_for_call(&log, "session/set_config_option", 1)[0];
    assert_eq!((c["configId"].as_str(), c["value"].as_str()), (Some("effort"), Some("high")));
    h.session.set_model(Some("not-listed"), Some("max"));
    h.session.set_model(Some("m-a"), Some("high"));
    assert_eq!(wait_for_call(&log, "session/set_model", 2)[1]["modelId"], "m-a");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(calls(&log, "session/set_model").len(), 2, "an unlisted model is not sent");
    assert_eq!(calls(&log, "session/set_config_option").len(), 1, "an unlisted effort is not sent");
    finish(h, &log);
}

#[test]
fn the_model_list_and_a_later_title_update_become_session_info() {
    let t = Temp::new();
    let session = json!({"models": {"currentModelId": "m-a", "availableModels": [{"modelId": "m-a", "name": "Model A"}, {"modelId": "m-b"}]}});
    let scn = json!({"session": session, "prompts": [[{"update": {"sessionUpdate": "session_info_update", "title": "Fix the pricing page"}}, {"update": {"sessionUpdate": "session_info_update", "title": "  "}}, text_op("ok")]]});
    let (mut h, log) = open(&t, scn, "info", |_| {});
    let first = until(&h, |e| matches!(e, ProviderEvent::SessionInfo { .. }));
    match first.last() {
        Some(ProviderEvent::SessionInfo { title: None, models: Some(m), current_model: Some(c) }) => {
            assert_eq!(m, &vec![ModelOption { id: "m-a".into(), name: "Model A".into() }, ModelOption { id: "m-b".into(), name: "m-b".into() }], "a model without a name is shown by its id");
            assert_eq!(c, "m-a");
        }
        other => panic!("{other:?}"),
    }
    h.session.send_turn(&run(), "go").unwrap();
    let events = until_end(&h);
    let titles: Vec<_> = events.iter().filter_map(|e| if let ProviderEvent::SessionInfo { title: Some(t), .. } = e { Some(t.clone()) } else { None }).collect();
    assert_eq!(titles, vec!["Fix the pricing page"], "a blank title is not reported");
    finish(h, &log);
}

// ----- how a turn ends ------------------------------------------------------------------------

fn stop_run(stop: Value) -> Vec<ProviderEvent> {
    let t = Temp::new();
    let (mut h, log) = open(&t, json!({"prompts": [[stop]]}), "stop", |_| {});
    h.session.send_turn(&run(), "go").unwrap();
    let events = until_end(&h);
    finish(h, &log);
    events
}

#[test]
fn stop_reasons_end_the_run_in_plain_words() {
    let done = stop_run(json!({"stop": "end_turn", "usage": {"inputTokens": 12, "outputTokens": 34}}));
    assert_eq!(done.last(), Some(&ProviderEvent::RunCompleted { run: run(), usage: Usage::tokens(12, 34) }));
    assert!(failure(&stop_run(json!({"stop": "max_tokens"}))).contains("token limit"));
    assert!(failure(&stop_run(json!({"stop": "max_turn_requests"}))).contains("limit of model requests"));
    assert!(failure(&stop_run(json!({"stop": "refusal"}))).contains("refused"));
    assert!(matches!(stop_run(json!({"stop": "cancelled"})).last(), Some(ProviderEvent::RunInterrupted { .. })), "a cancel is an interrupt, not a failure");
    assert!(failure(&stop_run(json!({"stop": "brand_new_reason"}))).contains("brand_new_reason"));
    let err = failure(&stop_run(json!({"error": {"code": -32603, "message": "Internal error"}})));
    assert!(err.contains("Internal error"), "{err}");
}

#[test]
fn a_process_that_dies_mid_turn_fails_the_run_and_closes_the_session() {
    let t = Temp::new();
    let (mut h, log) = open(&t, json!({"prompts": [[text_op("half"), {"exit": 3}]]}), "death", |_| {});
    h.session.send_turn(&run(), "go").unwrap();
    let events = until_end(&h);
    assert!(failure(&events).contains("ended unexpectedly"));
    let closed = loop {
        match h.events.recv_timeout(T) {
            Ok(_) => continue,
            Err(e) => break e,
        }
    };
    assert_eq!(closed, RecvTimeoutError::Disconnected, "the orchestrator learns the session is gone");
    assert!(h.session.send_turn(&"run-2".into(), "again").is_err());
    h.session.shutdown();
    assert_gone(agent_pid(&log));
}

#[test]
fn a_garbage_line_fails_the_run_without_a_panic_and_leaves_no_process() {
    let t = Temp::new();
    let (mut h, log) = open(&t, json!({"prompts": [[text_op("ok"), {"garbage": "this is not json {"}, {"sleep": 30}]]}), "garbage", |_| {});
    h.session.send_turn(&run(), "go").unwrap();
    let events = until_end(&h);
    let message = failure(&events);
    assert!(message.contains("not protocol output") && message.contains("this is not json"), "{message}");
    assert_gone(agent_pid(&log));
}

#[test]
fn requests_the_client_does_not_serve_get_method_not_found_and_the_turn_goes_on() {
    let t = Temp::new();
    let ask = |m: &str| json!({"request": {"method": m, "params": {"path": "/x"}}, "then": {"default": [text_op("saw-reply")]}});
    let scn = json!({"prompts": [[ask("fs/read_text_file"), ask("terminal/create"), ask("vendor/unknown")]]});
    let (mut h, log) = open(&t, scn, "unknown", |_| {});
    h.session.send_turn(&run(), "go").unwrap();
    let events = until_end(&h);
    assert!(matches!(events.last(), Some(ProviderEvent::RunCompleted { .. })), "{events:?}");
    assert_eq!(deltas(&events), "saw-replysaw-replysaw-reply");
    let codes: Vec<_> = replies(&log).iter().map(|r| r["error"]["code"].clone()).collect();
    assert_eq!(codes, vec![json!(-32601); 3]);
    finish(h, &log);
}

#[test]
fn shutdown_mid_turn_kills_the_agent_and_returns_promptly() {
    let t = Temp::new();
    let (mut h, log) = open(&t, json!({"prompts": [[text_op("busy"), {"wait_cancel": true}]]}), "shutdown", |_| {});
    h.session.send_turn(&run(), "go").unwrap();
    until(&h, |e| matches!(e, ProviderEvent::ItemDelta { .. }));
    let pid = agent_pid(&log);
    let at = Instant::now();
    h.session.shutdown();
    assert!(at.elapsed() < Duration::from_secs(5));
    assert_gone(pid);
    h.session.shutdown();
}

#[test]
fn dropping_the_handle_also_ends_the_agent() {
    let t = Temp::new();
    let (h, log) = open(&t, json!({}), "drop", |_| {});
    let pid = {
        let mut h = h;
        started_id(&h);
        let pid = agent_pid(&log);
        h.session = Box::new(NoSession);
        pid
    };
    assert_gone(pid);
}

struct NoSession;
impl ProviderSession for NoSession {
    fn send_turn(&mut self, _: &RunId, _: &str) -> Result<(), String> {
        Err("none".into())
    }
    fn steer(&mut self, _: &str) -> Result<(), String> {
        Err("none".into())
    }
    fn interrupt(&mut self) {}
    fn respond(&mut self, _: &RequestId, _: &RequestResponse) {}
    fn set_model(&mut self, _: Option<&str>, _: Option<&str>) {}
    fn set_mode(&mut self, _: RuntimeMode) {}
    fn shutdown(&mut self) {}
}

// ----- through the orchestrator ---------------------------------------------------------------

fn orchestrator(dir: &Path, f: AntigravityFactory) -> Orchestrator {
    let mut opts = Options::new(dir.join("data"));
    opts.checkpoints = false;
    Orchestrator::open(opts, vec![("antigravity".to_string(), Arc::new(f) as Factory)]).unwrap()
}

fn create(o: &Orchestrator, cwd: &Path, mode: RuntimeMode) {
    o.dispatch(Envelope::new("create", "t1", Command::CreateThread { workspace: "ws".into(), cwd: cwd.to_string_lossy().into_owned(), provider: "antigravity".into(), title: None, model: None, effort: None, mode })).unwrap();
}

fn send(o: &Orchestrator, id: &str) {
    o.dispatch(Envelope::new(format!("cmd-{id}"), "t1", Command::SendMessage { message_id: id.into(), text: format!("text of {id}") })).unwrap();
}

fn wait(o: &Orchestrator, what: &str, f: impl Fn(&ThreadProjection) -> bool) -> ThreadProjection {
    o.wait_for("t1", T, f).unwrap_or_else(|| panic!("timed out waiting for {what}: {:?}", o.projection("t1").map(|p| (p.status, p.runs, p.pending))))
}

fn assistant_texts(p: &ThreadProjection) -> Vec<String> {
    p.items.iter().filter_map(|i| if let ItemBody::AssistantText { text, .. } = &i.body { Some(text.clone()) } else { None }).collect()
}

#[test]
fn orchestrator_send_stream_complete() {
    let t = Temp::new();
    let log = t.log("o1");
    let scn = json!({"prompts": [[text_op("Hel"), text_op("lo"), {"stop": "end_turn", "usage": {"inputTokens": 2, "outputTokens": 3}}]]});
    let o = orchestrator(&t.0, factory(scn, &log));
    create(&o, &t.0, RuntimeMode::ApprovalRequired);
    send(&o, "m1");
    let p = wait(&o, "the run to finish", |p| p.status == ThreadStatus::Idle && !p.runs.is_empty() && p.active_run().is_none());
    assert_eq!(assistant_texts(&p), vec!["Hello".to_string()]);
    assert_eq!(p.runs[0].status, RunStatus::Completed);
    assert_eq!(p.runs[0].usage, Some(Usage::tokens(2, 3)));
    assert_eq!(p.provider_session_id.as_deref(), Some("sess-new-1"));
    let pid = agent_pid(&log);
    drop(o);
    assert_gone(pid);
}

#[test]
fn orchestrator_approval_round_trip() {
    let t = Temp::new();
    let log = t.log("o2");
    let o = orchestrator(&t.0, factory(permission_script("execute", "Run ls", json!({"command": "ls"})), &log));
    create(&o, &t.0, RuntimeMode::ApprovalRequired);
    send(&o, "m1");
    let p = wait(&o, "the request", |p| p.status == ThreadStatus::WaitingForUser && !p.pending.is_empty());
    assert_eq!(p.pending[0].request, RuntimeRequestKind::CommandApproval { command: "ls".into() });
    let id = p.pending[0].request_id.clone();
    o.dispatch(Envelope::new("answer", "t1", Command::RespondToRequest { request_id: id, response: RequestResponse::Decision { decision: Decision::Accept } })).unwrap();
    let p = wait(&o, "the run to finish", |p| p.status == ThreadStatus::Idle && p.active_run().is_none() && !p.runs.is_empty());
    assert_eq!(assistant_texts(&p), vec!["once".to_string()]);
    assert_eq!(replies(&log)[0]["result"]["outcome"]["optionId"], "allow-once");
}

#[test]
fn orchestrator_restart_hands_the_stored_session_id_to_the_agent() {
    let t = Temp::new();
    let log1 = t.log("o3a");
    let o = orchestrator(&t.0, factory(json!({}), &log1));
    create(&o, &t.0, RuntimeMode::ApprovalRequired);
    send(&o, "m1");
    wait(&o, "the first run", |p| p.status == ThreadStatus::Idle && p.runs.len() == 1 && p.active_run().is_none());
    drop(o);
    assert_gone(agent_pid(&log1));

    let log2 = t.log("o3b");
    let o = orchestrator(&t.0, factory(json!({"prompts": [[text_op("welcome back")]]}), &log2));
    send(&o, "m2");
    let p = wait(&o, "the second run", |p| p.status == ThreadStatus::Idle && p.runs.len() == 2 && p.active_run().is_none());
    assert_eq!(calls(&log2, "session/resume")[0]["sessionId"], "sess-new-1");
    assert!(calls(&log2, "session/new").is_empty());
    assert!(assistant_texts(&p).contains(&"welcome back".to_string()));
}

// ----- the real thing ---------------------------------------------------------------------------

/// Needs agy installed and signed in; spends a model call. Run by hand:
/// `cargo test --profile test-fast -p pyro-studio --test threads_antigravity -- --ignored live_antigravity_smoke`
#[test]
#[ignore = "runs the real agy and a model call"]
fn live_antigravity_smoke() {
    let t = Temp::new();
    let mut h = AntigravityFactory::new().start(ctx(&t)).expect("agy starts");
    let id = started_id(&h);
    assert!(!id.is_empty());
    h.session.send_turn(&run(), "Reply with the single word: pong").unwrap();
    let events = until(&h, is_end);
    assert!(matches!(events.last(), Some(ProviderEvent::RunCompleted { .. })), "{events:?}");
    assert!(deltas(&events).to_lowercase().contains("pong"));
    h.session.shutdown();
}
