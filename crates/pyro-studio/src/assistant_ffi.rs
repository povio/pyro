//! What the Swift shell sees of the assistant (UniFFI): Cmd K asks, threads, the action bus,
//! approvals and variants. Thin: every call goes to `assistant::AssistantCore`. The records,
//! enums, errors and the two callbacks (`AssistantListener`, `ActionHost`) are the ones defined
//! in `assistant`.
//!
//! Threading: `ask` and `ask_as_variant` return as soon as the runs are started (the second
//! creates worktrees, so it takes a moment: call it off the main thread); everything streams
//! through `AssistantListener`. `perform` blocks until the action is done, and an agent's call
//! that needs the person's answer stays blocked inside the agent, not in the app. All methods
//! are safe to call from several threads.

use std::path::PathBuf;
use std::sync::Arc;

use crate::assistant::actions::{ActionError, ActionHost, ActionInfo, ActionLogEntry, Actor, Approval};
use crate::assistant::provider::ProviderStatus;
use crate::assistant::thread::{AskContext, PermissionMode, ProviderKind, ThreadInfo, VariantRun};
use crate::assistant::{AssistantCore, AssistantError, AssistantListener, AssistantOptions};
use crate::workspace::UpdateResult;
use crate::workspace_ffi::Workspaces;

/// The assistant: threads with Claude Code or Codex (the user's own installed CLI), the action
/// bus the UI and the agents share, and variants. Make one next to `Workspaces` and keep it.
#[derive(uniffi::Object)]
pub struct Assistant {
    core: Arc<AssistantCore>,
}

impl Assistant {
    /// The core behind this object, for Boards to register its actions on the shared bus.
    pub(crate) fn core_for_boards(&self) -> Arc<AssistantCore> {
        self.core.clone()
    }
}

#[uniffi::export]
impl Assistant {
    /// `workspaces` is the object the app already has: the assistant shares its projects, its
    /// worktrees and its dev servers. `host` serves the UI-bound actions (select, edit
    /// intents, undo, screenshots). `mcp_binary` is the path of the `studio-mcp` program
    /// (None: next to the app's executable, else the PATH); `claude_path` and `codex_path` are
    /// only for tests and unusual installs (None finds them). Conversations are kept in
    /// `<data dir>/assistant/threads`.
    #[uniffi::constructor]
    pub fn new(workspaces: Arc<Workspaces>, host: Option<Arc<dyn ActionHost>>, mcp_binary: Option<String>, claude_path: Option<String>, codex_path: Option<String>) -> Arc<Assistant> {
        let options = AssistantOptions { data_dir: None, claude: claude_path.map(PathBuf::from), codex: codex_path.map(PathBuf::from), mcp_binary: mcp_binary.map(PathBuf::from), socket: None, strict_mcp: false };
        Arc::new(Assistant { core: AssistantCore::new(workspaces.manager(), host, options) })
    }

    /// Who hears about threads, actions and approvals. Replaces the previous listener.
    pub fn set_listener(&self, listener: Option<Arc<dyn AssistantListener>>) {
        self.core.set_listener(listener);
    }

    /// Replaces the app that serves the UI-bound actions.
    pub fn set_host(&self, host: Option<Arc<dyn ActionHost>>) {
        self.core.set_host(host);
    }

    // ───────────────────────────── providers ─────────────────────────────

    /// Whether Claude Code and Codex are installed and signed in (never runs a model). A moment:
    /// call it off the main thread.
    pub fn detect_providers(&self) -> Vec<ProviderStatus> {
        self.core.detect_providers()
    }

    // ───────────────────────────── action bus ─────────────────────────────

    /// Every action: the workspace buttons, Keep, and the canvas actions.
    pub fn list_actions(&self) -> Vec<ActionInfo> {
        self.core.list_actions()
    }

    /// Performs an action. `params_json` is a JSON object, the answer is JSON. As
    /// `Actor::User` it never waits for approval (ask the person yourself first).
    pub fn perform(&self, name: String, params_json: String, actor: Actor) -> Result<String, ActionError> {
        self.core.perform(&name, &params_json, actor)
    }

    /// The newest `limit` entries of the action log, oldest first.
    pub fn action_log(&self, limit: u32) -> Vec<ActionLogEntry> {
        self.core.action_log(limit as usize)
    }

    /// Agent calls waiting for the person.
    pub fn pending_approvals(&self) -> Vec<Approval> {
        self.core.pending_approvals()
    }

    pub fn approve(&self, approval_id: String) -> Result<(), ActionError> {
        self.core.approve(&approval_id)
    }

    pub fn deny(&self, approval_id: String) -> Result<(), ActionError> {
        self.core.deny(&approval_id)
    }

    // ───────────────────────────── threads ─────────────────────────────

    /// A new empty thread for an agent working in the workspace. `title` None names it from
    /// the first ask. `model` is the provider's own model name or alias (None: its default).
    pub fn create_thread(&self, project: String, workspace: String, provider: ProviderKind, title: Option<String>, permission: PermissionMode, model: Option<String>) -> Result<ThreadInfo, AssistantError> {
        self.core.create_thread(&project, &workspace, provider, title, permission, model)
    }

    /// Threads, newest first; of one project, or all.
    pub fn list_threads(&self, project: Option<String>) -> Vec<ThreadInfo> {
        self.core.list_threads(project)
    }

    pub fn thread(&self, id: String) -> Result<ThreadInfo, AssistantError> {
        self.core.thread(&id)
    }

    pub fn set_thread_options(&self, id: String, permission: Option<PermissionMode>, model: Option<String>, title: Option<String>) -> Result<ThreadInfo, AssistantError> {
        self.core.set_thread_options(&id, permission, model, title)
    }

    /// Stops the thread's run and forgets the thread.
    pub fn delete_thread(&self, id: String) -> Result<(), AssistantError> {
        self.core.delete_thread(&id)
    }

    /// Asks the thread's agent, with the current selection and pending edits as `context`.
    /// Returns at once; `AssistantListener.thread_event` streams the answer. `Busy` while it
    /// is still working; `BaseIsReadOnly` for an edit-capable thread on base (offer a branch).
    pub fn ask(&self, thread: String, text: String, context: AskContext) -> Result<(), AssistantError> {
        self.core.ask(&thread, &text, context)
    }

    /// Stops the thread's run (the agent and what it started).
    pub fn stop(&self, thread: String) {
        self.core.stop(&thread);
    }

    pub fn is_running(&self, thread: String) -> bool {
        self.core.is_running(&thread)
    }

    // ───────────────────────────── variants ─────────────────────────────

    /// "Try this as `n` variants": `n` child workspaces of `workspace` (own branch, worktree
    /// and dev server), one thread in each, all asked in parallel. Returns when the workspaces
    /// exist and the asks started (a few seconds: call off the main thread). Follow progress
    /// with `AssistantListener` and `WorkspaceListener`.
    pub fn ask_as_variant(&self, project: String, workspace: String, provider: ProviderKind, text: String, n: u32, context: AskContext, permission: PermissionMode, model: Option<String>) -> Result<Vec<VariantRun>, AssistantError> {
        self.core.ask_as_variant(&project, &workspace, provider, &text, n, context, permission, model)
    }

    /// Keep: lands a variant in its parent and discards it; a conflict stops in the parent
    /// (`UpdateOutcome::Conflicts`, resolve with `Workspaces.resolve_conflict`, then
    /// `continue_update`, then `discard_variant`). Stops the variant's agents first.
    pub fn keep_variant(&self, project: String, variant: String) -> Result<UpdateResult, AssistantError> {
        self.core.keep_variant(&project, &variant)
    }

    /// Discards a variant that is not kept (its agents are stopped first).
    pub fn discard_variant(&self, project: String, variant: String) -> Result<(), AssistantError> {
        self.core.discard_variant(&project, &variant)
    }
}
