//! The orchestrator owns the store and the live sessions. A command comes in through
//! [`Orchestrator::dispatch`], the pure decider turns it into events, the events are stored and
//! projected, and then the side effects follow (start a turn, steer, interrupt, answer a
//! request, take a checkpoint). Provider events take the same path back in: they become stored
//! events, answered by the thread's runtime mode where it allows, and the queue drains when a
//! run completes.
//!
//! One mutex guards all threads. Session methods return quickly by contract, so they are
//! called with it held. The checkpoint's git work (once per run start) is not: it runs on its
//! own short thread, and the turn goes to the session when it is done. A rollback's restore
//! still runs under the lock (rare, and it must not race the files it restores).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::checkpoint::Checkpoints;
use super::decide::{decide, handle_provider, interrupted_by_restart, provider_name, RunEnd};
use super::model::*;
use super::project::{apply_stored, replay};
use super::session::*;
use super::store::{LogWriter, Store};

/// How the action-bus MCP relay is started for a thread: `<binary> --socket <socket> --thread <id>`.
#[derive(Clone, Debug)]
pub struct McpBridge {
    pub binary: PathBuf,
    pub socket: PathBuf,
}

#[derive(Clone, Debug)]
pub struct Options {
    /// Studio's data folder; threads are kept in `threads/` inside it.
    pub data_dir: PathBuf,
    /// The action bus as an MCP server for every session (`studio-mcp`).
    pub mcp_bridge: Option<McpBridge>,
    /// Further MCP servers for every session.
    pub extra_mcp_servers: Vec<McpServerConfig>,
    /// Take a git checkpoint at each run start (only in a git repository).
    pub checkpoints: bool,
}

impl Options {
    pub fn new(data_dir: impl Into<PathBuf>) -> Options {
        Options { data_dir: data_dir.into(), mcp_bridge: None, extra_mcp_servers: Vec::new(), checkpoints: true }
    }
}

/// A thread's current state with the events since a point the caller already had.
pub struct ThreadSubscription {
    /// The whole projection, when the caller had nothing (or was ahead of the log).
    pub snapshot: Option<ThreadProjection>,
    /// Stored events after the caller's sequence, in order.
    pub replay: Vec<Stored>,
    /// Events from now on. Closes when the thread is deleted or the orchestrator is dropped.
    pub live: Receiver<Stored>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ShellChange {
    Upsert(ThreadSummary),
    Removed(ThreadId),
    /// A provider reported a different model list: `Threads::providers()` reads differently now.
    ProvidersChanged,
}

/// The models a provider reported (kept in memory and in a small cache file in the data folder).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProviderModels {
    pub models: Vec<ModelOption>,
    #[serde(default)]
    pub current: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShellEvent {
    pub seq: u64,
    pub change: ShellChange,
}

pub struct ShellSubscription {
    /// The whole list, when the caller had nothing or its sequence is older than this process remembers.
    pub snapshot: Option<Vec<ThreadSummary>>,
    pub shell_seq: u64,
    pub replay: Vec<ShellEvent>,
    pub live: Receiver<ShellEvent>,
}

struct Live {
    gen: u64,
    session: Box<dyn ProviderSession>,
    /// The provider has reported its session (a failure after that is not "could not start").
    started: bool,
}

struct Thread {
    proj: ThreadProjection,
    /// Every stored event (kept in memory so a subscriber can be caught up; threads are small).
    log: Vec<Stored>,
    writer: LogWriter,
    session: Option<Live>,
    subs: Vec<Sender<Stored>>,
    commands: HashMap<CommandId, Sequence>,
}

#[derive(Default)]
struct Shell {
    seq: u64,
    /// Events up to and including this sequence are not in `log` (they happened before this process).
    base: u64,
    log: VecDeque<ShellEvent>,
    subs: Vec<Sender<ShellEvent>>,
    rows: HashMap<ThreadId, ThreadSummary>,
}

#[derive(Default)]
struct State {
    threads: HashMap<ThreadId, Thread>,
    shell: Shell,
    next_gen: u64,
    /// By provider id.
    models: std::collections::BTreeMap<String, ProviderModels>,
}

struct Inner {
    store: Store,
    opts: Options,
    factories: HashMap<String, Factory>,
    ckpt: Checkpoints,
    state: Mutex<State>,
    closed: AtomicBool,
}

pub struct Orchestrator {
    inner: Arc<Inner>,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn run_number(run: &str) -> u32 {
    run.rsplit('-').next().and_then(|n| n.parse().ok()).unwrap_or(0)
}

fn valid_thread_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn storage(e: impl std::fmt::Display) -> Refusal {
    Refusal::new(format!("Could not save the thread: {e}"))
}

impl Orchestrator {
    /// Opens the data folder: every thread is rebuilt from its log. A thread that was in the
    /// middle of a run gets an "interrupted by restart" item and is idle again; it keeps its
    /// provider session id, so the next message resumes the conversation.
    pub fn open(opts: Options, factories: Vec<(String, Factory)>) -> Result<Orchestrator, Refusal> {
        let store = Store::open(&opts.data_dir).map_err(storage)?;
        let inner = Arc::new(Inner { store, opts, factories: factories.into_iter().collect(), ckpt: Checkpoints::default(), state: Mutex::new(State::default()), closed: AtomicBool::new(false) });
        {
            let mut st = lock(&inner.state);
            st.shell.seq = inner.store.read_shell_seq();
            st.shell.base = st.shell.seq;
            st.models = inner.store.read_models();
            for id in inner.store.thread_ids() {
                let log = inner.store.load(&id).map_err(storage)?;
                let proj = replay(&id, &log.events);
                if !proj.exists || proj.deleted {
                    inner.store.delete(&id);
                    continue;
                }
                let next = log.events.last().map(|s| s.seq + 1).unwrap_or(1);
                let mut commands = HashMap::new();
                for s in &log.events {
                    if let Some(c) = &s.cmd {
                        commands.insert(c.clone(), s.seq);
                    }
                }
                let writer = inner.store.writer(&id, next).map_err(storage)?;
                st.shell.rows.insert(id.clone(), proj.summary());
                st.threads.insert(id.clone(), Thread { proj, log: log.events, writer, session: None, subs: Vec::new(), commands });
                let recovery = interrupted_by_restart(&st.threads[&id].proj);
                if !recovery.is_empty() {
                    inner.commit(&mut st, &id, recovery, None)?;
                }
            }
            inner.write_index(&st.shell);
        }
        Ok(Orchestrator { inner })
    }

    /// Carries out a command. Sending the same command id again returns what the first send
    /// returned and stores nothing.
    pub fn dispatch(&self, env: Envelope) -> Result<Sequence, Refusal> {
        let mut st = lock(&self.inner.state);
        self.inner.dispatch_locked(&mut st, env)
    }

    pub fn projection(&self, thread: &str) -> Option<ThreadProjection> {
        lock(&self.inner.state).threads.get(thread).map(|t| t.proj.clone())
    }

    /// The thread list, most recently changed first.
    pub fn list_threads(&self) -> Vec<ThreadSummary> {
        let st = lock(&self.inner.state);
        let mut rows: Vec<ThreadSummary> = st.shell.rows.values().cloned().collect();
        rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
        rows
    }

    /// The unified diff of what run `run` changed: from the files at its start (its checkpoint)
    /// to the start of the next run, or to the files as they are now when it is the last one.
    /// Empty when the run has no checkpoint (checkpoints are off, or the folder is no
    /// repository). Git runs without the global lock.
    pub fn turn_diff(&self, thread: &str, run: &str) -> Result<String, Refusal> {
        let (cwd, from, to) = {
            let st = lock(&self.inner.state);
            let t = st.threads.get(thread).ok_or_else(|| Refusal::new("This thread does not exist."))?;
            if !t.proj.runs.iter().any(|r| r.id == run) {
                return Err(Refusal::new("This thread has no such run."));
            }
            let p = &t.proj;
            let Some(mine) = p.checkpoints.iter().find(|c| c.run == run) else { return Ok(String::new()) };
            let next = p.checkpoints.iter().filter(|c| c.number > mine.number).min_by_key(|c| c.number);
            (p.cwd.clone(), mine.git_ref.clone(), next.map(|c| c.git_ref.clone()))
        };
        self.inner.ckpt.diff(Path::new(&cwd), &from, to.as_deref()).map_err(|e| Refusal::new(format!("Could not read the changes: {e}")))
    }

    /// The stored events of a thread after `after` (0 for all).
    pub fn events_after(&self, thread: &str, after: Sequence) -> Vec<Stored> {
        lock(&self.inner.state).threads.get(thread).map(|t| t.log.iter().filter(|s| s.seq > after).cloned().collect()).unwrap_or_default()
    }

    /// With `after: None` the caller gets the projection; with a sequence it gets exactly the
    /// events after it (or the projection, if it is ahead of the log).
    pub fn subscribe_thread(&self, thread: &str, after: Option<Sequence>) -> Result<ThreadSubscription, Refusal> {
        let mut st = lock(&self.inner.state);
        let t = st.threads.get_mut(thread).ok_or_else(|| Refusal::new("This thread does not exist."))?;
        let (tx, rx) = mpsc::channel();
        t.subs.push(tx);
        Ok(match after {
            Some(n) if n <= t.proj.last_seq => ThreadSubscription { snapshot: None, replay: t.log.iter().filter(|s| s.seq > n).cloned().collect(), live: rx },
            _ => ThreadSubscription { snapshot: Some(t.proj.clone()), replay: Vec::new(), live: rx },
        })
    }

    /// The thread list as a snapshot plus changes. `after` is the last `ShellEvent::seq` the caller saw.
    pub fn subscribe_shell(&self, after: Option<u64>) -> ShellSubscription {
        let mut st = lock(&self.inner.state);
        let (tx, rx) = mpsc::channel();
        st.shell.subs.push(tx);
        let shell_seq = st.shell.seq;
        match after {
            Some(n) if n >= st.shell.base && n <= shell_seq => ShellSubscription { snapshot: None, shell_seq, replay: st.shell.log.iter().filter(|e| e.seq > n).cloned().collect(), live: rx },
            _ => {
                let mut rows: Vec<ThreadSummary> = st.shell.rows.values().cloned().collect();
                rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
                ShellSubscription { snapshot: Some(rows), shell_seq, replay: Vec::new(), live: rx }
            }
        }
    }

    /// Polls until `done` holds for the thread or `timeout` passes (for tests and scripts).
    pub fn wait_for(&self, thread: &str, timeout: Duration, done: impl Fn(&ThreadProjection) -> bool) -> Option<ThreadProjection> {
        let end = Instant::now() + timeout;
        loop {
            if let Some(p) = self.projection(thread) {
                if done(&p) {
                    return Some(p);
                }
            }
            if Instant::now() >= end {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The models a provider reported (this run of the app or an earlier one), if it ever did.
    pub fn provider_models(&self, provider: &str) -> Option<ProviderModels> {
        lock(&self.inner.state).models.get(provider).cloned()
    }

    pub fn data_dir(&self) -> &Path {
        &self.inner.opts.data_dir
    }
}

impl Drop for Orchestrator {
    fn drop(&mut self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        let mut st = lock(&self.inner.state);
        let sessions: Vec<Live> = st.threads.values_mut().filter_map(|t| t.session.take()).collect();
        st.shell.subs.clear();
        for t in st.threads.values_mut() {
            t.subs.clear();
        }
        drop(st);
        for mut live in sessions {
            live.session.shutdown();
        }
    }
}

impl Inner {
    fn dispatch_locked(self: &Arc<Self>, st: &mut State, env: Envelope) -> Result<Sequence, Refusal> {
        if let Some(seq) = st.threads.get(&env.thread).and_then(|t| t.commands.get(&env.id)) {
            return Ok(*seq);
        }
        if env.id.is_empty() {
            return Err(Refusal::new("A command needs an id."));
        }
        let create = matches!(env.command, Command::CreateThread { .. });
        let events = if create {
            if !valid_thread_id(&env.thread) {
                return Err(Refusal::new("A thread id may use letters, digits, '-' and '_' only."));
            }
            if st.threads.contains_key(&env.thread) {
                return Err(Refusal::new("This thread already exists."));
            }
            if let Command::CreateThread { provider, .. } = &env.command {
                if !self.factories.contains_key(provider) {
                    return Err(Refusal::new(format!("No agent called \"{provider}\" is set up.")));
                }
            }
            decide(&ThreadProjection::new(&env.thread), env.command.clone())?
        } else {
            let t = st.threads.get(&env.thread).ok_or_else(|| Refusal::new("This thread does not exist."))?;
            decide(&t.proj, env.command.clone())?
        };
        if create {
            let writer = self.store.writer(&env.thread, 1).map_err(storage)?;
            st.threads.insert(env.thread.clone(), Thread { proj: ThreadProjection::new(&env.thread), log: Vec::new(), writer, session: None, subs: Vec::new(), commands: HashMap::new() });
        }
        if events.is_empty() {
            return Ok(st.threads[&env.thread].proj.last_seq);
        }
        if let Command::RollBack { checkpoint } = &env.command {
            // Files first: if they cannot be put back, nothing is recorded.
            let p = &st.threads[&env.thread].proj;
            let reference = p.checkpoints.iter().find(|c| c.number == *checkpoint).map(|c| c.git_ref.clone()).unwrap_or_default();
            self.ckpt.restore(Path::new(&p.cwd), &reference).map_err(|e| Refusal::new(format!("Could not restore the files: {e}")))?;
        }
        let seq = self.commit(st, &env.thread, events.clone(), Some(&env.id))?;
        self.after_commit(st, &env, &events)?;
        Ok(seq)
    }

    /// Stores events, projects them and tells the subscribers. Returns the last sequence.
    fn commit(&self, st: &mut State, thread: &str, events: Vec<Event>, cmd: Option<&str>) -> Result<Sequence, Refusal> {
        let t = st.threads.get_mut(thread).ok_or_else(|| Refusal::new("This thread does not exist."))?;
        let mut last = t.proj.last_seq;
        for event in events {
            let stored = t.writer.append(event, now_ms(), cmd.map(str::to_string)).map_err(storage)?;
            apply_stored(&mut t.proj, &stored);
            last = stored.seq;
            t.subs.retain(|s| s.send(stored.clone()).is_ok());
            t.log.push(stored);
        }
        if let Some(c) = cmd {
            t.commands.insert(c.to_string(), last);
        }
        let summary = t.proj.summary();
        let deleted = t.proj.deleted;
        if deleted {
            if let Some(mut live) = t.session.take() {
                live.session.shutdown();
            }
            let cwd = t.proj.cwd.clone();
            st.threads.remove(thread);
            self.ckpt.drop_refs(Path::new(&cwd), thread, 0);
            self.store.delete(thread);
            self.shell_remove(&mut st.shell, thread);
        } else {
            self.shell_upsert(&mut st.shell, summary);
        }
        Ok(last)
    }

    fn shell_upsert(&self, shell: &mut Shell, row: ThreadSummary) {
        // A row that differs only in its time does not make news.
        if shell.rows.get(&row.id).is_some_and(|old| ThreadSummary { updated_at: row.updated_at, ..old.clone() } == row) {
            return;
        }
        shell.rows.insert(row.id.clone(), row.clone());
        self.shell_push(shell, ShellChange::Upsert(row));
    }

    fn shell_remove(&self, shell: &mut Shell, id: &str) {
        if shell.rows.remove(id).is_some() {
            self.shell_push(shell, ShellChange::Removed(id.to_string()));
        }
    }

    fn shell_push(&self, shell: &mut Shell, change: ShellChange) {
        shell.seq += 1;
        let event = ShellEvent { seq: shell.seq, change };
        shell.subs.retain(|s| s.send(event.clone()).is_ok());
        shell.log.push_back(event);
        while shell.log.len() > 1000 {
            if let Some(old) = shell.log.pop_front() {
                shell.base = old.seq;
            }
        }
        self.write_index(shell);
    }

    fn write_index(&self, shell: &Shell) {
        let mut rows: Vec<ThreadSummary> = shell.rows.values().cloned().collect();
        rows.sort_by(|a, b| a.id.cmp(&b.id));
        // The index is a cache of the logs: failing to write it loses nothing.
        let _ = self.store.write_index(shell.seq, &rows);
    }

    fn mcp_servers(&self, thread: &str) -> Vec<McpServerConfig> {
        let mut servers = Vec::new();
        if let Some(b) = &self.opts.mcp_bridge {
            let (command, args) = crate::assistant::mcp::server_command(&b.binary, &b.socket, thread);
            servers.push(McpServerConfig { name: "studio".into(), command, args, env: Default::default() });
        }
        servers.extend(self.opts.extra_mcp_servers.iter().cloned());
        servers
    }

    /// Makes sure the thread has a live session. Err is the words for a failed run.
    fn ensure_session(self: &Arc<Self>, st: &mut State, thread: &str) -> Result<(), String> {
        let t = st.threads.get(thread).ok_or("This thread does not exist.")?;
        if t.session.is_some() {
            return Ok(());
        }
        let p = &t.proj;
        let factory = self.factories.get(&p.provider).ok_or_else(|| format!("No agent called \"{}\" is set up.", p.provider))?.clone();
        let ctx = SessionContext { thread: thread.to_string(), cwd: p.cwd.clone(), model: p.model.clone(), effort: p.effort.clone(), mode: p.mode, mcp_servers: self.mcp_servers(thread), resume_session_id: p.provider_session_id.clone() };
        let handle = factory.start(ctx).map_err(|e| format!("{} could not start: {e}", provider_name(&p.provider)))?;
        st.next_gen += 1;
        let gen = st.next_gen;
        if let Some(t) = st.threads.get_mut(thread) {
            t.session = Some(Live { gen, session: handle.session, started: false });
        }
        self.spawn_pump(thread.to_string(), gen, handle.events);
        Ok(())
    }

    fn spawn_pump(self: &Arc<Self>, thread: String, gen: u64, rx: Receiver<ProviderEvent>) {
        let inner = self.clone();
        let spawned = std::thread::Builder::new().name("studio-thread-pump".into()).spawn(move || {
            while let Ok(ev) = rx.recv() {
                if inner.closed.load(Ordering::SeqCst) {
                    return;
                }
                inner.on_provider(&thread, gen, ev);
            }
            inner.on_session_closed(&thread, gen);
        });
        drop(spawned);
    }

    fn on_provider(self: &Arc<Self>, thread: &str, gen: u64, ev: ProviderEvent) {
        // Declared first so a dropped session shuts down after the lock is released.
        let mut dead: Option<Live> = None;
        let mut st = lock(&self.state);
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let Some(t) = st.threads.get_mut(thread) else { return };
        let Some(live) = t.session.as_mut().filter(|s| s.gen == gen) else { return };
        let started = live.started;
        if matches!(ev, ProviderEvent::SessionStarted { .. }) {
            live.started = true;
        }
        let provider = t.proj.provider.clone();
        let reported = match &ev {
            ProviderEvent::SessionInfo { models, current_model, .. } if models.is_some() || current_model.is_some() => Some((models.clone(), current_model.clone())),
            _ => None,
        };
        let handled = handle_provider(&t.proj, ev, started);
        if handled.drop_session {
            dead = t.session.take();
        }
        let run = t.proj.active_run().map(|r| r.id.clone());
        if let Some((models, current)) = reported {
            self.remember_models(&mut st, &provider, models, current);
        }
        if handled.events.is_empty() {
            return;
        }
        if self.commit(&mut st, thread, handled.events, None).is_err() {
            return;
        }
        if let Some((id, response)) = handled.auto_response {
            if let Some(live) = st.threads.get_mut(thread).and_then(|t| t.session.as_mut()) {
                live.session.respond(&id, &response);
            }
        }
        if let (Some(RunEnd::Completed), Some(run)) = (handled.ended, run) {
            // The next queued message starts by itself.
            let _ = self.dispatch_locked(&mut st, Envelope::new(format!("next-{run}"), thread, Command::RunNext));
        }
        drop(dead);
    }

    /// Keeps what a provider reported about its models (a part that is missing leaves the old one),
    /// and tells the list's subscribers when it changed.
    fn remember_models(&self, st: &mut State, provider: &str, models: Option<Vec<ModelOption>>, current: Option<String>) {
        let old = st.models.get(provider).cloned().unwrap_or_default();
        let new = ProviderModels { models: models.filter(|m| !m.is_empty()).unwrap_or(old.models.clone()), current: current.or(old.current.clone()) };
        if new == old {
            return;
        }
        st.models.insert(provider.to_string(), new);
        // A cache of what the agents said: failing to write it loses nothing.
        let _ = self.store.write_models(&st.models);
        self.shell_push(&mut st.shell, ShellChange::ProvidersChanged);
    }

    fn on_session_closed(self: &Arc<Self>, thread: &str, gen: u64) {
        let mut st = lock(&self.state);
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let Some(t) = st.threads.get_mut(thread) else { return };
        if t.session.as_ref().map(|s| s.gen) != Some(gen) {
            return;
        }
        t.session = None;
        if let Some(run) = t.proj.active_run().map(|r| r.id.clone()) {
            let _ = self.commit(&mut st, thread, vec![Event::RunFailed { run, message: "The agent's session ended unexpectedly.".into() }], None);
        }
    }

    fn end_session(&self, st: &mut State, thread: &str) {
        if let Some(mut live) = st.threads.get_mut(thread).and_then(|t| t.session.take()) {
            live.session.shutdown();
        }
    }

    fn after_commit(self: &Arc<Self>, st: &mut State, env: &Envelope, events: &[Event]) -> Result<(), Refusal> {
        let thread = env.thread.as_str();
        fn live<'a>(st: &'a mut State, thread: &str) -> Option<&'a mut Live> {
            st.threads.get_mut(thread).and_then(|t| t.session.as_mut())
        }
        match &env.command {
            Command::SendMessage { .. } | Command::Steer { .. } | Command::QueueMessage { .. } | Command::RunNext => {
                for e in events {
                    if let Event::UserMessage { run, text, steer, .. } = e {
                        if *steer {
                            // `steer` returns at once; a refusal that comes later arrives as a notice event.
                            let failed = live(st, thread).map(|l| l.session.steer(text)).unwrap_or_else(|| Err("The agent is not running.".to_string())).err();
                            if let Some(why) = failed {
                                let item = format!("notice-{}", st.threads[thread].proj.last_seq + 1);
                                self.commit(st, thread, vec![Event::ItemStarted { run: run.clone(), item, parent: None, kind: ItemKind::Notice { text: format!("The agent did not take the message you added: {why}") } }], None)?;
                            }
                        } else {
                            self.begin_turn(st, thread, run, text)?;
                        }
                    }
                }
            }
            Command::InterruptRun => {
                if let Some(l) = live(st, thread) {
                    l.session.interrupt();
                }
            }
            Command::RespondToRequest { request_id, response } => {
                if let Some(l) = live(st, thread) {
                    l.session.respond(request_id, response);
                }
            }
            Command::SetModel { .. } | Command::SetEffort { .. } => {
                let (model, effort) = {
                    let p = &st.threads[thread].proj;
                    (p.model.clone(), p.effort.clone())
                };
                if let Some(l) = live(st, thread) {
                    l.session.set_model(model.as_deref(), effort.as_deref());
                }
            }
            Command::SetRuntimeMode { mode } => {
                if let Some(l) = live(st, thread) {
                    l.session.set_mode(*mode);
                }
            }
            Command::Archive { archived: true } => self.end_session(st, thread),
            Command::Delete => {
                // `commit` already removed the thread; the session and the checkpoint refs go with it.
            }
            Command::RollBack { checkpoint } => {
                let cwd = st.threads[thread].proj.cwd.clone();
                self.ckpt.drop_refs(Path::new(&cwd), thread, *checkpoint);
            }
            _ => {}
        }
        Ok(())
    }

    /// Starts a turn: session, checkpoint, then the message. A session that cannot start or
    /// take the message fails the run (the next message tries again). The checkpoint's git
    /// work runs on its own thread so the global lock is not held for it; the message goes to
    /// the session when it is done (unless the run was stopped meanwhile).
    fn begin_turn(self: &Arc<Self>, st: &mut State, thread: &str, run: &str, text: &str) -> Result<(), Refusal> {
        if let Err(message) = self.ensure_session(st, thread) {
            self.commit(st, thread, vec![Event::RunFailed { run: run.to_string(), message }], None)?;
            return Ok(());
        }
        if self.opts.checkpoints {
            let cwd = st.threads[thread].proj.cwd.clone();
            let (inner, thread_id, run_id, text) = (self.clone(), thread.to_string(), run.to_string(), text.to_string());
            let number = run_number(run);
            let spawned = std::thread::Builder::new().name("studio-checkpoint".into()).spawn(move || {
                let made = inner.ckpt.create(Path::new(&cwd), &thread_id, number).ok().flatten();
                let mut st = lock(&inner.state);
                if inner.closed.load(Ordering::SeqCst) {
                    return;
                }
                inner.continue_turn(&mut st, &thread_id, &run_id, &text, number, made, &cwd);
            });
            if spawned.is_ok() {
                return Ok(());
            }
        }
        self.send_turn_locked(st, thread, run, text)
    }

    /// The checkpoint is made (or there is none): record it and hand the message over.
    #[allow(clippy::too_many_arguments)]
    fn continue_turn(self: &Arc<Self>, st: &mut State, thread: &str, run: &str, text: &str, number: u32, made: Option<String>, cwd: &str) {
        let Some(t) = st.threads.get(thread) else {
            // The thread was deleted while git ran: the ref goes too.
            if made.is_some() {
                self.ckpt.drop_refs(Path::new(cwd), thread, 0);
            }
            return;
        };
        let run_exists = t.proj.runs.iter().any(|r| r.id == run);
        let still_running = t.proj.active_run().is_some_and(|r| r.id == run) && t.session.is_some();
        if let Some(git_ref) = made {
            if run_exists {
                let _ = self.commit(st, thread, vec![Event::CheckpointRecorded { run: run.to_string(), number, git_ref }], None);
            } else {
                self.ckpt.drop_refs(Path::new(cwd), thread, number);
            }
        }
        if still_running {
            let _ = self.send_turn_locked(st, thread, run, text);
        }
    }

    fn send_turn_locked(self: &Arc<Self>, st: &mut State, thread: &str, run: &str, text: &str) -> Result<(), Refusal> {
        let sent = st.threads.get_mut(thread).and_then(|t| t.session.as_mut()).map(|l| l.session.send_turn(&run.to_string(), text));
        if let Some(Err(e)) = sent {
            self.end_session(st, thread);
            self.commit(st, thread, vec![Event::RunFailed { run: run.to_string(), message: format!("{} did not take the message: {e}", provider_name(&st.threads[thread].proj.provider)) }], None)?;
        }
        Ok(())
    }
}
