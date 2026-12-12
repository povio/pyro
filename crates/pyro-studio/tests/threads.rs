//! Threads against the scripted fake provider, real files in temp folders, and real git for
//! checkpoints. No real agent, no network, no screen. Every wait has a timeout.
#![cfg(unix)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command as Proc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pyro_studio::threads::fake::FakeProvider;
use pyro_studio::threads::project::replay;
use pyro_studio::threads::store::Store;
use pyro_studio::threads::*;

static NEXT: AtomicU32 = AtomicU32::new(0);
const T: Duration = Duration::from_secs(8);

struct Temp(PathBuf);

impl Temp {
    fn new() -> Temp {
        let dir = std::env::temp_dir().join(format!("pst-threads-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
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

fn open_with(dir: &Path, fake: &FakeProvider, tweak: impl FnOnce(&mut Options)) -> Orchestrator {
    let mut opts = Options::new(dir.join("data"));
    // Most tests run in a folder that is no repository: checkpoints are for the git tests.
    opts.checkpoints = false;
    tweak(&mut opts);
    Orchestrator::open(opts, vec![("fake".to_string(), Arc::new(fake.clone()) as Factory)]).unwrap()
}

fn open(dir: &Path, fake: &FakeProvider) -> Orchestrator {
    open_with(dir, fake, |_| {})
}

fn scenario(json: &str) -> FakeProvider {
    FakeProvider::from_json(json).unwrap()
}

fn create(o: &Orchestrator, thread: &str, cwd: &Path, mode: RuntimeMode) {
    o.dispatch(Envelope::new(
        format!("create-{thread}"),
        thread,
        Command::CreateThread { workspace: "ws-1".into(), cwd: cwd.to_string_lossy().into_owned(), provider: "fake".into(), title: None, model: Some("m1".into()), effort: None, mode },
    ))
    .unwrap();
}

fn send(o: &Orchestrator, thread: &str, id: &str) -> Result<Sequence, Refusal> {
    o.dispatch(Envelope::new(format!("cmd-{id}"), thread, Command::SendMessage { message_id: id.into(), text: format!("text of {id}") }))
}

fn cmd(o: &Orchestrator, thread: &str, id: &str, c: Command) -> Result<Sequence, Refusal> {
    o.dispatch(Envelope::new(id, thread, c))
}

fn wait(o: &Orchestrator, thread: &str, what: &str, f: impl Fn(&ThreadProjection) -> bool) -> ThreadProjection {
    o.wait_for(thread, T, f).unwrap_or_else(|| panic!("timed out waiting for {what}: {:?}", o.projection(thread).map(|p| (p.status, p.runs, p.pending, p.queue))))
}

fn idle(o: &Orchestrator, thread: &str) -> ThreadProjection {
    wait(o, thread, "idle", |p| p.status == ThreadStatus::Idle && p.active_run().is_none() && !p.runs.is_empty())
}

fn texts(p: &ThreadProjection) -> Vec<String> {
    p.items.iter().filter_map(|i| if let ItemBody::AssistantText { text, .. } = &i.body { Some(text.clone()) } else { None }).collect()
}

fn pending_id(p: &ThreadProjection) -> RequestId {
    p.pending[0].request_id.clone()
}

fn accept() -> RequestResponse {
    RequestResponse::Decision { decision: Decision::Accept }
}

const HELLO: &str = r#"{"turns":[[{"step":"text","chunks":["Hel","lo ","there"]},{"step":"finish","input_tokens":3,"output_tokens":4}]],"repeat_last":true}"#;
const HOLD_THEN_TEXT: &str = r#"{"turns":[[{"step":"hold"},{"step":"text","chunks":["done"]}]],"repeat_last":false}"#;

#[test]
fn create_send_stream_complete() {
    let t = Temp::new();
    let fake = scenario(HELLO);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::ApprovalRequired);
    assert_eq!(o.projection("t1").unwrap().status, ThreadStatus::Idle);
    send(&o, "t1", "m1").unwrap();
    let p = idle(&o, "t1");
    assert_eq!(texts(&p), vec!["Hello there"]);
    assert_eq!(p.items[0].body, ItemBody::UserMessage { text: "text of m1".into(), steer: false });
    assert_eq!(p.runs[0].status, RunStatus::Completed);
    assert_eq!(p.runs[0].usage, Some(Usage::tokens(3, 4)));
    assert_eq!(p.title, "text of m1");
    assert!(p.provider_session_id.as_deref().is_some_and(|s| s.starts_with("fake-session-")));
    let r = fake.record();
    assert_eq!(r.turns, vec![("run-1".to_string(), "text of m1".to_string())]);
    assert_eq!(r.starts[0].model.as_deref(), Some("m1"));
    assert_eq!(r.starts[0].resume_session_id, None);
}

#[test]
fn the_same_command_id_is_one_command() {
    let t = Temp::new();
    let fake = scenario(HELLO);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::Auto);
    let first = send(&o, "t1", "m1").unwrap();
    idle(&o, "t1");
    let count = o.events_after("t1", 0).len();
    // Same command id: same answer, nothing stored, no second turn.
    assert_eq!(send(&o, "t1", "m1").unwrap(), first);
    assert_eq!(o.events_after("t1", 0).len(), count);
    assert_eq!(fake.record().turns.len(), 1);
    // Creating the thread twice with its command id is also the same command.
    let again = o.dispatch(Envelope::new("create-t1", "t1", Command::CreateThread { workspace: "ws-1".into(), cwd: "/x".into(), provider: "fake".into(), title: None, model: None, effort: None, mode: RuntimeMode::Auto }));
    assert_eq!(again.unwrap(), 1);
    // A different command id with the same message id is refused in words.
    let err = o.dispatch(Envelope::new("other", "t1", Command::SendMessage { message_id: "m1".into(), text: "x".into() })).unwrap_err();
    assert!(err.message.contains("already"), "{err}");
    // Ids survive a restart.
    drop(o);
    let o = open(&t.0, &fake);
    assert_eq!(send(&o, "t1", "m1").unwrap(), first);
    assert_eq!(fake.record().turns.len(), 1);
}

#[test]
fn queue_while_running_then_drain_in_order() {
    let t = Temp::new();
    let fake = scenario(r#"{"turns":[[{"step":"hold"},{"step":"text","chunks":["one"]}],[{"step":"text","chunks":["two"]}],[{"step":"text","chunks":["three"]}]]}"#);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::Auto);
    send(&o, "t1", "m1").unwrap();
    send(&o, "t1", "m2").unwrap();
    send(&o, "t1", "m3").unwrap();
    let p = wait(&o, "t1", "two queued", |p| p.queue.len() == 2);
    assert_eq!(p.status, ThreadStatus::Running);
    assert_eq!(fake.record().turns.len(), 1, "queued messages wait");
    fake.release();
    let p = wait(&o, "t1", "all three runs done", |p| p.runs.len() == 3 && p.status == ThreadStatus::Idle);
    assert!(p.queue.is_empty());
    assert_eq!(texts(&p), vec!["one", "two", "three"]);
    let order: Vec<String> = fake.record().turns.into_iter().map(|(_, text)| text).collect();
    assert_eq!(order, vec!["text of m1", "text of m2", "text of m3"]);
    assert!(p.runs.iter().all(|r| r.status == RunStatus::Completed));
}

#[test]
fn queue_can_be_edited_and_reordered() {
    let t = Temp::new();
    let fake = scenario(HOLD_THEN_TEXT);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::Auto);
    send(&o, "t1", "m1").unwrap();
    for id in ["a", "b", "c"] {
        send(&o, "t1", id).unwrap();
    }
    cmd(&o, "t1", "u1", Command::UnqueueMessage { message_id: "b".into() }).unwrap();
    assert!(cmd(&o, "t1", "u2", Command::UnqueueMessage { message_id: "b".into() }).is_err());
    cmd(&o, "t1", "r1", Command::ReorderQueue { order: vec!["c".into(), "a".into()] }).unwrap();
    assert!(cmd(&o, "t1", "r2", Command::ReorderQueue { order: vec!["c".into()] }).is_err());
    let p = o.projection("t1").unwrap();
    assert_eq!(p.queue.iter().map(|q| q.message_id.as_str()).collect::<Vec<_>>(), vec!["c", "a"]);
    // Interrupt, then drain by hand: the first queued message goes first.
    cmd(&o, "t1", "i", Command::InterruptRun).unwrap();
    cmd(&o, "t1", "n", Command::RunNext).unwrap();
    assert_eq!(fake.record().turns.last().unwrap().1, "text of c");
}

#[test]
fn steer_goes_into_the_run_in_progress() {
    let t = Temp::new();
    let fake = scenario(HOLD_THEN_TEXT);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::Auto);
    send(&o, "t1", "m1").unwrap();
    cmd(&o, "t1", "s1", Command::Steer { message_id: "s1".into(), text: "use the blue one".into() }).unwrap();
    let p = idle(&o, "t1");
    assert_eq!(fake.record().steers, vec!["use the blue one"]);
    assert_eq!(p.runs.len(), 1, "a steer is not a new run");
    assert!(p.items.iter().any(|i| i.body == ItemBody::UserMessage { text: "use the blue one".into(), steer: true } && i.run == "run-1"));
    assert_eq!(texts(&p), vec!["done"]);
    // Steering an idle thread is a plain send.
    cmd(&o, "t1", "s2", Command::Steer { message_id: "s2".into(), text: "again".into() }).unwrap();
    wait(&o, "t1", "second run", |p| p.runs.len() == 2);
}

#[test]
fn interrupt_ends_the_run_and_keeps_the_queue() {
    let t = Temp::new();
    let fake = scenario(r#"{"turns":[[{"step":"text","chunks":["so far"]},{"step":"hold"},{"step":"text","chunks":["never"]}],[{"step":"text","chunks":["second"]}]]}"#);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::Auto);
    send(&o, "t1", "m1").unwrap();
    send(&o, "t1", "m2").unwrap();
    wait(&o, "t1", "text so far", |p| texts(p) == vec!["so far"]);
    cmd(&o, "t1", "int", Command::InterruptRun).unwrap();
    let p = o.projection("t1").unwrap();
    assert_eq!(p.status, ThreadStatus::Idle);
    assert_eq!(p.runs[0].status, RunStatus::Interrupted);
    assert_eq!(p.queue.len(), 1, "the queue is kept");
    assert_eq!(fake.record().interrupts, 1);
    assert!(cmd(&o, "t1", "int2", Command::InterruptRun).is_err(), "nothing to interrupt now");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(fake.record().turns.len(), 1, "the queue does not start by itself after an interrupt");
    cmd(&o, "t1", "next", Command::RunNext).unwrap();
    let p = wait(&o, "t1", "second run done", |p| p.runs.len() == 2 && p.status == ThreadStatus::Idle);
    assert_eq!(texts(&p), vec!["so far", "second"]);
}

#[test]
fn approval_is_asked_in_approval_required_and_answered() {
    let t = Temp::new();
    let fake = scenario(r#"{"turns":[[{"step":"request","request":{"type":"command_approval","command":"rm -rf build"}},{"step":"text","chunks":["ran"]}],[{"step":"request","request":{"type":"command_approval","command":"rm -rf dist"},"stop_on_decline":true},{"step":"text","chunks":["unreachable"]}]]}"#);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::ApprovalRequired);
    send(&o, "t1", "m1").unwrap();
    let p = wait(&o, "t1", "waiting", |p| p.status == ThreadStatus::WaitingForUser);
    assert_eq!(p.pending[0].request, RuntimeRequestKind::CommandApproval { command: "rm -rf build".into() });
    cmd(&o, "t1", "ok", Command::RespondToRequest { request_id: pending_id(&p), response: accept() }).unwrap();
    let p = idle(&o, "t1");
    assert_eq!(texts(&p), vec!["ran"]);
    assert_eq!(fake.record().responses, vec![("run-1-r1".to_string(), accept())]);

    send(&o, "t1", "m2").unwrap();
    let p = wait(&o, "t1", "waiting again", |p| p.status == ThreadStatus::WaitingForUser);
    let no = RequestResponse::Decision { decision: Decision::Decline };
    cmd(&o, "t1", "no", Command::RespondToRequest { request_id: pending_id(&p), response: no.clone() }).unwrap();
    let p = wait(&o, "t1", "second run done", |p| p.runs.len() == 2 && p.status == ThreadStatus::Idle);
    assert_eq!(texts(&p), vec!["ran"], "the declined step did not go on");
    let answered: Vec<_> = p.items.iter().filter_map(|i| if let ItemBody::Request { response, auto, .. } = &i.body { Some((response.clone(), *auto)) } else { None }).collect();
    assert_eq!(answered, vec![(Some(accept()), false), (Some(no), false)]);
    // Answering a request nobody asked is refused in words.
    assert!(cmd(&o, "t1", "late", Command::RespondToRequest { request_id: "run-1-r1".into(), response: accept() }).unwrap_err().message.contains("not waiting"));
}

#[test]
fn accept_for_session_stops_asking_for_that_kind() {
    let t = Temp::new();
    let fake = scenario(r#"{"turns":[[{"step":"request","request":{"type":"command_approval","command":"a"}},{"step":"request","request":{"type":"command_approval","command":"b"}},{"step":"request","request":{"type":"permission","what":"net"}}]]}"#);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::ApprovalRequired);
    send(&o, "t1", "m1").unwrap();
    let p = wait(&o, "t1", "first ask", |p| p.status == ThreadStatus::WaitingForUser);
    cmd(&o, "t1", "g", Command::RespondToRequest { request_id: pending_id(&p), response: RequestResponse::Decision { decision: Decision::AcceptForSession } }).unwrap();
    // The second command is accepted by itself; the permission still asks.
    let p = wait(&o, "t1", "permission ask", |p| p.pending.iter().any(|r| matches!(r.request, RuntimeRequestKind::Permission { .. })));
    cmd(&o, "t1", "p", Command::RespondToRequest { request_id: pending_id(&p), response: accept() }).unwrap();
    let p = idle(&o, "t1");
    assert_eq!(p.grants, vec!["command"]);
    let resolved: Vec<bool> = o.events_after("t1", 0).iter().filter_map(|s| if let Event::RuntimeRequestResolved { auto, .. } = s.event { Some(auto) } else { None }).collect();
    assert_eq!(resolved, vec![false, true, false]);
}

#[test]
fn runtime_mode_decides_what_is_accepted_without_asking_and_every_request_is_recorded() {
    // file change, command, permission, in that order.
    const SCRIPT: &str = r#"{"turns":[[{"step":"request","request":{"type":"file_change_approval","path":"a.rs","summary":"+1"}},{"step":"request","request":{"type":"command_approval","command":"ls"}},{"step":"request","request":{"type":"permission","what":"net"}}]]}"#;
    let cases = [(RuntimeMode::ApprovalRequired, 0), (RuntimeMode::AutoAcceptEdits, 1), (RuntimeMode::Auto, 2), (RuntimeMode::FullAccess, 3)];
    for (mode, auto_count) in cases {
        let t = Temp::new();
        let fake = scenario(SCRIPT);
        let o = open(&t.0, &fake);
        create(&o, "t1", &t.0, mode);
        send(&o, "t1", "m1").unwrap();
        let mut asked = 0;
        loop {
            let p = wait(&o, "t1", "idle or asking", |p| p.status != ThreadStatus::Running);
            if p.status == ThreadStatus::Idle {
                break;
            }
            asked += 1;
            cmd(&o, "t1", &format!("answer-{asked}"), Command::RespondToRequest { request_id: pending_id(&p), response: accept() }).unwrap();
        }
        assert_eq!(asked, 3 - auto_count, "{mode:?}: asked");
        let events = o.events_after("t1", 0);
        let opened = events.iter().filter(|s| matches!(s.event, Event::RuntimeRequestOpened { .. })).count();
        let auto = events.iter().filter(|s| matches!(s.event, Event::RuntimeRequestResolved { auto: true, .. })).count();
        assert_eq!(opened, 3, "{mode:?}: auto-accepted requests are recorded too");
        assert_eq!(auto, auto_count, "{mode:?}: auto");
        // The session heard every answer.
        assert_eq!(fake.record().responses.len(), 3, "{mode:?}");
    }
}

#[test]
fn a_question_takes_answers_not_a_decision() {
    let t = Temp::new();
    let fake = scenario(r#"{"turns":[[{"step":"request","request":{"type":"user_question","question":"Which color?","options":["red","blue"]}},{"step":"text","chunks":["thanks"]}]]}"#);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::FullAccess);
    send(&o, "t1", "m1").unwrap();
    let p = wait(&o, "t1", "question", |p| p.status == ThreadStatus::WaitingForUser);
    assert!(cmd(&o, "t1", "bad", Command::RespondToRequest { request_id: pending_id(&p), response: accept() }).unwrap_err().message.contains("question"));
    let answers = RequestResponse::answer("blue");
    cmd(&o, "t1", "good", Command::RespondToRequest { request_id: pending_id(&p), response: answers.clone() }).unwrap();
    let p = idle(&o, "t1");
    assert_eq!(fake.record().responses, vec![("run-1-r1".to_string(), answers)]);
    assert_eq!(texts(&p), vec!["thanks"]);
}

#[test]
fn several_questions_are_answered_together_by_id() {
    let t = Temp::new();
    let fake = scenario(
        r#"{"turns":[[{"step":"request","request":{"type":"user_question","questions":[
            {"id":"lib","header":"Library","question":"Which library?","options":[{"label":"React","description":"components"},{"label":"Vue"}]},
            {"id":"extras","question":"Which extras?","multi_select":true,"options":[{"label":"Router"},{"label":"Store"}]}]}},{"step":"text","chunks":["ok"]}]]}"#,
    );
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::FullAccess);
    send(&o, "t1", "m1").unwrap();
    let p = wait(&o, "t1", "questions", |p| p.status == ThreadStatus::WaitingForUser);
    let RuntimeRequestKind::UserQuestion { questions } = &p.pending[0].request else { panic!("{:?}", p.pending) };
    assert_eq!(questions.len(), 2);
    assert!(questions[1].multi_select && questions[0].options[0].description == "components");
    let respond = |id: &str, answers: &[(&str, &[&str])]| {
        let answers = answers.iter().map(|(k, v)| (k.to_string(), v.iter().map(|x| x.to_string()).collect())).collect();
        cmd(&o, "t1", id, Command::RespondToRequest { request_id: pending_id(&p), response: RequestResponse::Answers { answers } })
    };
    assert!(respond("a", &[("lib", &["React"])]).unwrap_err().message.contains("every question"));
    assert!(respond("b", &[("lib", &["React"]), ("nope", &["x"])]).unwrap_err().message.contains("do not match"));
    respond("c", &[("lib", &["React"]), ("extras", &["Router", "Store"])]).unwrap();
    idle(&o, "t1");
    let sent = &fake.record().responses[0].1;
    assert_eq!(sent, &RequestResponse::Answers { answers: [("lib".to_string(), vec!["React".to_string()]), ("extras".to_string(), vec!["Router".to_string(), "Store".to_string()])].into() });
}

#[test]
fn an_agent_side_cancel_marks_the_run_interrupted_and_keeps_the_queue() {
    let t = Temp::new();
    let fake = scenario(r#"{"turns":[[{"step":"text","chunks":["start"]},{"step":"interrupted"}]]}"#);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::Auto);
    cmd(&o, "t1", "q", Command::QueueMessage { message_id: "queued".into(), text: "later".into() }).unwrap();
    send(&o, "t1", "m1").unwrap();
    let p = wait(&o, "t1", "interrupted", |p| p.runs.first().is_some_and(|r| r.status == RunStatus::Interrupted));
    assert_eq!(p.status, ThreadStatus::Idle);
    assert!(p.items.iter().all(|i| !matches!(i.body, ItemBody::Error { .. })), "not an error");
    assert!(o.events_after("t1", 0).iter().any(|s| matches!(s.event, Event::RunInterrupted { reason: InterruptReason::Agent, .. })));
}

#[test]
fn plans_and_notices_are_items_of_their_own() {
    let t = Temp::new();
    let fake = scenario(r#"{"turns":[[{"step":"plan","chunks":["1. read\n","2. write"]},{"step":"notice","text":"Heads up"},{"step":"text","chunks":["done"]}]]}"#);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::Auto);
    send(&o, "t1", "m1").unwrap();
    let p = idle(&o, "t1");
    assert!(p.items.iter().any(|i| i.body == ItemBody::Plan { text: "1. read\n2. write".into(), done: true }), "{:?}", p.items);
    assert!(p.items.iter().any(|i| i.body == ItemBody::Notice { text: "Heads up".into() }));
}

#[test]
fn a_session_that_fails_to_start_is_recorded_and_a_refused_resume_forgets_the_old_conversation() {
    let t = Temp::new();
    let ok = scenario(HELLO);
    let o = open(&t.0, &ok);
    create(&o, "t1", &t.0, RuntimeMode::Auto);
    send(&o, "t1", "m1").unwrap();
    let p = idle(&o, "t1");
    let session = p.provider_session_id.clone().expect("the provider's id is kept");
    drop(o);

    // A start that fails for some other reason keeps the id for the next try.
    let fake = scenario(r#"{"turns":[[{"step":"text","chunks":["back"]}]],"start_failures":[{"message":"the program crashed"},{"message":"no such conversation","resume_rejected":true}]}"#);
    let o = open(&t.0, &fake);
    send(&o, "t1", "m2").unwrap();
    let p = wait(&o, "t1", "failed", |p| p.status == ThreadStatus::Failed);
    assert!(p.runs[1].error.as_deref().unwrap().contains("could not start: the program crashed"), "{:?}", p.runs[1].error);
    assert_eq!(p.provider_session_id.as_deref(), Some(session.as_str()));
    assert!(p.items.iter().any(|i| matches!(&i.body, ItemBody::Error { message } if message.contains("the program crashed"))));
    // The session was dropped: the next send starts a new one (with the same resume id) and it is refused.
    send(&o, "t1", "m3").unwrap();
    let p = wait(&o, "t1", "refused", |p| p.runs.len() == 3 && p.status == ThreadStatus::Failed && p.provider_session_id.is_none());
    assert!(p.items.iter().any(|i| matches!(&i.body, ItemBody::Notice { text } if text.contains("could not be continued"))), "{:?}", p.items);
    assert_eq!(fake.record().starts.iter().map(|c| c.resume_session_id.clone()).collect::<Vec<_>>(), vec![Some(session.clone()), Some(session)]);
    // And the one after that is a fresh conversation.
    send(&o, "t1", "m4").unwrap();
    let p = wait(&o, "t1", "fresh", |p| p.runs.len() == 4 && p.status == ThreadStatus::Idle);
    assert_eq!(fake.record().starts[2].resume_session_id, None);
    assert!(p.provider_session_id.is_some());
    // The log replays to the same thing.
    assert_eq!(replay("t1", &o.events_after("t1", 0)), p);
}

#[test]
fn logs_written_before_the_contract_changes_still_load() {
    let t = Temp::new();
    let dir = t.0.join("data/threads/old");
    std::fs::create_dir_all(&dir).unwrap();
    // The shapes the first build wrote: a single-question request with plain option names, answers as a
    // list, usage with two numbers, a plan as a tool, and no `session_failed` or `agent` anywhere.
    let lines = [
        r#"{"seq":1,"at":1,"event":{"type":"thread_created","workspace":"w","cwd":"/tmp","provider":"fake","title":null,"model":null,"effort":null,"mode":"approval_required"}}"#,
        r#"{"seq":2,"at":2,"event":{"type":"run_started","run":"run-1","message_id":"m1"}}"#,
        r#"{"seq":3,"at":3,"event":{"type":"user_message","message_id":"m1","text":"hi","run":"run-1","steer":false}}"#,
        r#"{"seq":4,"at":4,"event":{"type":"item_started","run":"run-1","item":"i1","parent":null,"kind":{"type":"tool_call","name":"plan","input":"[ ] a"}}}"#,
        r#"{"seq":5,"at":5,"event":{"type":"runtime_request_opened","run":"run-1","request_id":"r1","request":{"type":"user_question","question":"Which one?","options":["A","B"]}}}"#,
        r#"{"seq":6,"at":6,"event":{"type":"runtime_request_resolved","request_id":"r1","response":{"type":"answers","answers":["B"]},"auto":false}}"#,
        r#"{"seq":7,"at":7,"event":{"type":"run_completed","run":"run-1","usage":{"input_tokens":5,"output_tokens":6}}}"#,
    ];
    std::fs::write(dir.join("events.jsonl"), lines.join("\n") + "\n").unwrap();
    let o = open(&t.0, &scenario(HELLO));
    let p = o.projection("old").expect("the old thread loads");
    assert_eq!(p.skipped_events, 0);
    assert_eq!(p.runs[0].status, RunStatus::Completed);
    assert_eq!(p.runs[0].usage, Some(Usage::tokens(5, 6)));
    let Some(ItemBody::Request { request, response, .. }) = p.items.iter().find_map(|i| if let b @ ItemBody::Request { .. } = &i.body { Some(b.clone()) } else { None }) else { panic!("no request item") };
    assert_eq!(request, RuntimeRequestKind::question("Which one?", &["A", "B"]));
    assert_eq!(response, Some(RequestResponse::answer("B")));
    // It can be sent to as before.
    send(&o, "old", "m2").unwrap();
    idle(&o, "old");
}

#[test]
fn interrupting_while_waiting_cancels_the_request() {
    let t = Temp::new();
    let fake = scenario(r#"{"turns":[[{"step":"request","request":{"type":"command_approval","command":"ls"}}]]}"#);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::ApprovalRequired);
    send(&o, "t1", "m1").unwrap();
    wait(&o, "t1", "waiting", |p| p.status == ThreadStatus::WaitingForUser);
    cmd(&o, "t1", "i", Command::InterruptRun).unwrap();
    let p = o.projection("t1").unwrap();
    assert!(p.pending.is_empty());
    assert_eq!(p.status, ThreadStatus::Idle);
    let cancelled = o.events_after("t1", 0).iter().any(|s| matches!(s.event, Event::RuntimeRequestResolved { response: RequestResponse::Decision { decision: Decision::Cancel }, auto: true, .. }));
    assert!(cancelled);
}

#[test]
fn a_failed_run_shows_failed_and_the_next_send_recovers() {
    let t = Temp::new();
    let fake = scenario(r#"{"turns":[[{"step":"text","chunks":["partial"]},{"step":"fail","message":"model overloaded"}],[{"step":"text","chunks":["fine now"]}]]}"#);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::Auto);
    send(&o, "t1", "m1").unwrap();
    let p = wait(&o, "t1", "failed", |p| p.status == ThreadStatus::Failed);
    assert_eq!(p.runs[0].error.as_deref(), Some("model overloaded"));
    assert!(p.items.iter().any(|i| i.body == ItemBody::Error { message: "model overloaded".into() }));
    send(&o, "t1", "m2").unwrap();
    let p = wait(&o, "t1", "recovered", |p| p.runs.len() == 2 && p.status == ThreadStatus::Idle);
    assert_eq!(p.runs[1].status, RunStatus::Completed);
    assert_eq!(texts(&p), vec!["partial", "fine now"]);
}

#[test]
fn a_session_that_cannot_start_fails_the_run_and_the_next_send_retries() {
    let t = Temp::new();
    let fake = scenario(HELLO);
    fake.fail_next_start("claude is not signed in");
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::Auto);
    send(&o, "t1", "m1").unwrap();
    let p = wait(&o, "t1", "failed", |p| p.status == ThreadStatus::Failed);
    assert!(p.runs[0].error.as_deref().unwrap().contains("not signed in"));
    send(&o, "t1", "m2").unwrap();
    let p = wait(&o, "t1", "recovered", |p| p.runs.len() == 2 && p.status == ThreadStatus::Idle);
    assert_eq!(p.runs[1].status, RunStatus::Completed);
}

#[test]
fn restart_mid_run_leaves_an_interrupted_item_and_resumes_with_the_session_id() {
    let t = Temp::new();
    let fake = scenario(r#"{"turns":[[{"step":"text","chunks":["half"]},{"step":"request","request":{"type":"command_approval","command":"ls"}}]]}"#);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::ApprovalRequired);
    send(&o, "t1", "m1").unwrap();
    send(&o, "t1", "queued").unwrap();
    let before = wait(&o, "t1", "waiting with a session id", |p| p.status == ThreadStatus::WaitingForUser && p.provider_session_id.is_some());
    let session_id = before.provider_session_id.clone().unwrap();
    drop(o);
    assert_eq!(fake.record().shutdowns, 1, "dropping the orchestrator ends the sessions");

    let fake2 = scenario(HELLO);
    let o = open(&t.0, &fake2);
    let p = o.projection("t1").unwrap();
    assert_eq!(p.status, ThreadStatus::Idle);
    assert_eq!(p.runs[0].status, RunStatus::Interrupted);
    assert!(p.pending.is_empty());
    assert!(p.items.iter().any(|i| i.body == ItemBody::Error { message: "interrupted by restart".into() }));
    assert_eq!(p.queue.len(), 1, "queued messages survive");
    assert_eq!(p.provider_session_id.as_deref(), Some(session_id.as_str()));
    assert!(fake2.record().starts.is_empty(), "nothing starts until a message is sent");
    let interrupted = o.events_after("t1", 0).iter().any(|s| matches!(s.event, Event::RunInterrupted { reason: InterruptReason::Restart, .. }));
    assert!(interrupted);

    send(&o, "t1", "m2").unwrap();
    wait(&o, "t1", "runs done", |p| p.runs.len() == 3 && p.status == ThreadStatus::Idle);
    assert_eq!(fake2.record().starts[0].resume_session_id.as_deref(), Some(session_id.as_str()));
    assert_eq!(fake2.record().turns[0].1, "text of queued", "the queue is served first");
}

#[test]
fn replaying_the_log_equals_the_live_projection() {
    let t = Temp::new();
    let fake = scenario(
        r#"{"turns":[[
        {"step":"reasoning","chunks":["hm"]},
        {"step":"tool","name":"Read","input":"a.txt","output":"contents"},
        {"step":"subagent","name":"explore","steps":[{"step":"text","chunks":["x","y"]},{"step":"tool","name":"Grep","input":"q","output":"hits","fail":true}]},
        {"step":"file_change","path":"a.txt","summary":"+2 -1"},
        {"step":"request","request":{"type":"command_approval","command":"ls"}},
        {"step":"text","chunks":["all ","done"]},
        {"step":"finish","input_tokens":9,"output_tokens":8}
    ]],"repeat_last":true}"#,
    );
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::ApprovalRequired);
    send(&o, "t1", "m1").unwrap();
    let p = wait(&o, "t1", "waiting", |p| p.status == ThreadStatus::WaitingForUser);
    cmd(&o, "t1", "a", Command::RespondToRequest { request_id: pending_id(&p), response: accept() }).unwrap();
    idle(&o, "t1");
    cmd(&o, "t1", "r", Command::Rename { title: "Renamed".into() }).unwrap();
    cmd(&o, "t1", "mo", Command::SetModel { model: Some("m2".into()) }).unwrap();
    cmd(&o, "t1", "ef", Command::SetEffort { effort: Some("high".into()) }).unwrap();
    cmd(&o, "t1", "rm", Command::SetRuntimeMode { mode: RuntimeMode::AutoAcceptEdits }).unwrap();
    send(&o, "t1", "m2").unwrap();
    let live = wait(&o, "t1", "second run", |p| p.runs.len() == 2 && p.status == ThreadStatus::WaitingForUser);
    cmd(&o, "t1", "int", Command::InterruptRun).unwrap();
    let live = o.projection("t1").unwrap_or(live);
    // Nested items are really nested.
    assert!(live.items.iter().any(|i| matches!(&i.body, ItemBody::Subagent { items, .. } if items.len() == 2)));
    let from_log = replay("t1", &o.events_after("t1", 0));
    assert_eq!(from_log, live);
    // And so is what a fresh process reads from disk.
    drop(o);
    let log = Store::open(&t.0.join("data")).unwrap().load("t1").unwrap();
    assert_eq!(replay("t1", &log.events), live);
    let o = open(&t.0, &fake);
    assert_eq!(o.projection("t1").unwrap(), live);
    assert_eq!(live.title, "Renamed");
    assert_eq!((live.model.as_deref(), live.effort.as_deref(), live.mode), (Some("m2"), Some("high"), RuntimeMode::AutoAcceptEdits));
}

#[test]
fn a_torn_last_line_is_ignored_and_repaired() {
    let t = Temp::new();
    let fake = scenario(HELLO);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::Auto);
    send(&o, "t1", "m1").unwrap();
    let good = idle(&o, "t1");
    drop(o);
    let log = t.0.join("data/threads/t1/events.jsonl");
    let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
    f.write_all(br#"{"seq":99,"at":1,"event":{"type":"item_del"#).unwrap();
    drop(f);

    let o = open(&t.0, &fake);
    assert_eq!(o.projection("t1").unwrap(), good);
    // The next command lands on a clean line with the next sequence.
    send(&o, "t1", "m2").unwrap();
    let p = wait(&o, "t1", "second run", |p| p.runs.len() == 2 && p.status == ThreadStatus::Idle);
    assert_eq!(p.last_seq, good.last_seq + o.events_after("t1", good.last_seq).len() as u64);
    drop(o);
    let loaded = Store::open(&t.0.join("data")).unwrap().load("t1").unwrap();
    assert!(!loaded.torn_tail && loaded.corrupt_lines == 0);
    assert_eq!(loaded.events.iter().map(|s| s.seq).collect::<Vec<_>>(), (1..=p.last_seq).collect::<Vec<_>>());
}

#[test]
fn an_event_type_from_a_newer_build_is_skipped_and_counted() {
    let t = Temp::new();
    let fake = scenario(HELLO);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::Auto);
    send(&o, "t1", "m1").unwrap();
    let good = idle(&o, "t1");
    drop(o);
    let log = t.0.join("data/threads/t1/events.jsonl");
    let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
    writeln!(f, r#"{{"seq":{},"at":5,"event":{{"type":"from_the_future","anything":[1,2]}}}}"#, good.last_seq + 1).unwrap();
    drop(f);

    let o = open(&t.0, &fake);
    let p = o.projection("t1").unwrap();
    assert_eq!(p.skipped_events, 1);
    assert_eq!(p.last_seq, good.last_seq + 1);
    assert_eq!(texts(&p), texts(&good));
    send(&o, "t1", "m2").unwrap();
    let p = wait(&o, "t1", "second run", |p| p.runs.len() == 2 && p.status == ThreadStatus::Idle);
    assert!(p.last_seq > good.last_seq + 1, "sequences go on after the unknown line");
}

#[test]
fn subscribing_after_a_sequence_gets_exactly_the_missing_events() {
    let t = Temp::new();
    let fake = scenario(HOLD_THEN_TEXT);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::Auto);
    send(&o, "t1", "m1").unwrap();
    wait(&o, "t1", "started", |p| p.status == ThreadStatus::Running);
    let seen = o.projection("t1").unwrap().last_seq;

    // Nothing known: a snapshot, no replay.
    let s = o.subscribe_thread("t1", None).unwrap();
    assert_eq!(s.snapshot.as_ref().unwrap().last_seq, seen);
    assert!(s.replay.is_empty());
    // Ahead of the log: a snapshot as well.
    assert!(o.subscribe_thread("t1", Some(seen + 50)).unwrap().snapshot.is_some());

    // A client that stopped listening three events ago.
    let behind = seen - 3;
    let s = o.subscribe_thread("t1", Some(behind)).unwrap();
    assert!(s.snapshot.is_none());
    assert_eq!(s.replay.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![behind + 1, behind + 2, behind + 3]);
    // Up to date: nothing to replay, then live events follow without a gap or repeat.
    let live = o.subscribe_thread("t1", Some(seen)).unwrap();
    assert!(live.replay.is_empty());
    fake.release();
    let mut got = Vec::new();
    while let Ok(e) = live.live.recv_timeout(Duration::from_secs(3)) {
        let done = matches!(e.event, Event::RunCompleted { .. });
        got.push(e.seq);
        if done {
            break;
        }
    }
    assert_eq!(got.first(), Some(&(seen + 1)));
    assert!(got.windows(2).all(|w| w[1] == w[0] + 1), "{got:?}");
    let all = o.events_after("t1", seen);
    assert_eq!(got, all.iter().map(|e| e.seq).collect::<Vec<_>>());
    // A thread that is gone cannot be subscribed to.
    assert!(o.subscribe_thread("nope", None).is_err());
}

#[test]
fn the_shell_list_counts_pending_requests_and_resumes_by_sequence() {
    let t = Temp::new();
    let fake = scenario(r#"{"turns":[[{"step":"request","request":{"type":"command_approval","command":"ls"}},{"step":"text","chunks":["ok"]}]],"repeat_last":true}"#);
    let o = open(&t.0, &fake);
    let sub = o.subscribe_shell(None);
    assert_eq!(sub.snapshot, Some(vec![]));
    create(&o, "t1", &t.0, RuntimeMode::ApprovalRequired);
    create(&o, "t2", &t.0, RuntimeMode::ApprovalRequired);
    send(&o, "t1", "m1").unwrap();
    let p = wait(&o, "t1", "waiting", |p| p.status == ThreadStatus::WaitingForUser);
    let rows = o.list_threads();
    let t1 = rows.iter().find(|r| r.id == "t1").unwrap();
    assert_eq!((t1.status, t1.pending_requests, t1.workspace.as_str(), t1.title.as_str()), (ThreadStatus::WaitingForUser, 1, "ws-1", "text of m1"));
    assert_eq!(rows.iter().find(|r| r.id == "t2").unwrap().pending_requests, 0);

    // The live stream said so too.
    let mut last_t1 = None;
    while let Ok(e) = sub.live.recv_timeout(Duration::from_millis(300)) {
        if let ShellChange::Upsert(s) = e.change {
            if s.id == "t1" {
                last_t1 = Some(s);
            }
        }
    }
    assert_eq!(last_t1.unwrap().pending_requests, 1);

    // Resume from a point: exactly the changes after it.
    let seq_now = o.subscribe_shell(None).shell_seq;
    cmd(&o, "t1", "ok", Command::RespondToRequest { request_id: pending_id(&p), response: accept() }).unwrap();
    idle(&o, "t1");
    cmd(&o, "t2", "del", Command::Delete).unwrap();
    let resumed = o.subscribe_shell(Some(seq_now));
    assert!(resumed.snapshot.is_none());
    assert!(resumed.replay.iter().all(|e| e.seq > seq_now));
    assert!(resumed.replay.iter().any(|e| e.change == ShellChange::Removed("t2".into())));
    assert!(resumed.replay.iter().any(|e| matches!(&e.change, ShellChange::Upsert(s) if s.id == "t1" && s.pending_requests == 0 && s.status == ThreadStatus::Idle)));
    assert_eq!(resumed.replay.iter().map(|e| e.seq).collect::<Vec<_>>(), (seq_now + 1..=resumed.shell_seq).collect::<Vec<_>>());

    // The index file holds the list; a restart rebuilds the same rows, and an old sequence gets a snapshot.
    let before = o.list_threads();
    drop(o);
    assert!(t.0.join("data/threads/index.json").is_file());
    assert!(!t.0.join("data/threads/t2").exists(), "a deleted thread's folder is gone");
    let o = open(&t.0, &fake);
    assert_eq!(o.list_threads(), before);
    assert!(o.subscribe_shell(Some(0)).snapshot.is_some());
}

#[test]
fn rollback_restores_files_and_drops_later_items() {
    let t = Temp::new();
    let repo = t.0.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = Proc::new("git").current_dir(&repo).args(["-c", "user.name=T", "-c", "user.email=t@e.x", "-c", "commit.gpgsign=false"]).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "committed\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "init"]);
    let head = git(&["rev-parse", "HEAD"]);

    let fake = scenario(HELLO);
    let o = open_with(&t.0, &fake, |opts| opts.checkpoints = true);
    create(&o, "t1", &repo, RuntimeMode::Auto);
    std::fs::write(repo.join("a.txt"), "state one\n").unwrap();
    send(&o, "t1", "m1").unwrap();
    let p = idle(&o, "t1");
    assert_eq!(p.checkpoints.len(), 1);
    assert_eq!(p.runs[0].checkpoint, Some(1));
    // The agent's first run changes things.
    std::fs::write(repo.join("a.txt"), "state two\n").unwrap();
    std::fs::write(repo.join("b.txt"), "new file\n").unwrap();
    send(&o, "t1", "m2").unwrap();
    let p = wait(&o, "t1", "two runs", |p| p.runs.len() == 2 && p.status == ThreadStatus::Idle);
    assert_eq!(p.checkpoints.iter().map(|c| c.number).collect::<Vec<_>>(), vec![1, 2]);
    std::fs::write(repo.join("a.txt"), "state three\n").unwrap();
    std::fs::write(repo.join("c.txt"), "also new\n").unwrap();
    let status_before = git(&["status", "--porcelain"]);

    // Going back to the start of run 2 restores the world of "state two".
    cmd(&o, "t1", "rb2", Command::RollBack { checkpoint: 2 }).unwrap();
    assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "state two\n");
    assert_eq!(std::fs::read_to_string(repo.join("b.txt")).unwrap(), "new file\n");
    assert!(!repo.join("c.txt").exists());
    let p = o.projection("t1").unwrap();
    assert_eq!(p.runs.len(), 1);
    assert_eq!(texts(&p), vec!["Hello there"]);
    assert_eq!(p.checkpoints.len(), 1);
    assert_ne!(git(&["status", "--porcelain"]), status_before);

    // Back to the start of run 1.
    cmd(&o, "t1", "rb1", Command::RollBack { checkpoint: 1 }).unwrap();
    assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "state one\n");
    assert!(!repo.join("b.txt").exists());
    let p = o.projection("t1").unwrap();
    assert!(p.runs.is_empty() && p.items.is_empty() && p.checkpoints.is_empty());
    assert_eq!(p.status, ThreadStatus::Idle);
    // Gone points are refused in words, the branch and index were never touched, and the hidden refs are cleaned.
    assert!(cmd(&o, "t1", "rb3", Command::RollBack { checkpoint: 2 }).unwrap_err().message.contains("no saved point"));
    assert_eq!(git(&["rev-parse", "HEAD"]), head);
    assert_eq!(git(&["branch", "--list"]).trim_start_matches("* "), "main");
    assert_eq!(git(&["for-each-ref", "refs/pyro-studio"]), "");
    // The thread is usable and the next run is run 1 again, with a fresh checkpoint.
    send(&o, "t1", "m3").unwrap();
    let p = idle(&o, "t1");
    assert_eq!((p.runs[0].id.as_str(), p.checkpoints.len()), ("run-1", 1));
    // The log replays to the same thing.
    assert_eq!(replay("t1", &o.events_after("t1", 0)), p);
    // Delete removes the hidden refs too.
    cmd(&o, "t1", "del", Command::Delete).unwrap();
    assert_eq!(git(&["for-each-ref", "refs/pyro-studio"]), "");
}

#[test]
fn rollback_is_refused_while_a_run_is_in_progress() {
    let t = Temp::new();
    let repo = t.0.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    Proc::new("git").current_dir(&repo).args(["init", "-q"]).status().unwrap();
    let fake = scenario(HOLD_THEN_TEXT);
    let o = open_with(&t.0, &fake, |opts| opts.checkpoints = true);
    create(&o, "t1", &repo, RuntimeMode::Auto);
    send(&o, "t1", "m1").unwrap();
    wait(&o, "t1", "checkpoint", |p| p.checkpoints.len() == 1);
    assert!(cmd(&o, "t1", "rb", Command::RollBack { checkpoint: 1 }).unwrap_err().message.contains("Stop the run"));
    fake.release();
    idle(&o, "t1");
}

#[test]
fn the_action_bus_is_handed_to_every_session_as_an_mcp_server() {
    let t = Temp::new();
    let fake = scenario(HELLO);
    let extra = McpServerConfig { name: "docs".into(), command: "/bin/docs-mcp".into(), args: vec!["--x".into()], env: Default::default() };
    let o = open_with(&t.0, &fake, |opts| {
        opts.mcp_bridge = Some(McpBridge { binary: "/opt/studio/studio-mcp".into(), socket: "/tmp/studio.sock".into() });
        opts.extra_mcp_servers = vec![extra.clone()];
    });
    create(&o, "t1", &t.0, RuntimeMode::Auto);
    send(&o, "t1", "m1").unwrap();
    idle(&o, "t1");
    let ctx = &fake.record().starts[0];
    assert_eq!(ctx.thread, "t1");
    assert_eq!(ctx.cwd, t.0.to_string_lossy());
    assert_eq!(ctx.mode, RuntimeMode::Auto);
    assert_eq!(
        ctx.mcp_servers,
        vec![McpServerConfig { name: "studio".into(), command: "/opt/studio/studio-mcp".into(), args: vec!["--socket".into(), "/tmp/studio.sock".into(), "--thread".into(), "t1".into()], env: Default::default() }, extra]
    );
}

#[test]
fn settings_reach_the_live_session_and_the_rest_is_refused_in_words() {
    let t = Temp::new();
    let fake = scenario(HELLO);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::ApprovalRequired);
    assert!(o.dispatch(Envelope::new("x", "nope", Command::RunNext)).unwrap_err().message.contains("does not exist"));
    assert!(o.dispatch(Envelope::new("c2", "t1", Command::CreateThread { workspace: "w".into(), cwd: "/".into(), provider: "fake".into(), title: None, model: None, effort: None, mode: RuntimeMode::Auto })).unwrap_err().message.contains("already exists"));
    assert!(o.dispatch(Envelope::new("c3", "t9", Command::CreateThread { workspace: "w".into(), cwd: "/".into(), provider: "nobody".into(), title: None, model: None, effort: None, mode: RuntimeMode::Auto })).unwrap_err().message.contains("nobody"));
    assert!(o.dispatch(Envelope::new("c4", "../evil", Command::CreateThread { workspace: "w".into(), cwd: "/".into(), provider: "fake".into(), title: None, model: None, effort: None, mode: RuntimeMode::Auto })).is_err());
    assert!(send(&o, "t1", "m0").is_ok());
    idle(&o, "t1");
    assert!(cmd(&o, "t1", "e", Command::SendMessage { message_id: "blank".into(), text: "   ".into() }).unwrap_err().message.contains("empty"));
    cmd(&o, "t1", "m", Command::SetModel { model: Some("opus".into()) }).unwrap();
    cmd(&o, "t1", "e2", Command::SetEffort { effort: Some("low".into()) }).unwrap();
    cmd(&o, "t1", "md", Command::SetRuntimeMode { mode: RuntimeMode::FullAccess }).unwrap();
    // Setting what is already set stores nothing.
    let n = o.events_after("t1", 0).len();
    cmd(&o, "t1", "md2", Command::SetRuntimeMode { mode: RuntimeMode::FullAccess }).unwrap();
    assert_eq!(o.events_after("t1", 0).len(), n);
    let r = fake.record();
    assert_eq!(r.models, vec![(Some("opus".to_string()), None), (Some("opus".to_string()), Some("low".to_string()))]);
    assert_eq!(r.modes, vec![RuntimeMode::FullAccess]);
    // Archive: no more sending, and the session is shut down; restoring brings sending back.
    cmd(&o, "t1", "ar", Command::Archive { archived: true }).unwrap();
    assert_eq!(fake.record().shutdowns, 1);
    assert!(send(&o, "t1", "late").unwrap_err().message.contains("archived"));
    assert!(o.list_threads()[0].archived);
    cmd(&o, "t1", "un", Command::Archive { archived: false }).unwrap();
    send(&o, "t1", "back").unwrap();
    wait(&o, "t1", "run after restore", |p| p.runs.len() == 2 && p.status == ThreadStatus::Idle);
    assert_eq!(fake.record().starts.len(), 2, "a new session started");
    assert_eq!(fake.record().starts[1].model.as_deref(), Some("opus"));
    assert!(fake.record().starts[1].resume_session_id.is_some());
    // Delete.
    cmd(&o, "t1", "del", Command::Delete).unwrap();
    assert!(o.projection("t1").is_none());
    assert!(o.list_threads().is_empty());
}

#[test]
fn the_provider_s_title_applies_until_the_person_names_the_thread() {
    let t = Temp::new();
    let fake = scenario(r#"{"turns":[[{"step":"session_info","title":"Agent title one"},{"step":"finish"}],[{"step":"session_info","title":"Agent title two"},{"step":"finish"}],[{"step":"session_info","title":"Agent title three"},{"step":"finish"}]]}"#);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::Auto);
    send(&o, "t1", "m1").unwrap();
    let p = wait(&o, "t1", "the agent's title", |p| p.title == "Agent title one" && p.status == ThreadStatus::Idle);
    assert!(!p.title_user && p.title_locked);
    send(&o, "t1", "m2").unwrap();
    wait(&o, "t1", "the second title", |p| p.title == "Agent title two" && p.runs.len() == 2);
    idle(&o, "t1");
    cmd(&o, "t1", "rename", Command::Rename { title: "My name".into() }).unwrap();
    send(&o, "t1", "m3").unwrap();
    let p = wait(&o, "t1", "the third run", |p| p.runs.len() == 3 && p.status == ThreadStatus::Idle);
    assert_eq!(p.title, "My name", "a rename is never overwritten");
    assert!(p.title_user);
    // The same after a restart: the log says who named it.
    drop(o);
    let o = open(&t.0, &fake);
    assert_eq!(o.projection("t1").unwrap().title, "My name");
    assert!(o.projection("t1").unwrap().title_user);
}

#[test]
fn a_title_given_at_creation_is_the_person_s() {
    let t = Temp::new();
    let fake = scenario(r#"{"turns":[[{"step":"session_info","title":"Agent title"},{"step":"finish"}]]}"#);
    let o = open(&t.0, &fake);
    o.dispatch(Envelope::new("c", "t1", Command::CreateThread { workspace: "w".into(), cwd: t.0.to_string_lossy().into_owned(), provider: "fake".into(), title: Some("Given".into()), model: None, effort: None, mode: RuntimeMode::Auto })).unwrap();
    send(&o, "t1", "m1").unwrap();
    let p = idle(&o, "t1");
    assert_eq!(p.title, "Given");
}

#[test]
fn reported_models_are_kept_per_provider_cached_on_disk_and_announced_once() {
    let t = Temp::new();
    let models = r#"{"step":"session_info","models":[{"id":"a","name":"A"},{"id":"b","name":"B"}],"current_model":"a"}"#;
    let fake = scenario(&format!(r#"{{"turns":[[{models},{models},{{"step":"session_info","current_model":"b"}},{{"step":"finish"}}]]}}"#));
    let o = open(&t.0, &fake);
    assert!(o.provider_models("fake").is_none());
    let sub = o.subscribe_shell(None);
    create(&o, "t1", &t.0, RuntimeMode::Auto);
    send(&o, "t1", "m1").unwrap();
    idle(&o, "t1");
    let got = o.provider_models("fake").unwrap();
    assert_eq!(got.models, vec![ModelOption { id: "a".into(), name: "A".into() }, ModelOption { id: "b".into(), name: "B".into() }]);
    assert_eq!(got.current.as_deref(), Some("b"), "a report with only the current model keeps the list");
    let changes: Vec<_> = sub.live.try_iter().filter(|e| e.change == ShellChange::ProvidersChanged).collect();
    assert_eq!(changes.len(), 2, "the same report twice says nothing the second time: the list, then the new current model");
    assert!(t.0.join("data/threads/provider-models.json").exists());
    drop(o);
    let o = open(&t.0, &fake);
    assert_eq!(o.provider_models("fake").unwrap(), got, "a restart reads the cache before any session exists");
}

#[test]
fn text_with_a_delay_streams_slowly_and_stops_at_once_on_interrupt() {
    let t = Temp::new();
    let fake = scenario(r#"{"turns":[[{"step":"text","chunks":["a ","b ","c ","d "],"delay_ms":150},{"step":"finish"}]]}"#);
    let o = open(&t.0, &fake);
    create(&o, "t1", &t.0, RuntimeMode::Auto);
    send(&o, "t1", "m1").unwrap();
    let part = wait(&o, "t1", "part of the text", |p| texts(p).first().is_some_and(|x| !x.is_empty()));
    assert_eq!(part.status, ThreadStatus::Running);
    assert!(texts(&part)[0].len() < "a b c d ".len());
    let t0 = std::time::Instant::now();
    cmd(&o, "t1", "stop", Command::InterruptRun).unwrap();
    let p = idle(&o, "t1");
    assert!(t0.elapsed() < Duration::from_millis(1000));
    assert_eq!(p.runs[0].status, RunStatus::Interrupted);
    assert!(texts(&p)[0].len() < "a b c d ".len(), "the rest never came: {:?}", texts(&p));
}
