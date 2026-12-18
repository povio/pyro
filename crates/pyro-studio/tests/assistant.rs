//! The assistant against real git, a real `studio-mcp` process and a fake `claude` script that
//! replays a stream recorded from the real CLI (`tests/fixtures/claude-edit-stream.jsonl`).
//! One test (`real_claude_end_to_end`, ignored by default) runs the user's real `claude`.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pyro_studio::assistant::actions::{ActionError, ActionLogEntry, ActionStatus, Actor, Approval};
use pyro_studio::assistant::thread::{AskContext, MessageRole, PermissionMode, ProviderKind, SelectionContext, ThreadEvent, ThreadInfo, ThreadStatus};
use pyro_studio::assistant::{AssistantCore, AssistantListener, AssistantOptions};
use pyro_studio::workspace::{Manager, Options, StartWork, UpdateOutcome};
use serde_json::{json, Value};

static NEXT: AtomicU32 = AtomicU32::new(0);

struct Temp(PathBuf);

impl Temp {
    fn new() -> Temp {
        let dir = std::env::temp_dir().join(format!("pst-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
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

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").current_dir(dir).args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"]).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, body).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

#[derive(Default)]
struct Collect {
    events: Mutex<Vec<(String, ThreadEvent)>>,
    changed: Mutex<Vec<ThreadInfo>>,
    actions: Mutex<Vec<ActionLogEntry>>,
    approvals: Mutex<Vec<Approval>>,
}

impl AssistantListener for Collect {
    fn thread_changed(&self, thread: ThreadInfo) {
        self.changed.lock().unwrap().push(thread);
    }
    fn thread_event(&self, thread: String, event: ThreadEvent) {
        self.events.lock().unwrap().push((thread, event));
    }
    fn action_logged(&self, entry: ActionLogEntry) {
        self.actions.lock().unwrap().push(entry);
    }
    fn approval_needed(&self, approval: Approval) {
        self.approvals.lock().unwrap().push(approval);
    }
    fn approval_resolved(&self, _id: String, _approved: bool) {}
}

impl Collect {
    fn events_of(&self, thread: &str) -> Vec<ThreadEvent> {
        self.events.lock().unwrap().iter().filter(|(t, _)| t == thread).map(|(_, e)| e.clone()).collect()
    }
}

struct Env {
    temp: Temp,
    repo: PathBuf,
    manager: Arc<Manager>,
    project: String,
    core: Arc<AssistantCore>,
    listener: Arc<Collect>,
}

fn env(claude: Option<PathBuf>, strict: bool) -> Env {
    let temp = Temp::new();
    let repo = temp.0.join("app");
    git(&temp.0, &["init", "-q", "-b", "main", "app"]);
    std::fs::write(repo.join("index.html"), "<h1>Hi</h1>\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "First"]);
    let manager = Arc::new(Manager::new(Options { data_dir: Some(temp.0.join("data")), git: None, gh: Some("gh-is-not-installed-here".into()) }));
    let project = manager.open_project(repo.to_string_lossy().into_owned()).unwrap().id;
    let options = AssistantOptions {
        claude: Some(claude.unwrap_or_else(|| PathBuf::from("/nonexistent/claude"))),
        codex: Some(PathBuf::from("/nonexistent/codex")),
        mcp_binary: Some(PathBuf::from(env!("CARGO_BIN_EXE_studio-mcp"))),
        socket: Some(PathBuf::from(format!("/tmp/pst-{}-{}.sock", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)))),
        strict_mcp: strict,
        ..Default::default()
    };
    let core = AssistantCore::new(manager.clone(), None, options);
    let listener = Arc::new(Collect::default());
    core.set_listener(Some(listener.clone()));
    Env { temp, repo, manager, project, core, listener }
}

fn wait_for(what: &str, secs: u64, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while !done() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_idle(e: &Env, thread: &str) -> ThreadInfo {
    wait_for("the run to end", 120, || !e.core.is_running(thread) && e.core.thread(thread).unwrap().status != ThreadStatus::Running);
    e.core.thread(thread).unwrap()
}

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/claude-edit-stream.jsonl");

/// A stand-in `claude`: logs its arguments and prompt, then by a word in the prompt replays
/// the recorded stream (and makes the edit it describes), fails, or sleeps.
fn fake_claude(dir: &Path) -> PathBuf {
    script(
        dir,
        "claude",
        &format!(
            r#"#!/bin/sh
prompt="$(cat)"
echo "ARGS: $*" >> "{dir}/calls.log"
echo "PROMPT: $prompt" >> "{dir}/calls.log"
case "$prompt" in
  *FAIL*) echo "fake claude: no credentials" >&2; exit 3 ;;
  *SLEEP*) echo '{{"type":"system","subtype":"init","session_id":"SLEEPER","model":"fake"}}'; sleep 60; exit 0 ;;
  *EDIT*) printf '<h1>Hello Studio</h1>\n' > index.html ;;
esac
sed "s#/private/tmp/cc-probe#$PWD#g" "{fixture}"
"#,
            dir = dir.display(),
            fixture = FIXTURE
        ),
    )
}

#[test]
fn a_recorded_stream_runs_a_thread_and_resumes_it() {
    let temp = Temp::new();
    let claude = fake_claude(&temp.0);
    let e = env(Some(claude), true);
    let ws = e.manager.start_work(e.project.clone(), StartWork { title: "Heading".into(), ..Default::default() }).unwrap();
    let t = e.core.create_thread(&e.project, &ws.id, ProviderKind::ClaudeCode, None, PermissionMode::Edit, Some("haiku".into())).unwrap();
    let ctx = AskContext { selection: Some(SelectionContext { element: "h1".into(), source_file: Some("index.html".into()), source_line: Some(1), ..Default::default() }), ..Default::default() };
    e.core.ask(&t.id, "EDIT the heading", ctx).unwrap();
    // A second ask while running is refused.
    assert!(matches!(e.core.ask(&t.id, "again", AskContext::default()), Err(pyro_studio::assistant::AssistantError::Busy { .. })));
    let t = wait_idle(&e, &t.id);
    assert_eq!(t.status, ThreadStatus::Idle, "{:?}", t.error);
    assert_eq!(t.session_id.as_deref(), Some("4ce0205b-9b53-4e00-ab42-e8322e5fdba1"));
    assert!(t.cost_usd > 0.0);
    assert_eq!(std::fs::read_to_string(PathBuf::from(ws.path.clone().unwrap()).join("index.html")).unwrap(), "<h1>Hello Studio</h1>\n");
    let roles: Vec<MessageRole> = t.messages.iter().map(|m| m.role).collect();
    assert_eq!(roles.first(), Some(&MessageRole::User));
    assert!(roles.contains(&MessageRole::Tool) && roles.contains(&MessageRole::Assistant));
    assert!(t.messages.iter().any(|m| m.edited_path.as_deref() == Some("index.html") && m.tool_name.as_deref() == Some("Edit") && m.tool_result.is_some()));
    assert!(t.messages.iter().any(|m| m.role == MessageRole::Assistant && m.text.contains("Hello Studio")));
    let events = e.listener.events_of(&t.id);
    assert!(events.iter().any(|ev| matches!(ev, ThreadEvent::TextDelta { .. })));
    assert!(events.iter().any(|ev| matches!(ev, ThreadEvent::ToolCall { name, .. } if name == "Edit")));
    assert!(matches!(events.last(), Some(ThreadEvent::Done { is_error: false, .. })));
    // The CLI was started with the right flags and the context in the prompt.
    let calls = std::fs::read_to_string(temp.0.join("calls.log")).unwrap();
    assert!(calls.contains("ARGS: -p --output-format stream-json --verbose --include-partial-messages --model haiku --permission-mode acceptEdits --allowedTools mcp__studio --mcp-config "), "{calls}");
    assert!(calls.contains("--strict-mcp-config --append-system-prompt "));
    assert!(calls.contains("Starting point: index.html:1"));
    assert!(!calls.contains("--resume"));
    // The next ask resumes the session.
    e.core.ask(&t.id, "and again", AskContext::default()).unwrap();
    wait_idle(&e, &t.id);
    let calls = std::fs::read_to_string(temp.0.join("calls.log")).unwrap();
    assert!(calls.contains("--resume 4ce0205b-9b53-4e00-ab42-e8322e5fdba1"), "{calls}");
    // Threads reload from disk with their session.
    let again = AssistantCore::new(e.manager.clone(), None, AssistantOptions { claude: Some(temp.0.join("claude")), ..Default::default() });
    let reloaded = again.thread(&t.id).unwrap();
    assert_eq!((reloaded.session_id, reloaded.messages.len() > 4), (t.session_id, true));
}

#[test]
fn a_failing_cli_fails_the_thread_with_its_message() {
    let temp = Temp::new();
    let e = env(Some(fake_claude(&temp.0)), true);
    let t = e.core.create_thread(&e.project, "main", ProviderKind::ClaudeCode, None, PermissionMode::ReadOnly, None).unwrap();
    e.core.ask(&t.id, "FAIL please", AskContext::default()).unwrap();
    let t = wait_idle(&e, &t.id);
    assert_eq!(t.status, ThreadStatus::Failed);
    let err = t.error.unwrap();
    assert!(err.contains("exited with") && err.contains("no credentials"), "{err}");
    assert!(e.listener.events_of(&t.id).iter().any(|ev| matches!(ev, ThreadEvent::Failed { .. })));
    // A thread can be asked again after a failure.
    e.core.ask(&t.id, "plain question", AskContext::default()).unwrap();
    assert_eq!(wait_idle(&e, &t.id).status, ThreadStatus::Idle);
}

#[test]
fn stop_ends_the_run_and_its_children() {
    let temp = Temp::new();
    let e = env(Some(fake_claude(&temp.0)), true);
    let t = e.core.create_thread(&e.project, "main", ProviderKind::ClaudeCode, None, PermissionMode::ReadOnly, None).unwrap();
    e.core.ask(&t.id, "SLEEP", AskContext::default()).unwrap();
    wait_for("the CLI to start", 10, || e.listener.events_of(&t.id).iter().any(|ev| matches!(ev, ThreadEvent::Started { .. })));
    let started = Instant::now();
    e.core.stop(&t.id);
    let t = wait_idle(&e, &t.id);
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(t.status, ThreadStatus::Idle);
    assert!(e.listener.events_of(&t.id).iter().any(|ev| matches!(ev, ThreadEvent::Stopped)));
    assert!(t.messages.iter().any(|m| m.role == MessageRole::Note && m.text == "Stopped."));
}

#[test]
fn an_edit_thread_on_base_is_refused_and_a_missing_cli_says_so() {
    let temp = Temp::new();
    let e = env(Some(fake_claude(&temp.0)), true);
    let t = e.core.create_thread(&e.project, "main", ProviderKind::ClaudeCode, None, PermissionMode::Edit, None).unwrap();
    assert!(matches!(e.core.ask(&t.id, "change it", AskContext::default()), Err(pyro_studio::assistant::AssistantError::BaseIsReadOnly { .. })));
    let c = e.core.create_thread(&e.project, "main", ProviderKind::Codex, None, PermissionMode::ReadOnly, None).unwrap();
    let err = e.core.ask(&c.id, "hi", AskContext::default()).unwrap_err();
    assert!(matches!(&err, pyro_studio::assistant::AssistantError::ProviderUnavailable { message } if message.contains("not installed")), "{err:?}");
    let status = e.core.detect_providers();
    assert_eq!(status.len(), 2);
    assert!(status.iter().any(|s| s.kind == ProviderKind::Codex && !s.installed));
}

#[test]
fn core_actions_go_through_the_bus_and_default_to_the_threads_workspace() {
    let temp = Temp::new();
    let e = env(Some(fake_claude(&temp.0)), true);
    let ws = e.manager.start_work(e.project.clone(), StartWork { title: "Cards".into(), ..Default::default() }).unwrap();
    let t = e.core.create_thread(&e.project, &ws.id, ProviderKind::ClaudeCode, None, PermissionMode::Edit, None).unwrap();
    // The user names the project; an agent's thread supplies it.
    let user: Value = serde_json::from_str(&e.core.perform("list_workspaces", &json!({"project": e.project}).to_string(), Actor::User).unwrap()).unwrap();
    assert_eq!(user.as_array().unwrap().len(), 2);
    let agent: Value = serde_json::from_str(&e.core.perform("get_workspace", "{}", Actor::Agent { thread: t.id.clone() }).unwrap()).unwrap();
    assert_eq!((agent["id"].as_str(), agent["kind"].as_str()), (Some(ws.id.as_str()), Some("Scratch")));
    assert!(matches!(e.core.perform("get_workspace", "{}", Actor::User), Err(ActionError::Invalid { .. })));
    // A user's discard asks nothing but the workspace's own confirmation.
    std::fs::write(PathBuf::from(ws.path.clone().unwrap()).join("x.txt"), "x").unwrap();
    let err = e.core.perform("discard", &json!({"project": e.project, "workspace": ws.id}).to_string(), Actor::User).unwrap_err();
    assert!(matches!(&err, ActionError::Failed { code, .. } if code == "ConfirmationNeeded"), "{err:?}");
    // An agent's discard parks until the person answers, then runs confirmed.
    let core = e.core.clone();
    let tid = t.id.clone();
    let call = std::thread::spawn(move || core.perform("discard", "{}", Actor::Agent { thread: tid }));
    wait_for("the approval", 5, || !e.core.pending_approvals().is_empty());
    let ap = e.core.pending_approvals().remove(0);
    assert_eq!((ap.action.as_str(), ap.thread.as_str(), ap.destructive), ("discard", t.id.as_str(), true));
    assert_eq!(e.listener.approvals.lock().unwrap().len(), 1);
    assert_eq!(e.core.thread(&t.id).unwrap().status, ThreadStatus::WaitingForApproval);
    e.core.approve(&ap.id).unwrap();
    call.join().unwrap().unwrap();
    assert!(e.manager.workspace(e.project.clone(), ws.id.clone()).is_err());
    let log = e.core.action_log(50);
    let discards: Vec<_> = log.iter().filter(|l| l.action == "discard").collect();
    assert_eq!(discards.iter().map(|l| (l.actor.label(), l.status)).collect::<Vec<_>>(), vec![("user".to_string(), ActionStatus::Failed), (format!("agent:{}", t.id), ActionStatus::Done)]);
}

/// Reads one JSON-RPC line from the child's stdout.
fn read_json(out: &mut BufReader<std::process::ChildStdout>) -> Value {
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("not JSON ({e}): {line:?}"))
}

#[test]
fn studio_mcp_serves_the_bus_over_stdio() {
    let temp = Temp::new();
    let e = env(Some(fake_claude(&temp.0)), true);
    let ws = e.manager.start_work(e.project.clone(), StartWork { title: "Cards".into(), ..Default::default() }).unwrap();
    let t = e.core.create_thread(&e.project, &ws.id, ProviderKind::ClaudeCode, None, PermissionMode::Edit, None).unwrap();
    // Opening the socket is the first ask's job; here the test asks the core for it through a
    // read-only ask (which also proves the socket path is the configured one).
    e.core.ask(&t.id, "plain question", AskContext::default()).unwrap();
    wait_idle(&e, &t.id);
    let cfg: Value = serde_json::from_str(&std::fs::read_to_string(e.temp.0.join("data/assistant/mcp").join(format!("{}.json", t.id))).unwrap()).unwrap();
    let entry = &cfg["mcpServers"]["studio"];
    let mut child = Command::new(entry["command"].as_str().unwrap()).args(entry["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap())).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut send = |v: Value| {
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
    };
    send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}}}));
    let init = read_json(&mut stdout);
    assert_eq!((init["id"].clone(), init["result"]["serverInfo"]["name"].clone()), (json!(1), json!("studio")));
    send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    send(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    let list = read_json(&mut stdout);
    let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    for n in ["list_workspaces", "start_work", "keep_variant", "discard", "get_selection", "apply_edit_intents", "undo", "screenshot_frame"] {
        assert!(names.contains(&n), "{n} in {names:?}");
    }
    // A plain call: the thread's project is the default.
    send(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_workspaces","arguments":{}}}));
    let call = read_json(&mut stdout);
    assert_eq!(call["result"]["isError"], false);
    let listed: Value = serde_json::from_str(call["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 2);
    assert!(e.core.action_log(50).iter().any(|l| l.action == "list_workspaces" && l.actor == Actor::Agent { thread: t.id.clone() }));
    // A host action with no host says so, as a tool error.
    send(json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"get_selection","arguments":{}}}));
    let sel = read_json(&mut stdout);
    assert_eq!(sel["result"]["isError"], true);
    assert!(sel["result"]["content"][0]["text"].as_str().unwrap().contains("HostUnavailable"));
    // A destructive call waits for the approval; a ping in between is answered at once.
    send(json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"discard","arguments":{}}}));
    wait_for("the approval", 5, || !e.core.pending_approvals().is_empty());
    send(json!({"jsonrpc":"2.0","id":6,"method":"ping"}));
    assert_eq!(read_json(&mut stdout)["id"], 6);
    let ap = e.core.pending_approvals().remove(0);
    e.core.deny(&ap.id).unwrap();
    let denied = read_json(&mut stdout);
    assert_eq!((denied["id"].clone(), denied["result"]["isError"].clone()), (json!(5), json!(true)));
    assert!(denied["result"]["content"][0]["text"].as_str().unwrap().contains("Denied"));
    assert!(e.manager.workspace(e.project.clone(), ws.id.clone()).is_ok());
    // Approving runs it.
    send(json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"discard","arguments":{}}}));
    wait_for("the second approval", 5, || !e.core.pending_approvals().is_empty());
    e.core.approve(&e.core.pending_approvals()[0].id).unwrap();
    let done = read_json(&mut stdout);
    assert_eq!((done["id"].clone(), done["result"]["isError"].clone()), (json!(7), json!(false)), "{done}");
    assert!(e.manager.workspace(e.project.clone(), ws.id.clone()).is_err());
    drop(send);
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn ask_as_variant_makes_child_workspaces_runs_them_in_parallel_and_keeps_one() {
    let temp = Temp::new();
    let e = env(Some(fake_claude(&temp.0)), true);
    let parent = e.manager.start_work(e.project.clone(), StartWork { title: "Landing".into(), ..Default::default() }).unwrap();
    let runs = e.core.ask_as_variant(&e.project, &parent.id, ProviderKind::ClaudeCode, "EDIT: try a bolder heading", 2, AskContext::default(), PermissionMode::ReadOnly, None).unwrap();
    assert_eq!(runs.len(), 2);
    for r in &runs {
        let t = wait_idle(&e, &r.thread);
        assert_eq!((t.status, t.variant_of.as_deref()), (ThreadStatus::Idle, Some(parent.id.as_str())), "{:?}", t.error);
        // Variants are edits whatever was asked for.
        assert_eq!(t.permission, PermissionMode::Edit);
    }
    let all = e.manager.list_workspaces(e.project.clone()).unwrap();
    let variants: Vec<_> = all.iter().filter(|w| w.parent.as_deref() == Some(parent.id.as_str())).collect();
    assert_eq!(variants.len(), 2);
    assert!(variants.iter().all(|v| v.branch.starts_with("variant/") && v.changed_files.len() == 1));
    // The prompts told each agent which variant it is.
    let calls = std::fs::read_to_string(temp.0.join("calls.log")).unwrap();
    assert!(calls.contains("variant 1 of 2") && calls.contains("variant 2 of 2"));
    // The person is back in the parent, not in the last child.
    assert_eq!(e.manager.project(e.project.clone()).unwrap().current_workspace, parent.id);
    // Keep the first: its work lands in the parent; the second is discarded.
    let (keep, drop_it) = (&runs[0], &runs[1]);
    let result = e.core.keep_variant(&e.project, &keep.workspace).unwrap();
    assert_eq!(result.outcome, UpdateOutcome::Updated);
    assert_eq!(std::fs::read_to_string(PathBuf::from(parent.path.clone().unwrap()).join("index.html")).unwrap(), "<h1>Hello Studio</h1>\n");
    e.core.discard_variant(&e.project, &drop_it.workspace).unwrap();
    let left: Vec<String> = e.manager.list_workspaces(e.project.clone()).unwrap().into_iter().map(|w| w.id).collect();
    assert_eq!(left, vec!["main".to_string(), parent.id.clone()]);
    assert!(git(&e.repo, &["branch", "--list", "variant/*"]).is_empty());
}

/// The user's real Claude Code, on their own account: edits a file and calls a Studio MCP tool.
/// Run with `cargo test -p pyro-studio --test assistant real_claude -- --ignored --nocapture`.
/// Set `STUDIO_RECORD_STREAM=<file>` to keep the raw stream-json it printed.
#[test]
#[ignore = "runs the real claude CLI (a few cents)"]
fn real_claude_end_to_end() {
    let real = pyro_studio::assistant::provider::find_program("claude", None).expect("claude is not installed");
    let temp = Temp::new();
    // `claude` through a recorder when asked to keep the stream.
    let claude = match std::env::var("STUDIO_RECORD_STREAM") {
        Ok(file) => script(&temp.0, "claude-rec", &format!("#!/bin/bash\n\"{}\" \"$@\" | tee -a \"{file}\"\nexit ${{PIPESTATUS[0]}}\n", real.display())),
        Err(_) => real,
    };
    let e = env(Some(claude), true);
    let ws = e.manager.start_work(e.project.clone(), StartWork { title: "Heading".into(), ..Default::default() }).unwrap();
    let t = e.core.create_thread(&e.project, &ws.id, ProviderKind::ClaudeCode, None, PermissionMode::Edit, Some("haiku".into())).unwrap();
    let ask = "Change the heading text in index.html to 'Hello Studio' and call the `studio` MCP tool `list_workspaces`. Then say done.";
    e.core.ask(&t.id, ask, AskContext::default()).unwrap();
    let t = wait_idle(&e, &t.id);
    let events = e.listener.events_of(&t.id);
    eprintln!("status {:?} error {:?} cost {} session {:?}", t.status, t.error, t.cost_usd, t.session_id);
    for ev in &events {
        if !matches!(ev, ThreadEvent::TextDelta { .. }) {
            eprintln!("  {ev:?}");
        }
    }
    assert_eq!(t.status, ThreadStatus::Idle, "{:?}", t.error);
    let html = std::fs::read_to_string(PathBuf::from(ws.path.clone().unwrap()).join("index.html")).unwrap();
    assert!(html.contains("Hello Studio"), "{html}");
    assert!(events.iter().any(|ev| matches!(ev, ThreadEvent::TextDelta { .. })), "no text streamed");
    assert!(events.iter().any(|ev| matches!(ev, ThreadEvent::FileEdit { path, .. } if path == "index.html")));
    assert!(events.iter().any(|ev| matches!(ev, ThreadEvent::ToolCall { name, .. } if name == "mcp__studio__list_workspaces")));
    assert!(events.iter().any(|ev| matches!(ev, ThreadEvent::ToolResult { is_error: false, result, .. } if result.contains("Heading"))));
    let log = e.core.action_log(20);
    assert!(log.iter().any(|l| l.action == "list_workspaces" && l.actor == Actor::Agent { thread: t.id.clone() } && l.status == ActionStatus::Done), "{log:?}");
    assert!(matches!(events.last(), Some(ThreadEvent::Done { is_error: false, .. })));
}

/// The stream recorded from the real run above (an MCP tool call, a Read, an Edit) parses into
/// the events the end-to-end test asserts on.
#[test]
fn the_recorded_mcp_stream_parses_into_tool_calls_and_an_edit() {
    use pyro_studio::assistant::claude_code::ClaudeCode;
    use pyro_studio::assistant::provider::{ParseState, Provider};
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/claude-studio-mcp-stream.jsonl")).unwrap();
    let p = ClaudeCode::new(None);
    let mut st = ParseState { cwd: PathBuf::from("/private/var/folders/nn/qnd33c214r50y2h5h2b3bp700000gn/T/pst-71503-1/data/worktrees/app/heading"), ..Default::default() };
    let events: Vec<ThreadEvent> = text.lines().flat_map(|l| p.parse_line(l, &mut st)).collect();
    assert!(matches!(events.first(), Some(ThreadEvent::Started { model: Some(m), .. }) if m.contains("haiku")));
    assert!(events.iter().any(|e| matches!(e, ThreadEvent::ToolCall { name, .. } if name == "mcp__studio__list_workspaces")));
    assert!(events.iter().any(|e| matches!(e, ThreadEvent::FileEdit { path, tool } if path == "index.html" && tool == "Edit")));
    assert!(events.iter().any(|e| matches!(e, ThreadEvent::TextDelta { .. })));
    assert!(matches!(events.last(), Some(ThreadEvent::Done { is_error: false, cost_usd: Some(_), .. })));
}
