//! A provider that follows a script, for tests (and for UI work before a real agent is
//! wired). It never starts a process or touches the network.
//!
//! A scenario is JSON: a list of turns, each a list of steps.
//!
//! ```json
//! {"turns": [[
//!   {"step": "text", "chunks": ["Hel", "lo"]},
//!   {"step": "tool", "name": "Read", "input": "a.txt", "output": "..."},
//!   {"step": "request", "request": {"type": "command_approval", "command": "ls"}},
//!   {"step": "hold"},
//!   {"step": "write_file", "path": "a.txt", "content": "new\n"},
//!   {"step": "finish", "input_tokens": 10, "output_tokens": 5}
//! ]], "repeat_last": true, "start_failures": [{"message": "no such program"}]}
//! ```
//!
//! `hold` blocks until [`FakeProvider::release`], a steer or an interrupt (an interrupt ends the
//! turn without another event, a steer or release goes on). `request` blocks until the answer
//! comes (or an interrupt). Every wait gives up after 20 seconds with a failed run, so a broken
//! test cannot hang. A turn that ends without `finish` or `fail` finishes by itself.
//!
//! `text` takes an optional `delay_ms`: it sleeps that long between chunks (interruptible), so a
//! test can look at a transcript that is genuinely half written. `session_info` (`title`,
//! `models: [{id, name}]`, `current_model`) hands the orchestrator what a real agent reports.
//!
//! Other steps: `plan` (chunks), `notice` (text), `write_file` (writes `content` to `path`
//! under the session's folder, then shows a file change), `interrupted` (the agent cancels
//! the run), `session_fail` (the session dies with `message`; `resume_rejected` optional).
//! `start_failures` makes the first sessions fail to start (a `SessionFailed` and nothing else),
//! one entry per start.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::model::*;
use super::session::*;

const WAIT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    /// `delay_ms`: sleep this long before each chunk after the first (an interrupt or shutdown ends it at once).
    Text {
        chunks: Vec<String>,
        #[serde(default)]
        delay_ms: u64,
    },
    Reasoning { chunks: Vec<String> },
    /// What a provider reports about its session: a title for the thread, its model list, the current model.
    SessionInfo {
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        models: Option<Vec<ModelOption>>,
        #[serde(default)]
        current_model: Option<String>,
    },
    Tool {
        name: String,
        #[serde(default)]
        input: String,
        #[serde(default)]
        output: String,
        #[serde(default)]
        fail: bool,
    },
    FileChange { path: String, summary: String },
    Plan { chunks: Vec<String> },
    Notice { text: String },
    /// Writes `content` to `path` (relative to the session's folder), then shows the change.
    WriteFile { path: String, content: String },
    /// The agent cancels the run.
    Interrupted,
    /// The session dies.
    SessionFail {
        message: String,
        #[serde(default)]
        resume_rejected: bool,
    },
    Request {
        request: RuntimeRequestKind,
        /// End the turn when the answer is a decline or cancel.
        #[serde(default)]
        stop_on_decline: bool,
    },
    Subagent { name: String, steps: Vec<Step> },
    Hold,
    Fail { message: String },
    Finish {
        #[serde(default)]
        input_tokens: u64,
        #[serde(default)]
        output_tokens: u64,
        #[serde(default)]
        cost_usd: Option<f64>,
        #[serde(default)]
        context_used: Option<u64>,
        #[serde(default)]
        context_size: Option<u64>,
    },
}

/// A session start that fails.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StartFailure {
    pub message: String,
    #[serde(default)]
    pub resume_rejected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Scenario {
    pub turns: Vec<Vec<Step>>,
    /// Turns after the last scripted one repeat it (otherwise they answer "ok").
    #[serde(default)]
    pub repeat_last: bool,
    /// The first sessions to start fail with these, in order.
    #[serde(default)]
    pub start_failures: Vec<StartFailure>,
}

/// What the fake was asked, for assertions.
#[derive(Clone, Debug, Default)]
pub struct FakeRecord {
    pub starts: Vec<SessionContext>,
    pub turns: Vec<(RunId, String)>,
    pub steers: Vec<String>,
    pub interrupts: u32,
    pub responses: Vec<(RequestId, RequestResponse)>,
    pub models: Vec<(Option<String>, Option<String>)>,
    pub modes: Vec<RuntimeMode>,
    pub shutdowns: u32,
}

enum Control {
    Turn(RunId, String),
    Steer,
    Interrupt,
    Respond(RequestId, RequestResponse),
    Release,
    Shutdown,
}

#[derive(Clone)]
pub struct FakeProvider {
    scenario: Arc<Scenario>,
    record: Arc<Mutex<FakeRecord>>,
    next_turn: Arc<Mutex<usize>>,
    sessions: Arc<Mutex<Vec<Sender<Control>>>>,
    start_error: Arc<Mutex<Option<String>>>,
    starts_seen: Arc<Mutex<usize>>,
}

impl FakeProvider {
    pub fn new(scenario: Scenario) -> FakeProvider {
        FakeProvider { scenario: Arc::new(scenario), record: Default::default(), next_turn: Default::default(), sessions: Default::default(), start_error: Default::default(), starts_seen: Default::default() }
    }

    pub fn from_json(json: &str) -> Result<FakeProvider, String> {
        serde_json::from_str::<Scenario>(json).map(FakeProvider::new).map_err(|e| format!("The scenario is not valid: {e}"))
    }

    pub fn record(&self) -> FakeRecord {
        self.record.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Lets every session that is in a `hold` step go on.
    pub fn release(&self) {
        for s in self.sessions.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            let _ = s.send(Control::Release);
        }
    }

    /// Makes the next session start fail with this message (once).
    pub fn fail_next_start(&self, message: &str) {
        *self.start_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(message.to_string());
    }

    fn script_for_next_turn(&self) -> Vec<Step> {
        let mut n = self.next_turn.lock().unwrap_or_else(|e| e.into_inner());
        let i = *n;
        *n += 1;
        match self.scenario.turns.get(i).or_else(|| self.scenario.repeat_last.then(|| self.scenario.turns.last()).flatten()) {
            Some(s) => s.clone(),
            None => vec![Step::Text { chunks: vec!["ok".into()], delay_ms: 0 }],
        }
    }
}

static SESSION_NUMBER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl SessionFactory for FakeProvider {
    fn start(&self, ctx: SessionContext) -> Result<SessionHandle, String> {
        if let Some(e) = self.start_error.lock().unwrap_or_else(|e| e.into_inner()).take() {
            return Err(e);
        }
        let failure = {
            let mut n = self.starts_seen.lock().unwrap_or_else(|e| e.into_inner());
            let i = *n;
            *n += 1;
            self.scenario.start_failures.get(i).cloned()
        };
        let session_id = ctx.resume_session_id.clone().unwrap_or_else(|| format!("fake-session-{}", SESSION_NUMBER.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
        let cwd = ctx.cwd.clone();
        self.record.lock().unwrap_or_else(|e| e.into_inner()).starts.push(ctx);
        let (ev_tx, ev_rx) = mpsc::channel();
        let (ctl_tx, ctl_rx) = mpsc::channel();
        if let Some(f) = failure {
            let _ = ev_tx.send(ProviderEvent::SessionFailed { message: f.message, resume_rejected: f.resume_rejected });
            drop(ev_tx);
            return Ok(SessionHandle { session: Box::new(FakeSession { ctl: ctl_tx, record: self.record.clone(), join: None, _idle: Some(ctl_rx) }), events: ev_rx });
        }
        let _ = ev_tx.send(ProviderEvent::SessionStarted { session_id });
        self.sessions.lock().unwrap_or_else(|e| e.into_inner()).push(ctl_tx.clone());
        let provider = self.clone();
        let join = std::thread::Builder::new().name("fake-provider".into()).spawn(move || worker(provider, cwd, ctl_rx, ev_tx)).map_err(|e| e.to_string())?;
        Ok(SessionHandle { session: Box::new(FakeSession { ctl: ctl_tx, record: self.record.clone(), join: Some(join), _idle: None }), events: ev_rx })
    }
}

struct FakeSession {
    ctl: Sender<Control>,
    record: Arc<Mutex<FakeRecord>>,
    join: Option<JoinHandle<()>>,
    /// A session that failed to start keeps its control channel open, as a real one's pipe is.
    _idle: Option<Receiver<Control>>,
}

impl FakeSession {
    fn rec(&self) -> std::sync::MutexGuard<'_, FakeRecord> {
        self.record.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl ProviderSession for FakeSession {
    fn send_turn(&mut self, run: &RunId, text: &str) -> Result<(), String> {
        self.rec().turns.push((run.clone(), text.to_string()));
        self.ctl.send(Control::Turn(run.clone(), text.to_string())).map_err(|_| "The fake session has ended.".to_string())
    }

    fn steer(&mut self, text: &str) -> Result<(), String> {
        self.rec().steers.push(text.to_string());
        self.ctl.send(Control::Steer).map_err(|_| "The fake session has ended.".to_string())
    }

    fn interrupt(&mut self) {
        self.rec().interrupts += 1;
        let _ = self.ctl.send(Control::Interrupt);
    }

    fn respond(&mut self, request_id: &RequestId, response: &RequestResponse) {
        self.rec().responses.push((request_id.clone(), response.clone()));
        let _ = self.ctl.send(Control::Respond(request_id.clone(), response.clone()));
    }

    fn set_model(&mut self, model: Option<&str>, effort: Option<&str>) {
        self.rec().models.push((model.map(str::to_string), effort.map(str::to_string)));
    }

    fn set_mode(&mut self, mode: RuntimeMode) {
        self.rec().modes.push(mode);
    }

    fn shutdown(&mut self) {
        if let Some(join) = self.join.take() {
            self.rec().shutdowns += 1;
            let _ = self.ctl.send(Control::Shutdown);
            let _ = join.join();
        }
    }
}

impl Drop for FakeSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum Flow {
    Go,
    Stop,
    Exit,
}

struct Turn<'a> {
    cwd: String,
    run: RunId,
    rx: &'a Receiver<Control>,
    tx: &'a Sender<ProviderEvent>,
    items: u32,
    requests: u32,
}

impl Turn<'_> {
    fn emit(&self, e: ProviderEvent) {
        let _ = self.tx.send(e);
    }

    fn item_id(&mut self) -> String {
        self.items += 1;
        format!("{}-i{}", self.run, self.items)
    }

    fn start(&mut self, parent: &Option<String>, kind: ItemKind) -> String {
        let item = self.item_id();
        self.emit(ProviderEvent::ItemStarted { run: self.run.clone(), item: item.clone(), parent: parent.clone(), kind });
        item
    }

    fn finish_item(&self, item: &str, status: ItemStatus, output: Option<String>) {
        self.emit(ProviderEvent::ItemCompleted { run: self.run.clone(), item: item.to_string(), status, output });
    }

    fn streamed(&mut self, parent: &Option<String>, kind: ItemKind, chunks: &[String], delay_ms: u64) -> Flow {
        let item = self.start(parent, kind);
        for (i, c) in chunks.iter().enumerate() {
            if i > 0 && delay_ms > 0 {
                let flow = self.pause(Duration::from_millis(delay_ms));
                if !matches!(flow, Flow::Go) {
                    return flow;
                }
            }
            self.emit(ProviderEvent::ItemDelta { run: self.run.clone(), item: item.clone(), text: c.clone() });
        }
        self.finish_item(&item, ItemStatus::Completed, None);
        Flow::Go
    }

    /// Sleeps; an interrupt stops the turn and a shutdown ends the session. Other controls are dropped.
    fn pause(&mut self, d: Duration) -> Flow {
        let end = std::time::Instant::now() + d;
        loop {
            let left = end.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Flow::Go;
            }
            match self.rx.recv_timeout(left) {
                Ok(Control::Interrupt) => return Flow::Stop,
                Ok(Control::Shutdown) => return Flow::Exit,
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => return Flow::Go,
                Err(RecvTimeoutError::Disconnected) => return Flow::Exit,
            }
        }
    }

    fn fail(&self, message: &str) -> Flow {
        self.emit(ProviderEvent::RunFailed { run: self.run.clone(), message: message.to_string() });
        Flow::Stop
    }

    fn steps(&mut self, steps: &[Step], parent: &Option<String>) -> Flow {
        for step in steps {
            let flow = match step {
                Step::Text { chunks, delay_ms } => self.streamed(parent, ItemKind::AssistantText, chunks, *delay_ms),
                Step::Reasoning { chunks } => self.streamed(parent, ItemKind::Reasoning, chunks, 0),
                Step::SessionInfo { title, models, current_model } => {
                    self.emit(ProviderEvent::SessionInfo { title: title.clone(), models: models.clone(), current_model: current_model.clone() });
                    Flow::Go
                }
                Step::Tool { name, input, output, fail } => {
                    let item = self.start(parent, ItemKind::ToolCall { name: name.clone(), input: input.clone() });
                    self.finish_item(&item, if *fail { ItemStatus::Failed } else { ItemStatus::Completed }, Some(output.clone()));
                    Flow::Go
                }
                Step::FileChange { path, summary } => {
                    self.start(parent, ItemKind::FileChange { path: path.clone(), summary: summary.clone() });
                    Flow::Go
                }
                Step::Plan { chunks } => {
                    let item = self.start(parent, ItemKind::Plan { text: String::new() });
                    for c in chunks {
                        self.emit(ProviderEvent::ItemDelta { run: self.run.clone(), item: item.clone(), text: c.clone() });
                    }
                    self.finish_item(&item, ItemStatus::Completed, None);
                    Flow::Go
                }
                Step::Notice { text } => {
                    self.emit(ProviderEvent::Notice { run: Some(self.run.clone()), text: text.clone() });
                    Flow::Go
                }
                Step::WriteFile { path, content } => {
                    let target = std::path::Path::new(&self.cwd).join(path);
                    if let Some(dir) = target.parent() {
                        let _ = std::fs::create_dir_all(dir);
                    }
                    match std::fs::write(&target, content) {
                        Ok(()) => {
                            self.start(parent, ItemKind::FileChange { path: path.clone(), summary: format!("wrote {} bytes", content.len()) });
                            Flow::Go
                        }
                        Err(e) => return self.fail(&format!("The fake provider could not write {path}: {e}")),
                    }
                }
                Step::Interrupted => {
                    self.emit(ProviderEvent::RunInterrupted { run: self.run.clone() });
                    return Flow::Stop;
                }
                Step::SessionFail { message, resume_rejected } => {
                    self.emit(ProviderEvent::SessionFailed { message: message.clone(), resume_rejected: *resume_rejected });
                    return Flow::Exit;
                }
                Step::Subagent { name, steps } => {
                    let item = self.start(parent, ItemKind::Subagent { name: name.clone() });
                    let flow = self.steps(steps, &Some(item.clone()));
                    self.finish_item(&item, ItemStatus::Completed, None);
                    flow
                }
                Step::Request { request, stop_on_decline } => self.request(request, *stop_on_decline),
                Step::Hold => self.wait(|c| matches!(c, Control::Release | Control::Steer)),
                Step::Fail { message } => return self.fail(message),
                Step::Finish { input_tokens, output_tokens, cost_usd, context_used, context_size } => {
                    self.emit(ProviderEvent::RunCompleted { run: self.run.clone(), usage: Usage { input_tokens: *input_tokens, output_tokens: *output_tokens, cost_usd: *cost_usd, context_used: *context_used, context_size: *context_size } });
                    return Flow::Stop;
                }
            };
            if !matches!(flow, Flow::Go) {
                return flow;
            }
        }
        Flow::Go
    }

    /// Blocks until `done` accepts a control message; an interrupt stops, a shutdown exits.
    fn wait(&mut self, mut done: impl FnMut(&Control) -> bool) -> Flow {
        loop {
            match self.rx.recv_timeout(WAIT) {
                Ok(Control::Interrupt) => return Flow::Stop,
                Ok(Control::Shutdown) => return Flow::Exit,
                Ok(c) if done(&c) => return Flow::Go,
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => return self.fail("The fake provider waited 20 seconds for the test and gave up."),
                Err(RecvTimeoutError::Disconnected) => return Flow::Exit,
            }
        }
    }

    fn request(&mut self, request: &RuntimeRequestKind, stop_on_decline: bool) -> Flow {
        self.requests += 1;
        let id = format!("{}-r{}", self.run, self.requests);
        self.emit(ProviderEvent::RequestOpened { run: self.run.clone(), request_id: id.clone(), request: request.clone() });
        let mut answer = None;
        let flow = self.wait(|c| match c {
            Control::Respond(rid, response) if *rid == id => {
                answer = Some(response.clone());
                true
            }
            _ => false,
        });
        if !matches!(flow, Flow::Go) {
            return flow;
        }
        let declined = matches!(answer, Some(RequestResponse::Decision { decision: Decision::Decline | Decision::Cancel }));
        if declined && stop_on_decline {
            self.emit(ProviderEvent::RunCompleted { run: self.run.clone(), usage: Usage::default() });
            return Flow::Stop;
        }
        Flow::Go
    }
}

fn worker(provider: FakeProvider, cwd: String, rx: Receiver<Control>, tx: Sender<ProviderEvent>) {
    while let Ok(msg) = rx.recv() {
        match msg {
            Control::Turn(run, _text) => {
                let script = provider.script_for_next_turn();
                let mut turn = Turn { cwd: cwd.clone(), run: run.clone(), rx: &rx, tx: &tx, items: 0, requests: 0 };
                match turn.steps(&script, &None) {
                    Flow::Go => turn.emit(ProviderEvent::RunCompleted { run, usage: Usage::default() }),
                    Flow::Stop => {}
                    Flow::Exit => return,
                }
            }
            Control::Shutdown => return,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> SessionContext {
        SessionContext { thread: "t".into(), cwd: "/tmp".into(), model: None, effort: None, mode: RuntimeMode::ApprovalRequired, mcp_servers: vec![], resume_session_id: None }
    }

    fn drain_until_end(h: &SessionHandle) -> Vec<ProviderEvent> {
        let mut out = vec![];
        loop {
            let e = h.events.recv_timeout(Duration::from_secs(5)).expect("event");
            let end = matches!(e, ProviderEvent::RunCompleted { .. } | ProviderEvent::RunFailed { .. });
            out.push(e);
            if end {
                return out;
            }
        }
    }

    #[test]
    fn scenario_parses_and_a_turn_streams_then_completes() {
        let f = FakeProvider::from_json(r#"{"turns":[[{"step":"text","chunks":["a","b"]},{"step":"finish","input_tokens":3,"output_tokens":4}]]}"#).unwrap();
        let mut h = f.start(ctx()).unwrap();
        h.session.send_turn(&"run-1".into(), "hi").unwrap();
        let events = drain_until_end(&h);
        assert!(matches!(events[0], ProviderEvent::SessionStarted { .. }));
        assert!(matches!(events.last(), Some(ProviderEvent::RunCompleted { usage: Usage { input_tokens: 3, output_tokens: 4, .. }, .. })));
        assert_eq!(events.iter().filter(|e| matches!(e, ProviderEvent::ItemDelta { .. })).count(), 2);
        h.session.shutdown();
        assert_eq!(f.record().shutdowns, 1);
    }

    #[test]
    fn interrupt_ends_a_hold_without_more_events() {
        let f = FakeProvider::from_json(r#"{"turns":[[{"step":"hold"},{"step":"text","chunks":["late"]}]]}"#).unwrap();
        let mut h = f.start(ctx()).unwrap();
        h.session.send_turn(&"run-1".into(), "hi").unwrap();
        h.session.interrupt();
        h.session.shutdown();
        let rest: Vec<_> = h.events.try_iter().collect();
        assert_eq!(rest.len(), 1, "only SessionStarted: {rest:?}");
    }

    #[test]
    fn bad_json_is_a_plain_error() {
        assert!(FakeProvider::from_json("{").is_err());
    }
}
