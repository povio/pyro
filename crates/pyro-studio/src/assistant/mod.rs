//! Phase 4, "Assistant and AI variants": Cmd K asks Claude Code or Codex (the user's own
//! installed CLI, on their own account) to work in a workspace, as one thread per
//! conversation, or as variants (child workspaces, one agent each).
//!
//! - [`actions`]: the action bus. Every `Workspaces` button, and the UI-bound actions (select,
//!   edit intents, undo, ...), are named commands with JSON schemas, logged with their actor.
//! - [`mcp`] and `src/bin/studio-mcp.rs`: the bus as an MCP server for the agent CLIs.
//! - [`provider`], [`claude_code`], [`codex`]: running the CLIs.
//! - [`thread`]: threads, their persistence and the events they stream.
//!
//! [`AssistantCore`] ties them to a `workspace::Manager`; `assistant_ffi::Assistant` is its
//! UniFFI face.

pub mod actions;
pub mod claude_code;
pub mod codex;
pub mod mcp;
pub mod provider;
pub mod thread;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use actions::{register_host_actions, ActionBus, ActionError, ActionHost, ActionInfo, ActionLogEntry, Actor, Approval, BusEvent};
use provider::{McpConfig, McpServerEntry, Provider, RunEnd, RunSpec, StopToken};
use thread::{apply_event, render_prompt, AskContext, MessageRole, PermissionMode, ProviderKind, ThreadEvent, ThreadInfo, ThreadMessage, ThreadStatus, ThreadStore, VariantRun};

use crate::workspace::{Manager, UpdateResult, WorkspaceError};

/// Why an assistant call did not happen. `message` is a sentence to show.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Error))]
pub enum AssistantError {
    /// No such thread, workspace or approval.
    NotFound { message: String },
    /// The request makes no sense as given.
    Invalid { message: String },
    /// The thread is already working: wait for it, or stop it.
    Busy { message: String },
    /// The provider's program is not installed (or not found).
    ProviderUnavailable { message: String },
    /// The workspace is base: edits go through a branch first (`start_work`, or a variant).
    BaseIsReadOnly { message: String },
    /// A workspace operation failed; `code` is the `WorkspaceError` variant's name.
    Workspace { code: String, message: String },
    /// Studio could not read or write its own files.
    Storage { message: String },
}

impl AssistantError {
    pub fn message(&self) -> &str {
        match self {
            AssistantError::NotFound { message }
            | AssistantError::Invalid { message }
            | AssistantError::Busy { message }
            | AssistantError::ProviderUnavailable { message }
            | AssistantError::BaseIsReadOnly { message }
            | AssistantError::Workspace { message, .. }
            | AssistantError::Storage { message } => message,
        }
    }
}

impl std::fmt::Display for AssistantError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for AssistantError {}

impl From<WorkspaceError> for AssistantError {
    fn from(e: WorkspaceError) -> Self {
        match ActionError::from(e) {
            ActionError::Failed { code, message } => AssistantError::Workspace { code, message },
            other => AssistantError::Invalid { message: other.message().to_string() },
        }
    }
}

impl From<ActionError> for AssistantError {
    fn from(e: ActionError) -> Self {
        match e {
            ActionError::Unknown { message } => AssistantError::NotFound { message },
            ActionError::Failed { code, message } => AssistantError::Workspace { code, message },
            other => AssistantError::Invalid { message: other.message().to_string() },
        }
    }
}

/// Told about everything that happens without being asked. Called on background threads of the
/// core: hop to the main thread before touching views, and do not call back into the assistant
/// from inside a callback.
#[cfg_attr(target_os = "macos", uniffi::export(with_foreign))]
pub trait AssistantListener: Send + Sync {
    /// A thread's status, session or messages changed in a way worth redrawing its row (not
    /// for every text delta: use `thread_event` for the live stream).
    fn thread_changed(&self, thread: ThreadInfo);
    /// Live stream of a running thread: text deltas, tool calls and results, file edits,
    /// approvals, done.
    fn thread_event(&self, thread: String, event: ThreadEvent);
    /// An action was performed, failed, or is waiting (by the user or by an agent).
    fn action_logged(&self, entry: ActionLogEntry);
    /// An agent called an action that needs the person: answer with `approve` or `deny`.
    fn approval_needed(&self, approval: Approval);
    fn approval_resolved(&self, approval_id: String, approved: bool);
}

/// Where things are and how the CLIs are found. `Default` is the real app.
#[derive(Clone, Debug, Default)]
pub struct AssistantOptions {
    /// Default: the workspace manager's data dir.
    pub data_dir: Option<PathBuf>,
    /// The `claude` program; None finds it.
    pub claude: Option<PathBuf>,
    pub codex: Option<PathBuf>,
    /// The `studio-mcp` program the agents are configured with. Default: next to this
    /// executable, else on the PATH.
    pub mcp_binary: Option<PathBuf>,
    /// The Unix socket the app serves MCP on. Default: under the data dir.
    pub socket: Option<PathBuf>,
    /// Give the agent only Studio's MCP server, not the user's own (faster, and deterministic
    /// for tests).
    pub strict_mcp: bool,
}

pub struct AssistantCore {
    manager: Arc<Manager>,
    bus: Arc<ActionBus>,
    threads: ThreadStore,
    providers: Vec<Arc<dyn Provider>>,
    runs: Mutex<HashMap<String, Arc<StopToken>>>,
    listener: RwLock<Option<Arc<dyn AssistantListener>>>,
    data: PathBuf,
    mcp: Mutex<Option<mcp::McpServer>>,
    mcp_binary: PathBuf,
    socket: PathBuf,
    strict_mcp: bool,
    next: AtomicU64,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn short_title(text: &str) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut t: String = one.chars().take(48).collect();
    if one.chars().count() > 48 {
        t.push('…');
    }
    if t.is_empty() { "New thread".into() } else { t }
}

impl AssistantCore {
    pub fn new(manager: Arc<Manager>, host: Option<Arc<dyn ActionHost>>, options: AssistantOptions) -> Arc<AssistantCore> {
        let data = options.data_dir.unwrap_or_else(|| manager.data_dir().to_path_buf());
        let socket = options.socket.unwrap_or_else(|| mcp::socket_path_for(&data));
        let mcp_binary = options.mcp_binary.unwrap_or_else(|| std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("studio-mcp"))).filter(|p| p.is_file()).unwrap_or_else(|| PathBuf::from("studio-mcp")));
        let providers: Vec<Arc<dyn Provider>> = vec![Arc::new(claude_code::ClaudeCode::new(options.claude)), Arc::new(codex::Codex::new(options.codex))];
        Arc::new_cyclic(|me: &Weak<AssistantCore>| {
            let bus = Arc::new(ActionBus::with_workspaces(manager.clone(), host));
            let w = me.clone();
            bus.set_defaults(Some(Arc::new(move |thread| w.upgrade().and_then(|a| a.threads.get(thread)).map(|t| (t.project, t.workspace)))));
            let w = me.clone();
            bus.set_sink(Some(Arc::new(move |event| {
                if let Some(a) = w.upgrade() {
                    a.on_bus_event(event);
                }
            })));
            AssistantCore {
                manager,
                bus,
                threads: ThreadStore::load(&data.join("assistant").join("threads")),
                providers,
                runs: Mutex::new(HashMap::new()),
                listener: RwLock::new(None),
                data,
                mcp: Mutex::new(None),
                mcp_binary,
                socket,
                strict_mcp: options.strict_mcp,
                next: AtomicU64::new(1),
            }
        })
    }

    pub fn set_listener(&self, listener: Option<Arc<dyn AssistantListener>>) {
        *self.listener.write().unwrap_or_else(|e| e.into_inner()) = listener;
    }

    fn listener(&self) -> Option<Arc<dyn AssistantListener>> {
        self.listener.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The app that serves the UI-bound actions. None: those actions answer `HostUnavailable`.
    pub fn set_host(&self, host: Option<Arc<dyn ActionHost>>) {
        register_host_actions(&self.bus, host);
    }

    pub fn bus(&self) -> &Arc<ActionBus> {
        &self.bus
    }

    // ───────────────────────────── providers ─────────────────────────────

    /// Whether Claude Code and Codex are installed and signed in. Runs `--version` and
    /// `claude auth status`: takes a moment, call it off the main thread.
    pub fn detect_providers(&self) -> Vec<provider::ProviderStatus> {
        self.providers.iter().map(|p| p.detect()).collect()
    }

    fn provider(&self, kind: ProviderKind) -> Arc<dyn Provider> {
        self.providers.iter().find(|p| p.kind() == kind).cloned().expect("both providers are registered")
    }

    // ───────────────────────────── actions ─────────────────────────────

    pub fn list_actions(&self) -> Vec<ActionInfo> {
        self.bus.list()
    }

    pub fn perform(&self, name: &str, params_json: &str, actor: Actor) -> Result<String, ActionError> {
        self.bus.perform(name, params_json, actor)
    }

    pub fn action_log(&self, limit: usize) -> Vec<ActionLogEntry> {
        self.bus.log(limit)
    }

    pub fn pending_approvals(&self) -> Vec<Approval> {
        self.bus.pending_approvals()
    }

    pub fn approve(&self, approval_id: &str) -> Result<(), ActionError> {
        self.bus.approve(approval_id)
    }

    pub fn deny(&self, approval_id: &str) -> Result<(), ActionError> {
        self.bus.deny(approval_id)
    }

    fn on_bus_event(&self, event: BusEvent) {
        let listener = self.listener();
        match event {
            BusEvent::Logged(entry) => {
                if let Some(l) = listener {
                    l.action_logged(entry);
                }
            }
            BusEvent::ApprovalNeeded(approval) => {
                self.emit(&approval.thread, ThreadEvent::ApprovalNeeded { approval_id: approval.id.clone(), action: approval.action.clone(), params_json: approval.params_json.clone() });
                if let Some(l) = listener {
                    l.approval_needed(approval);
                }
            }
            BusEvent::ApprovalResolved { id, approved } => {
                // A thread whose waiting is over goes back to running.
                let waiting: Vec<String> = self.threads.list(None).into_iter().filter(|t| t.status == ThreadStatus::WaitingForApproval).map(|t| t.id).collect();
                let still: Vec<String> = self.bus.pending_approvals().into_iter().map(|a| a.thread).collect();
                for t in waiting.into_iter().filter(|t| !still.contains(t)) {
                    self.set_status(&t, ThreadStatus::Running);
                }
                if let Some(l) = listener {
                    l.approval_resolved(id, approved);
                }
            }
        }
    }

    // ───────────────────────────── threads ─────────────────────────────

    /// A new, empty thread for an agent working in `workspace`.
    pub fn create_thread(&self, project: &str, workspace: &str, provider: ProviderKind, title: Option<String>, permission: PermissionMode, model: Option<String>) -> Result<ThreadInfo, AssistantError> {
        self.create_thread_inner(project, workspace, provider, title, permission, model, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn create_thread_inner(&self, project: &str, workspace: &str, provider: ProviderKind, title: Option<String>, permission: PermissionMode, model: Option<String>, variant_of: Option<String>) -> Result<ThreadInfo, AssistantError> {
        self.manager.workspace(project.to_string(), workspace.to_string())?;
        let now = now_ms();
        let t = ThreadInfo {
            id: format!("th-{now}-{}", self.next.fetch_add(1, Ordering::SeqCst)),
            title: title.filter(|t| !t.trim().is_empty()).unwrap_or_default(),
            provider,
            project: project.into(),
            workspace: workspace.into(),
            status: ThreadStatus::Idle,
            permission,
            model: model.filter(|m| !m.trim().is_empty()),
            session_id: None,
            messages: Vec::new(),
            variant_of,
            error: None,
            cost_usd: 0.0,
            created_ms: now,
            updated_ms: now,
        };
        self.threads.insert(t.clone())?;
        self.changed(&t);
        Ok(t)
    }

    pub fn list_threads(&self, project: Option<String>) -> Vec<ThreadInfo> {
        self.threads.list(project.as_deref())
    }

    pub fn thread(&self, id: &str) -> Result<ThreadInfo, AssistantError> {
        self.threads.get(id).ok_or_else(|| AssistantError::NotFound { message: format!("There is no thread \"{id}\".") })
    }

    /// Stops a thread's run, if any, and forgets the thread.
    pub fn delete_thread(&self, id: &str) -> Result<(), AssistantError> {
        self.thread(id)?;
        self.stop(id);
        self.threads.remove(id);
        Ok(())
    }

    pub fn set_thread_options(&self, id: &str, permission: Option<PermissionMode>, model: Option<String>, title: Option<String>) -> Result<ThreadInfo, AssistantError> {
        let (_, t) = self.threads.update(id, true, |t| {
            if let Some(p) = permission {
                t.permission = p;
            }
            if let Some(m) = model {
                t.model = Some(m).filter(|m| !m.trim().is_empty());
            }
            if let Some(title) = title.filter(|t| !t.trim().is_empty()) {
                t.title = title;
            }
        }).ok_or_else(|| AssistantError::NotFound { message: format!("There is no thread \"{id}\".") })?;
        self.changed(&t);
        Ok(t)
    }

    fn changed(&self, t: &ThreadInfo) {
        if let Some(l) = self.listener() {
            l.thread_changed(t.clone());
        }
    }

    fn set_status(&self, id: &str, status: ThreadStatus) {
        if let Some((_, t)) = self.threads.update(id, true, |t| t.status = status) {
            self.changed(&t);
        }
    }

    /// Folds an event into the thread, tells the listener, and tells it the thread changed when
    /// the event was more than a text delta.
    fn emit(&self, id: &str, event: ThreadEvent) {
        let applied = self.threads.update(id, false, |t| apply_event(t, &event, now_ms()));
        if let Some(l) = self.listener() {
            l.thread_event(id.to_string(), event.clone());
        }
        if let Some((important, t)) = applied {
            if important {
                let _ = self.threads.update(id, true, |_| ());
                self.changed(&t);
            }
        }
    }

    // ───────────────────────────── asking ─────────────────────────────

    fn ensure_mcp(&self) -> Result<(), AssistantError> {
        let mut mcp = self.mcp.lock().unwrap_or_else(|e| e.into_inner());
        if mcp.is_none() {
            *mcp = Some(mcp::McpServer::start(&self.socket, self.bus.clone()).map_err(|e| AssistantError::Storage { message: format!("Could not open Studio's tool socket {}: {e}", self.socket.display()) })?);
        }
        Ok(())
    }

    /// Starts the tool socket if it is not open (as the first ask does) and says how a session
    /// reaches it: the `studio-mcp` program and the socket. For `crate::threads`.
    pub fn mcp_bridge(&self) -> Result<(PathBuf, PathBuf), AssistantError> {
        self.ensure_mcp()?;
        Ok((self.mcp_binary.clone(), self.socket.clone()))
    }

    fn mcp_config_for(&self, thread: &str) -> Result<(PathBuf, (String, Vec<String>)), AssistantError> {
        let command = mcp::server_command(&self.mcp_binary, &self.socket, thread);
        let cfg = McpConfig { servers: [("studio".to_string(), McpServerEntry { command: command.0.clone(), args: command.1.clone() })].into() };
        let dir = self.data.join("assistant").join("mcp");
        std::fs::create_dir_all(&dir).map_err(|e| AssistantError::Storage { message: format!("Could not create {}: {e}", dir.display()) })?;
        let path = dir.join(format!("{thread}.json"));
        std::fs::write(&path, serde_json::to_string_pretty(&cfg).unwrap_or_default()).map_err(|e| AssistantError::Storage { message: format!("Could not write {}: {e}", path.display()) })?;
        Ok((path, command))
    }

    /// Sends `text` to the thread's agent, with `context` (the selection, pending edits) in the
    /// prompt, and returns at once: the run streams through `AssistantListener`. The first ask
    /// starts the provider's session; later asks resume it. `Busy` while a run is going.
    pub fn ask(self: &Arc<Self>, thread: &str, text: &str, context: AskContext) -> Result<(), AssistantError> {
        self.ask_inner(thread, text, context, None)
    }

    fn ask_inner(self: &Arc<Self>, thread_id: &str, text: &str, context: AskContext, variant: Option<(usize, usize)>) -> Result<(), AssistantError> {
        if text.trim().is_empty() {
            return Err(AssistantError::Invalid { message: "Write something to ask.".into() });
        }
        let thread = self.thread(thread_id)?;
        if self.runs.lock().unwrap_or_else(|e| e.into_inner()).contains_key(thread_id) {
            return Err(AssistantError::Busy { message: "This thread is still working. Wait for it, or stop it first.".into() });
        }
        let provider = self.provider(thread.provider);
        let program = provider.program().ok_or_else(|| AssistantError::ProviderUnavailable { message: provider.detect().detail })?;
        let ws = self.manager.workspace(thread.project.clone(), thread.workspace.clone())?;
        let cwd = PathBuf::from(ws.path.clone().ok_or_else(|| AssistantError::Workspace { code: "Parked".into(), message: format!("\"{}\" is parked. Resume it first.", ws.title) })?);
        if ws.read_only && thread.permission != PermissionMode::ReadOnly {
            return Err(AssistantError::BaseIsReadOnly { message: format!("{} is read-only. Start work (or ask for a variant) so the agent has a branch to change.", ws.branch) });
        }
        self.ensure_mcp()?;
        let (mcp_config, mcp_command) = self.mcp_config_for(thread_id)?;
        let spec = RunSpec {
            cwd,
            prompt: render_prompt(text, &context, &ws.title, &ws.branch, variant),
            session_id: thread.session_id.clone(),
            model: thread.model.clone(),
            permission: thread.permission,
            mcp_config: Some(mcp_config),
            mcp_command: Some(mcp_command),
            strict_mcp: self.strict_mcp,
            system_prompt: provider::SYSTEM_PROMPT.to_string(),
        };
        let token = StopToken::new();
        {
            let mut runs = self.runs.lock().unwrap_or_else(|e| e.into_inner());
            if runs.contains_key(thread_id) {
                return Err(AssistantError::Busy { message: "This thread is still working. Wait for it, or stop it first.".into() });
            }
            runs.insert(thread_id.to_string(), token.clone());
        }
        let now = now_ms();
        let user_text = text.to_string();
        let (_, snapshot) = self
            .threads
            .update(thread_id, true, |t| {
                let id = t.messages.last().map(|m| m.id + 1).unwrap_or(1);
                t.messages.push(ThreadMessage { id, role: MessageRole::User, text: user_text.clone(), tool_id: None, tool_name: None, tool_params_json: None, tool_result: None, is_error: false, edited_path: None, at_ms: now });
                if t.title.is_empty() {
                    t.title = short_title(&user_text);
                }
                t.status = ThreadStatus::Running;
                t.error = None;
                t.updated_ms = now;
            })
            .ok_or_else(|| AssistantError::NotFound { message: "The thread was deleted.".into() })?;
        self.changed(&snapshot);
        let me = self.clone();
        let id = thread_id.to_string();
        std::thread::Builder::new()
            .name(format!("assistant-{id}"))
            .spawn(move || {
                let end = provider::run(provider.as_ref(), &program, &spec, &token, &mut |event| me.emit(&id, event));
                me.runs.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                match end {
                    RunEnd::Completed => {}
                    RunEnd::Failed(message) => me.emit(&id, ThreadEvent::Failed { message }),
                    RunEnd::Stopped => me.emit(&id, ThreadEvent::Stopped),
                }
                me.bus.deny_thread(&id);
                // A run that ended any way leaves the thread idle or failed, never running.
                if me.threads.get(&id).is_some_and(|t| matches!(t.status, ThreadStatus::Running | ThreadStatus::WaitingForApproval)) {
                    me.set_status(&id, ThreadStatus::Idle);
                }
            })
            .map_err(|e| AssistantError::Storage { message: format!("Could not start the run: {e}") })?;
        Ok(())
    }

    /// Stops the thread's run (the agent and everything it started) and denies what it waits
    /// on. Nothing when it is not running.
    pub fn stop(&self, thread: &str) {
        let token = self.runs.lock().unwrap_or_else(|e| e.into_inner()).get(thread).cloned();
        if let Some(t) = token {
            t.stop();
        }
        self.bus.deny_thread(thread);
    }

    /// Whether a run is going in the thread.
    pub fn is_running(&self, thread: &str) -> bool {
        self.runs.lock().unwrap_or_else(|e| e.into_inner()).contains_key(thread)
    }

    // ───────────────────────────── variants ─────────────────────────────

    /// "Try this as `n` variants": makes `n` child workspaces of `workspace` (each a branch off
    /// its branch, with its own worktree and dev server), one thread in each, and runs the ask
    /// in all of them in parallel. Returns once the workspaces exist and the asks are started.
    /// Variants are edits, so the permission is at least `Edit`. A variant of base becomes an
    /// ordinary workspace (`Share` it; Keep needs a workspace parent).
    #[allow(clippy::too_many_arguments)]
    pub fn ask_as_variant(self: &Arc<Self>, project: &str, workspace: &str, provider: ProviderKind, text: &str, n: u32, context: AskContext, permission: PermissionMode, model: Option<String>) -> Result<Vec<VariantRun>, AssistantError> {
        if text.trim().is_empty() {
            return Err(AssistantError::Invalid { message: "Write something to ask.".into() });
        }
        let n = n.clamp(1, 8) as usize;
        let p = self.provider(provider);
        if p.program().is_none() {
            return Err(AssistantError::ProviderUnavailable { message: p.detect().detail });
        }
        let parent = self.manager.workspace(project.to_string(), workspace.to_string())?;
        let permission = if permission == PermissionMode::ReadOnly { PermissionMode::Edit } else { permission };
        let base_title = short_title(text);
        let mut made: Vec<String> = Vec::new();
        for i in 1..=n {
            let title = if n == 1 { base_title.clone() } else { format!("{base_title} {i}") };
            let input = crate::workspace::StartWork { title, parent: Some(parent.id.clone()), start_dev_server: true, ..Default::default() };
            match self.manager.start_work(project.to_string(), input) {
                Ok(w) => made.push(w.id),
                Err(e) => {
                    for id in made {
                        let _ = self.manager.discard(project.to_string(), id, true);
                    }
                    return Err(e.into());
                }
            }
        }
        // Starting work selected the last child: put the person back where they were.
        let _ = self.manager.select_workspace(project.to_string(), parent.id.clone());
        let mut runs = Vec::new();
        for (i, id) in made.iter().enumerate() {
            let t = self.create_thread_inner(project, id, provider, Some(if n == 1 { base_title.clone() } else { format!("{base_title} {}", i + 1) }), permission, model.clone(), Some(parent.id.clone()))?;
            self.ask_inner(&t.id, text, context.clone(), (n > 1).then_some((i + 1, n)))?;
            runs.push(VariantRun { workspace: id.clone(), thread: t.id });
        }
        Ok(runs)
    }

    fn stop_threads_in(&self, project: &str, workspace: &str) {
        for t in self.threads.list(Some(project)).into_iter().filter(|t| t.workspace == workspace) {
            self.stop(&t.id);
        }
    }

    /// Keep: lands the variant in its parent (see `Manager::keep_variant`). Its agent is
    /// stopped first. A conflict comes back as `UpdateOutcome::Conflicts` and nothing is
    /// discarded.
    pub fn keep_variant(&self, project: &str, variant: &str) -> Result<UpdateResult, AssistantError> {
        self.stop_threads_in(project, variant);
        Ok(self.manager.keep_variant(project.to_string(), variant.to_string())?)
    }

    /// Discards a variant that is not kept: stops its agent, deletes its worktree and branch.
    pub fn discard_variant(&self, project: &str, variant: &str) -> Result<(), AssistantError> {
        self.stop_threads_in(project, variant);
        Ok(self.manager.discard(project.to_string(), variant.to_string(), true)?)
    }

    pub fn data_dir(&self) -> &Path {
        &self.data
    }
}
