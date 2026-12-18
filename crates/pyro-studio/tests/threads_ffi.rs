//! The Swift-facing `Threads` object against the scripted fake provider, a real git repository
//! as the workspace, and a real tool socket. No real agent, no network, no screen. Every wait has
//! a timeout.
#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pyro_studio::assistant::actions::Actor;
use pyro_studio::assistant::{AssistantCore, AssistantOptions};
use pyro_studio::threads::fake::FakeProvider;
use pyro_studio::threads_ffi::{ThreadListListener, ThreadListener, Threads, ThreadsSubscription};
use pyro_studio::workspace::{Manager, Options};
use serde_json::{json, Value};

static NEXT: AtomicU32 = AtomicU32::new(0);
const T: Duration = Duration::from_secs(10);

struct Temp(PathBuf);

impl Temp {
    fn new() -> Temp {
        let dir = std::env::temp_dir().join(format!("pst-tffi-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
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

struct Env {
    temp: Temp,
    repo: PathBuf,
    manager: Arc<Manager>,
    core: Arc<AssistantCore>,
    project: String,
    fake: FakeProvider,
    threads: Arc<Threads>,
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + T;
    while !done() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn env(scenario: &str) -> Env {
    let temp = Temp::new();
    let repo = temp.0.join("app");
    git(&temp.0, &["init", "-q", "-b", "main", "app"]);
    std::fs::write(repo.join("index.html"), "<h1>Hi</h1>\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "First"]);
    let manager = Arc::new(Manager::new(Options { data_dir: Some(temp.0.join("data")), git: None, gh: Some("gh-is-not-installed-here".into()) }));
    let project = manager.open_project(repo.to_string_lossy().into_owned()).unwrap().id;
    let core = AssistantCore::new(
        manager.clone(),
        None,
        AssistantOptions {
            mcp_binary: Some(PathBuf::from(env!("CARGO_BIN_EXE_studio-mcp"))),
            socket: Some(PathBuf::from(format!("/tmp/pst-tffi-{}-{}.sock", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)))),
            ..Default::default()
        },
    );
    let fake = FakeProvider::from_json(scenario).unwrap();
    let threads = Threads::from_parts(manager.clone(), Some(core.clone()), Some(fake.clone())).unwrap();
    Env { temp, repo, manager, core, project, fake, threads }
}

impl Env {
    fn create(&self, mode: &str) -> String {
        self.threads.create(self.project.clone(), "main".into(), "claude_code".into(), None, None, mode.into(), None).unwrap()
    }

    fn snap(&self, thread: &str) -> Value {
        serde_json::from_str(&self.threads.snapshot(thread.into()).unwrap()).unwrap()
    }

    fn wait_snap(&self, thread: &str, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        let mut last = Value::Null;
        wait_until(what, || {
            last = self.snap(thread);
            f(&last)
        });
        last
    }

    fn idle(&self, thread: &str, runs: usize) -> Value {
        self.wait_snap(thread, "the thread to be idle", |p| p["status"] == "idle" && p["runs"].as_array().unwrap().len() >= runs)
    }

    fn reopen(self) -> Env {
        let Env { temp, repo, manager, core, project, fake, threads } = self;
        drop(threads);
        let threads = Threads::from_parts(manager.clone(), Some(core.clone()), Some(fake.clone())).unwrap();
        Env { temp, repo, manager, core, project, fake, threads }
    }
}

#[derive(Default)]
struct Collect {
    batches: Mutex<Vec<(Instant, Value)>>,
    main_thread: Mutex<Vec<bool>>,
}

impl ThreadListener for Collect {
    fn thread_events(&self, thread: String, batch_json: String) {
        let v: Value = serde_json::from_str(&batch_json).unwrap();
        assert_eq!(v["thread"], thread);
        self.main_thread.lock().unwrap().push(std::thread::current().name() == Some("main"));
        self.batches.lock().unwrap().push((Instant::now(), v));
    }
}

impl Collect {
    fn events(&self) -> Vec<Value> {
        self.batches.lock().unwrap().iter().flat_map(|(_, b)| b["events"].as_array().unwrap().clone()).collect()
    }

    fn count(&self) -> usize {
        self.batches.lock().unwrap().len()
    }

    fn has(&self, kind: &str) -> bool {
        self.events().iter().any(|e| e["event"]["type"] == kind)
    }
}

#[derive(Default)]
struct ListCollect {
    batches: Mutex<Vec<Value>>,
}

impl ThreadListListener for ListCollect {
    fn list_changed(&self, batch_json: String) {
        self.batches.lock().unwrap().push(serde_json::from_str(&batch_json).unwrap());
    }
}

fn items<'a>(p: &'a Value, kind: &str) -> Vec<&'a Value> {
    p["items"].as_array().unwrap().iter().filter(|i| i["body"]["type"] == kind).collect()
}

const HELLO: &str = r#"{"turns":[[{"step":"text","chunks":["Hel","lo ","there"]},{"step":"finish","input_tokens":3,"output_tokens":4,"cost_usd":0.5}]],"repeat_last":true}"#;

#[test]
fn providers_lists_every_agent_with_models_efforts_and_modes() {
    let e = env(HELLO);
    let list: Vec<Value> = serde_json::from_str(&e.threads.providers()).unwrap();
    assert_eq!(list.iter().map(|p| p["id"].as_str().unwrap()).collect::<Vec<_>>(), vec!["claude_code", "codex", "antigravity"]);
    assert_eq!(list[0]["name"], "Claude Code");
    // Under the fake hook everything counts as installed, so a UI test can make threads.
    assert!(list.iter().all(|p| p["installed"] == true));
    assert!(e.threads.using_fake());
    assert_eq!(list[0]["models"][0], json!({"id": null, "name": "Default", "note": "The model Claude Code picks"}));
    assert!(list[0]["modes"].as_array().unwrap().len() == 4 && list[2]["modes"] == json!(["approval_required", "auto"]));
    assert!(list[2]["efforts"].as_array().unwrap().is_empty());
}

#[test]
fn create_send_stream_in_batches_and_coalesce_text() {
    let chunks: Vec<String> = (0..60).map(|i| format!("w{i} ")).collect();
    let scenario = json!({"turns": [[{"step": "text", "chunks": chunks}, {"step": "finish", "input_tokens": 1, "output_tokens": 2}]]}).to_string();
    let e = env(&scenario);
    let id = e.create("auto");
    // The thread is in the workspace's folder, and its tools point at the action bus with it as the actor.
    assert_eq!(e.snap(&id)["cwd"], e.repo.to_string_lossy().as_ref());
    assert_eq!(e.snap(&id)["workspace"], format!("{}/main", e.project));

    let listener = Arc::new(Collect::default());
    let sub = e.threads.subscribe(id.clone(), None, listener.clone()).unwrap();
    wait_until("the first batch", || listener.count() == 1);
    assert!(listener.batches.lock().unwrap()[0].1["snapshot"]["id"] == id.as_str());

    e.threads.send(id.clone(), "write words".into(), false).unwrap();
    e.idle(&id, 1);
    wait_until("the run to be streamed", || listener.has("run_completed"));
    let events = listener.events();
    let deltas: Vec<&Value> = events.iter().filter(|x| x["event"]["type"] == "item_delta").collect();
    let text: String = deltas.iter().map(|d| d["event"]["text"].as_str().unwrap()).collect();
    assert_eq!(text, chunks.concat(), "no text is lost by merging");
    assert!(deltas.len() < 60, "{} delta events: consecutive deltas are merged", deltas.len());
    // Batches are at least a frame apart and every sequence number is seen in order.
    let stamps: Vec<Instant> = listener.batches.lock().unwrap().iter().map(|(t, _)| *t).collect();
    for w in stamps.windows(2) {
        assert!(w[1].duration_since(w[0]) >= Duration::from_millis(12), "batches {:?} apart", w[1].duration_since(w[0]));
    }
    let seqs: Vec<u64> = events.iter().map(|x| x["seq"].as_u64().unwrap()).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(listener.batches.lock().unwrap().last().unwrap().1["last_seq"], *seqs.last().unwrap());
    // Callbacks never run on the main thread.
    assert!(listener.main_thread.lock().unwrap().iter().all(|m| !m));
    let p = e.snap(&id);
    assert_eq!(p["runs"][0]["usage"]["output_tokens"], 2);
    // The agent's tools: a studio server started with this thread as the actor.
    let starts = e.fake.record().starts;
    let studio = starts[0].mcp_servers.iter().find(|s| s.name == "studio").expect("the action bus is handed over");
    assert!(studio.args.windows(2).any(|w| w[0] == "--thread" && w[1] == id));
    sub.cancel();
}

#[test]
fn the_agents_tools_default_to_the_threads_own_workspace() {
    let e = env(HELLO);
    let id = e.create("auto");
    let out = e.core.bus().perform_value("get_workspace", json!({}), Actor::Agent { thread: id.clone() }).expect("project and workspace come from the thread");
    assert_eq!(out["id"], "main");
    assert!(e.core.bus().perform_value("get_workspace", json!({}), Actor::Agent { thread: "nobody".into() }).is_err());
}

#[test]
fn approvals_are_answered_with_respond_and_waiting_lists_them() {
    let e = env(r#"{"turns":[[{"step":"request","request":{"type":"command_approval","command":"ls -la"}},{"step":"text","chunks":["listed"]}]]}"#);
    let id = e.create("approval_required");
    assert_eq!(e.threads.waiting(), "[]");
    e.threads.send(id.clone(), "list files".into(), false).unwrap();
    let p = e.wait_snap(&id, "a request", |p| p["status"] == "waiting_for_user");
    let request_id = p["pending"][0]["request_id"].as_str().unwrap().to_string();
    let waiting: Vec<Value> = serde_json::from_str(&e.threads.waiting()).unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!((waiting[0]["thread"].as_str(), waiting[0]["request_id"].as_str(), waiting[0]["summary"].as_str()), (Some(id.as_str()), Some(request_id.as_str()), Some("Run: ls -la")));
    assert_eq!(waiting[0]["project"], e.project.as_str());
    assert_eq!(waiting[0]["request"]["type"], "command_approval");
    // The list row counts it.
    let rows: Vec<Value> = serde_json::from_str(&e.threads.list(None)).unwrap();
    assert_eq!((rows[0]["status"].as_str(), rows[0]["pending_requests"].as_u64()), (Some("waiting_for_user"), Some(1)));
    // Plain-words errors.
    assert!(e.threads.respond(id.clone(), request_id.clone(), "maybe".into(), None).unwrap_err().to_string().contains("not a decision"));
    assert!(e.threads.respond(id.clone(), request_id.clone(), "accept".into(), Some("[1".into())).unwrap_err().to_string().contains("valid JSON"));
    e.threads.respond(id.clone(), request_id, "accept".into(), None).unwrap();
    let p = e.idle(&id, 1);
    assert_eq!(items(&p, "assistant_text")[0]["body"]["text"], "listed");
    assert_eq!(items(&p, "request")[0]["body"]["response"], json!({"type": "decision", "decision": "accept"}));
    assert_eq!(e.threads.waiting(), "[]");
}

#[test]
fn several_questions_are_answered_in_one_call() {
    let e = env(
        r#"{"turns":[[{"step":"request","request":{"type":"user_question","questions":[
            {"id":"q1","header":"Colour","question":"Which colour?","options":[{"label":"Red","description":"warm"},{"label":"Blue"}]},
            {"id":"q2","question":"Sizes?","multi_select":true,"options":[{"label":"S"},{"label":"M"}]}]}},{"step":"text","chunks":["thanks"]}]]}"#,
    );
    let id = e.create("full_access");
    e.threads.send(id.clone(), "ask me".into(), false).unwrap();
    let p = e.wait_snap(&id, "the questions", |p| p["status"] == "waiting_for_user");
    assert_eq!(p["pending"][0]["request"]["questions"].as_array().unwrap().len(), 2);
    let rid = p["pending"][0]["request_id"].as_str().unwrap().to_string();
    // A decision is not an answer; a partial answer is refused.
    assert!(e.threads.respond(id.clone(), rid.clone(), "accept".into(), None).unwrap_err().to_string().contains("question"));
    assert!(e.threads.respond(id.clone(), rid.clone(), "accept".into(), Some(r#"{"q1":["Blue"]}"#.into())).unwrap_err().to_string().contains("every question"));
    e.threads.respond(id.clone(), rid, "accept".into(), Some(r#"{"q1":["Blue"],"q2":["S","M"]}"#.into())).unwrap();
    let p = e.idle(&id, 1);
    assert_eq!(items(&p, "request")[0]["body"]["response"]["answers"], json!({"q1": ["Blue"], "q2": ["S", "M"]}));
}

#[test]
fn the_queue_can_be_edited_and_a_run_interrupted() {
    let e = env(r#"{"turns":[[{"step":"hold"},{"step":"text","chunks":["first"]}],[{"step":"text","chunks":["third"]}],[{"step":"text","chunks":["fourth"]}]]}"#);
    let id = e.create("auto");
    e.threads.send(id.clone(), "one".into(), false).unwrap();
    // The turn reaches the agent once the run's checkpoint is taken; wait for that, then it is held.
    wait_until("the agent to hold the first turn", || !e.fake.record().turns.is_empty());
    let two = e.threads.send(id.clone(), "two".into(), false).unwrap();
    let three = e.threads.send(id.clone(), "three".into(), false).unwrap();
    let four = e.threads.send(id.clone(), "four".into(), false).unwrap();
    let queue = |p: &Value| p["queue"].as_array().unwrap().iter().map(|q| q["text"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(queue(&e.snap(&id)), vec!["two", "three", "four"]);
    e.threads.queue_remove(id.clone(), two).unwrap();
    e.threads.queue_reorder(id.clone(), vec![four, three]).unwrap();
    assert_eq!(queue(&e.snap(&id)), vec!["four", "three"]);
    assert!(e.threads.queue_reorder(id.clone(), vec!["nope".into()]).unwrap_err().to_string().contains("exactly the queued"));
    // Interrupting ends the run and keeps the queue; the next send starts the head of the queue.
    e.threads.interrupt(id.clone()).unwrap();
    let p = e.snap(&id);
    assert_eq!((p["runs"][0]["status"].as_str(), p["status"].as_str()), (Some("interrupted"), Some("idle")));
    assert_eq!(queue(&p), vec!["four", "three"]);
    assert!(e.threads.interrupt(id.clone()).unwrap_err().to_string().contains("Nothing is running"));
    e.threads.send(id.clone(), "five".into(), false).unwrap();
    let p = e.wait_snap(&id, "the queue to drain", |p| p["runs"].as_array().unwrap().len() == 4 && p["status"] == "idle");
    let order: Vec<&str> = items(&p, "user_message").iter().map(|i| i["body"]["text"].as_str().unwrap()).collect();
    assert_eq!(order, vec!["one", "four", "three", "five"]);
}

#[test]
fn a_session_that_fails_is_recorded_and_the_next_send_starts_again() {
    let e = env(r#"{"turns":[[{"step":"text","chunks":["fine"]}]],"start_failures":[{"message":"claude is not signed in"}]}"#);
    let id = e.create("auto");
    e.threads.send(id.clone(), "hello".into(), false).unwrap();
    let p = e.wait_snap(&id, "the failure", |p| p["status"] == "failed");
    let message = p["runs"][0]["error"].as_str().unwrap();
    assert_eq!(message, "Claude Code could not start: claude is not signed in");
    assert_eq!(items(&p, "error").len(), 1, "one error item, not two");
    e.threads.send(id.clone(), "again".into(), false).unwrap();
    let p = e.idle(&id, 2);
    assert_eq!(p["runs"][1]["status"], "completed");
    assert_eq!(p["session_failed"], false);
}

#[test]
fn notices_plans_and_agent_cancels_show_up_as_their_own_items() {
    let e = env(r#"{"turns":[[{"step":"plan","chunks":["1. a\n","2. b"]},{"step":"notice","text":"Careful"},{"step":"interrupted"}]]}"#);
    let id = e.create("auto");
    e.threads.send(id.clone(), "go".into(), false).unwrap();
    let p = e.wait_snap(&id, "the end", |p| p["runs"][0]["status"] == "interrupted");
    assert_eq!(items(&p, "plan")[0]["body"], json!({"type": "plan", "text": "1. a\n2. b", "done": true}));
    assert_eq!(items(&p, "notice")[0]["body"]["text"], "Careful");
    assert!(items(&p, "error").is_empty());
}

#[test]
fn list_follows_threads_and_subscribe_list_streams_changes() {
    let e = env(HELLO);
    let listener = Arc::new(ListCollect::default());
    let sub = e.threads.subscribe_list(listener.clone()).unwrap();
    wait_until("the first batch", || listener.batches.lock().unwrap().len() == 1);
    assert_eq!(listener.batches.lock().unwrap()[0]["snapshot"], json!([]));
    let id = e.create("auto");
    e.threads.rename(id.clone(), "My thread".into()).unwrap();
    e.threads.send(id.clone(), "hello there".into(), false).unwrap();
    e.idle(&id, 1);
    wait_until("the list to show the reply", || {
        listener.batches.lock().unwrap().iter().flat_map(|b| b["changes"].as_array().unwrap().clone()).any(|c| c["type"] == "upsert" && c["thread"]["preview"] == "Hello there")
    });
    let rows: Vec<Value> = serde_json::from_str(&e.threads.list(None)).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0]["title"].as_str(), rows[0]["provider"].as_str(), rows[0]["status"].as_str(), rows[0]["preview"].as_str()), (Some("My thread"), Some("claude_code"), Some("idle"), Some("Hello there")));
    assert_eq!(rows[0]["project"], e.project.as_str());
    assert_eq!(rows[0]["workspace_name"], "main");
    // Filtering by workspace.
    let key = format!("{}/main", e.project);
    assert_eq!(serde_json::from_str::<Vec<Value>>(&e.threads.list(Some(key))).unwrap().len(), 1);
    assert_eq!(e.threads.list(Some("other/ws".into())), "[]");
    // Settings and archive.
    e.threads.set_model(id.clone(), Some("opus".into())).unwrap();
    e.threads.set_effort(id.clone(), Some("high".into())).unwrap();
    e.threads.set_mode(id.clone(), "full_access".into()).unwrap();
    assert!(e.threads.set_mode(id.clone(), "wild".into()).unwrap_err().to_string().contains("not a mode"));
    let p = e.snap(&id);
    assert_eq!((p["model"].as_str(), p["effort"].as_str(), p["mode"].as_str()), (Some("opus"), Some("high"), Some("full_access")));
    e.threads.archive(id.clone(), true).unwrap();
    assert_eq!(serde_json::from_str::<Vec<Value>>(&e.threads.list(None)).unwrap()[0]["archived"], true);
    // Delete removes the row and tells the list.
    e.threads.archive(id.clone(), false).unwrap();
    e.threads.delete(id.clone()).unwrap();
    assert_eq!(e.threads.list(None), "[]");
    wait_until("the removal", || listener.batches.lock().unwrap().iter().flat_map(|b| b["changes"].as_array().unwrap().clone()).any(|c| c["type"] == "removed" && c["id"] == id.as_str()));
    assert!(e.threads.snapshot(id).unwrap_err().to_string().contains("does not exist"));
    sub.cancel();
}

#[test]
fn turn_diff_shows_what_a_run_changed_and_rollback_undoes_it() {
    let e = env(r#"{"turns":[[{"step":"write_file","path":"a.txt","content":"alpha\n"},{"step":"finish"}],[{"step":"write_file","path":"b.txt","content":"beta\n"},{"step":"finish"}]]}"#);
    let id = e.create("auto");
    e.threads.send(id.clone(), "one".into(), false).unwrap();
    e.idle(&id, 1);
    e.threads.send(id.clone(), "two".into(), false).unwrap();
    let p = e.idle(&id, 2);
    assert!(e.repo.join("a.txt").exists() && e.repo.join("b.txt").exists());
    assert_eq!(p["checkpoints"].as_array().unwrap().len(), 2);
    // Run 1: from its checkpoint to the next one. Run 2 (the last): to the files as they are now.
    let one = e.threads.turn_diff(id.clone(), "run-1".into()).unwrap();
    assert!(one.contains("+++ b/a.txt") && one.contains("+alpha") && !one.contains("b.txt"), "{one}");
    let two = e.threads.turn_diff(id.clone(), "run-2".into()).unwrap();
    assert!(two.contains("+++ b/b.txt") && two.contains("+beta") && !two.contains("a.txt"), "{two}");
    assert!(e.threads.turn_diff(id.clone(), "run-9".into()).unwrap_err().to_string().contains("no such run"));
    // Rolling back run 2 removes its file and its items; a run without a saved point is refused.
    e.threads.rollback(id.clone(), "run-2".into()).unwrap();
    assert!(e.repo.join("a.txt").exists() && !e.repo.join("b.txt").exists());
    assert_eq!(e.snap(&id)["runs"].as_array().unwrap().len(), 1);
    assert!(e.threads.rollback(id.clone(), "run-2".into()).unwrap_err().to_string().contains("no saved point"));
    // The user's branch and index were never touched.
    assert_eq!(git(&e.repo, &["rev-parse", "--abbrev-ref", "HEAD"]), "main");
}

#[test]
fn threads_survive_a_restart_and_sequences_continue() {
    let e = env(HELLO);
    let id = e.create("auto");
    e.threads.send(id.clone(), "remember me".into(), false).unwrap();
    let before = e.idle(&id, 1);
    let e = e.reopen();
    let after = e.snap(&id);
    assert_eq!(after["items"], before["items"]);
    assert_eq!(after["last_seq"], before["last_seq"]);
    assert_eq!(after["provider_session_id"], before["provider_session_id"]);
    e.threads.send(id.clone(), "and again".into(), false).unwrap();
    let p = e.idle(&id, 2);
    assert!(p["last_seq"].as_u64() > before["last_seq"].as_u64());
    // The new session resumed the stored conversation.
    let starts = e.fake.record().starts;
    assert_eq!(starts.last().unwrap().resume_session_id.as_deref(), before["provider_session_id"].as_str());
}

#[test]
fn resubscribing_after_a_sequence_gets_only_what_was_missed_and_cancel_stops_callbacks() {
    let e = env(HELLO);
    let id = e.create("auto");
    e.threads.send(id.clone(), "first".into(), false).unwrap();
    let p = e.idle(&id, 1);
    let seen = p["last_seq"].as_u64().unwrap();
    e.threads.send(id.clone(), "second".into(), false).unwrap();
    e.idle(&id, 2);
    let listener = Arc::new(Collect::default());
    let sub: Arc<ThreadsSubscription> = e.threads.subscribe(id.clone(), Some(seen), listener.clone()).unwrap();
    wait_until("the catch-up batch", || listener.count() == 1);
    {
        let batches = listener.batches.lock().unwrap();
        assert!(batches[0].1["snapshot"].is_null());
        let events = batches[0].1["events"].as_array().unwrap();
        assert_eq!(events[0]["seq"].as_u64().unwrap(), seen + 1);
        assert!(events.iter().any(|x| x["event"]["type"] == "user_message" && x["event"]["text"] == "second"));
    }
    // A subscriber that is up to date hears nothing until something happens.
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(listener.count(), 1);
    e.threads.send(id.clone(), "third".into(), false).unwrap();
    wait_until("live events", || listener.has("run_completed") && listener.events().iter().filter(|x| x["event"]["type"] == "run_completed").count() == 2);
    e.idle(&id, 3);
    sub.cancel();
    let heard = listener.count();
    e.threads.send(id.clone(), "fourth".into(), false).unwrap();
    e.idle(&id, 4);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(listener.count(), heard, "nothing after cancel");
    // Dropping the handle stops delivery too.
    let again = Arc::new(Collect::default());
    drop(e.threads.subscribe(id.clone(), None, again.clone()).unwrap());
    std::thread::sleep(Duration::from_millis(150));
    let n = again.count();
    e.threads.send(id.clone(), "fifth".into(), false).unwrap();
    e.idle(&id, 5);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(again.count(), n);
    // A stream of a thread that is deleted ends with the deletion.
    let last = Arc::new(Collect::default());
    let _keep = e.threads.subscribe(id.clone(), None, last.clone()).unwrap();
    wait_until("the snapshot", || last.count() == 1);
    e.threads.delete(id.clone()).unwrap();
    wait_until("the deletion", || last.has("thread_deleted"));
}

#[test]
fn the_fake_hook_reads_a_scenario_file_and_fails_in_words() {
    let t = Temp::new();
    let path = t.0.join("scenario.json");
    std::fs::write(&path, HELLO).unwrap();
    std::env::set_var("PYRO_STUDIO_FAKE_THREADS", &path);
    let ok = pyro_studio::threads_ffi::fake_from_env();
    std::env::set_var("PYRO_STUDIO_FAKE_THREADS", t.0.join("missing.json"));
    let missing = pyro_studio::threads_ffi::fake_from_env();
    std::fs::write(&path, "{").unwrap();
    std::env::set_var("PYRO_STUDIO_FAKE_THREADS", &path);
    let broken = pyro_studio::threads_ffi::fake_from_env();
    std::env::remove_var("PYRO_STUDIO_FAKE_THREADS");
    let none = pyro_studio::threads_ffi::fake_from_env();
    assert!(ok.unwrap().is_some());
    assert!(missing.err().unwrap().to_string().contains("Could not read the fake scenario"));
    assert!(broken.err().unwrap().to_string().contains("scenario is not valid"));
    assert!(none.unwrap().is_none());
}

#[test]
fn without_the_hook_the_real_agents_are_registered_and_only_looked_for() {
    // No fake: a thread can be created, and a send fails in words when the program is missing
    // (the PATH of this test has no `claude` of a thread test's making, so point HOME elsewhere is not needed:
    // the send is never made here, only the list of agents is read).
    let temp = Temp::new();
    let manager = Arc::new(Manager::new(Options { data_dir: Some(temp.0.join("data")), git: None, gh: None }));
    let threads = Threads::from_parts(manager, None, None).unwrap();
    assert!(!threads.using_fake());
    let list: Vec<Value> = serde_json::from_str(&threads.providers()).unwrap();
    assert_eq!(list.len(), 3);
    assert!(list.iter().all(|p| p["installed"].is_boolean() && p["path"].is_null() == (p["installed"] == false)));
}

const AGY_INFO: &str = r#"{"turns":[[{"step":"session_info","models":[{"id":"gemini-x","name":"Gemini X"},{"id":"gemini-y","name":"Gemini Y"}],"current_model":"gemini-y"},{"step":"session_info","title":"Tidy the header"},{"step":"text","chunks":["done"]},{"step":"finish"}]],"repeat_last":true}"#;

#[test]
fn a_provider_model_list_replaces_the_fixed_one_tells_the_list_and_survives_a_restart() {
    let e = env(AGY_INFO);
    let models = |e: &Env, id: &str| -> Vec<Value> { serde_json::from_str::<Vec<Value>>(&e.threads.providers()).unwrap().into_iter().find(|p| p["id"] == id).unwrap()["models"].as_array().unwrap().clone() };
    assert_eq!(models(&e, "antigravity").len(), 1, "before any session the list is the fixed one");
    let listener = Arc::new(ListCollect::default());
    let sub = e.threads.subscribe_list(listener.clone()).unwrap();
    wait_until("the first list batch", || !listener.batches.lock().unwrap().is_empty());
    let id = e.threads.create(e.project.clone(), "main".into(), "antigravity".into(), None, None, "auto".into(), None).unwrap();
    e.threads.send(id.clone(), "tidy".into(), false).unwrap();
    e.idle(&id, 1);
    let list = models(&e, "antigravity");
    assert_eq!(list.iter().map(|m| m["id"].clone()).collect::<Vec<_>>(), vec![json!(null), json!("gemini-x"), json!("gemini-y")]);
    assert_eq!((list[2]["name"].as_str(), list[2]["note"].as_str()), (Some("Gemini Y"), Some("In use")));
    assert_eq!(models(&e, "claude_code").len(), 4, "another agent keeps its own list");
    wait_until("the list stream to say the providers changed", || listener.batches.lock().unwrap().iter().flat_map(|b| b["changes"].as_array().unwrap().clone()).any(|c| c["type"] == "providers_changed"));
    assert_eq!(e.snap(&id)["title"], "Tidy the header", "the agent's title replaces the one made from the first message");
    sub.cancel();
    // A restart keeps the list (the cache file), before any session exists.
    let e = e.reopen();
    assert_eq!(models(&e, "antigravity").len(), 3);
}

#[test]
fn a_person_s_title_is_never_replaced_by_the_agent() {
    let e = env(AGY_INFO);
    let named = e.threads.create(e.project.clone(), "main".into(), "antigravity".into(), None, None, "auto".into(), Some("Mine".into())).unwrap();
    e.threads.send(named.clone(), "go".into(), false).unwrap();
    e.idle(&named, 1);
    let renamed = e.threads.create(e.project.clone(), "main".into(), "antigravity".into(), None, None, "auto".into(), None).unwrap();
    e.threads.rename(renamed.clone(), "Renamed first".into()).unwrap();
    e.threads.send(renamed.clone(), "go".into(), false).unwrap();
    e.idle(&renamed, 1);
    assert_eq!(e.snap(&named)["title"], "Mine");
    assert_eq!(e.snap(&renamed)["title"], "Renamed first");
}

#[test]
fn slow_text_can_be_stopped_mid_stream_and_a_rollback_is_refused_while_it_runs() {
    let chunks: Vec<String> = (0..40).map(|i| format!("w{i} ")).collect();
    let e = env(&json!({"turns": [[{"step": "write_file", "path": "a.txt", "content": "x\n"}, {"step": "text", "chunks": chunks, "delay_ms": 40}, {"step": "finish"}]]}).to_string());
    let id = e.create("auto");
    e.threads.send(id.clone(), "slow".into(), false).unwrap();
    let p = e.wait_snap(&id, "some of the text", |p| items(p, "assistant_text").first().is_some_and(|i| !i["body"]["text"].as_str().unwrap().is_empty()));
    assert_eq!(p["status"], "running");
    let part = items(&p, "assistant_text")[0]["body"]["text"].as_str().unwrap().len();
    assert!(part < chunks.concat().len(), "the text is part-way");
    wait_until("the run's saved point", || e.snap(&id)["runs"][0]["checkpoint"].is_number());
    let refused = e.threads.rollback(id.clone(), "run-1".into()).unwrap_err().to_string();
    assert!(refused.contains("Stop the run"), "a rollback while the run goes on is refused: {refused}");
    let t0 = Instant::now();
    e.threads.interrupt(id.clone()).unwrap();
    let p = e.idle(&id, 1);
    assert!(t0.elapsed() < Duration::from_secs(2), "Stop ends the pause between chunks at once");
    assert_eq!(p["runs"][0]["status"], "interrupted");
    assert!(items(&p, "assistant_text")[0]["body"]["text"].as_str().unwrap().len() < chunks.concat().len());
}
