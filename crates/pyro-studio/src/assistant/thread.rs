//! Threads: a conversation with an agent working in one workspace. The records here are what
//! the app shows; `ThreadStore` keeps them as JSON files under the data dir
//! (`assistant/threads/<id>.json`) and reloads them; `apply_event` turns the stream of
//! `ThreadEvent`s into messages; `render_prompt` puts the selection and the pending edits
//! into the request.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::AssistantError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum ProviderKind {
    ClaudeCode,
    Codex,
}

/// What the agent may do in the workspace (per request).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum PermissionMode {
    /// Read and answer; no edits.
    ReadOnly,
    /// Edit files in the workspace.
    Edit,
    /// Edit files and run commands.
    Run,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum ThreadStatus {
    Idle,
    Running,
    /// An action the agent called needs the person's answer (`Assistant.approve`/`deny`).
    WaitingForApproval,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum MessageRole {
    User,
    Assistant,
    /// A tool call and its result.
    Tool,
    /// Studio's own note ("Stopped", an error).
    Note,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct ThreadMessage {
    pub id: u64,
    pub role: MessageRole,
    /// The text of a user, assistant or note message; for a tool message a one-line summary.
    pub text: String,
    /// Tool messages: the provider's call id, the tool's name, its parameters and its result.
    pub tool_id: Option<String>,
    pub tool_name: Option<String>,
    pub tool_params_json: Option<String>,
    pub tool_result: Option<String>,
    pub is_error: bool,
    /// Files the tool call edited (relative to the workspace), when it was a file edit.
    pub edited_path: Option<String>,
    pub at_ms: u64,
}

/// A thread as the app shows it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct ThreadInfo {
    pub id: String,
    pub title: String,
    pub provider: ProviderKind,
    pub project: String,
    pub workspace: String,
    pub status: ThreadStatus,
    pub permission: PermissionMode,
    pub model: Option<String>,
    /// The provider's session id: what a later ask resumes.
    pub session_id: Option<String>,
    pub messages: Vec<ThreadMessage>,
    /// Set on threads started by `ask_as_variant`: the workspace the variant is of.
    pub variant_of: Option<String>,
    /// Why the last run failed.
    pub error: Option<String>,
    /// What the provider reported it cost (only when it reports), summed over runs.
    pub cost_usd: f64,
    pub created_ms: u64,
    pub updated_ms: u64,
}

/// What a run streams, for the app to draw live. The same events build the messages.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Enum))]
pub enum ThreadEvent {
    /// The provider began: its session id (kept for resume) and the model it uses.
    Started { session_id: Option<String>, model: Option<String> },
    TextDelta { text: String },
    /// The agent calls a tool (a Studio action, or the provider's own: Read, Bash, ...).
    ToolCall { id: String, name: String, params_json: String },
    ToolResult { id: String, result: String, is_error: bool },
    /// The agent changed a file in the workspace (`path` relative to it).
    FileEdit { path: String, tool: String },
    /// An action the agent called waits for the person.
    ApprovalNeeded { approval_id: String, action: String, params_json: String },
    /// The turn ended. `is_error` with `result` as the reason when the provider says it failed.
    Done { cost_usd: Option<f64>, input_tokens: Option<u64>, output_tokens: Option<u64>, is_error: bool, result: Option<String> },
    /// The run could not complete (the program failed, was not found, ...).
    Failed { message: String },
    Stopped,
}

/// A part of the request that says where the work starts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct SelectionContext {
    /// How to name the element: a selector or a short description ("button.cta 'Start free trial'").
    pub element: String,
    pub component: Option<String>,
    /// `data-pyro-src` of the element: the file (relative to the workspace) and line.
    pub source_file: Option<String>,
    pub source_line: Option<u32>,
    /// The CSS rule or Tailwind classes that style it.
    pub matched_rule: Option<String>,
    pub text: Option<String>,
}

/// What the app knows about the moment of the request.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct AskContext {
    pub selection: Option<SelectionContext>,
    /// EditIntents applied on the page and not yet written to code (JSON array).
    pub pending_edit_intents_json: Option<String>,
    pub route: Option<String>,
    pub state: Option<String>,
    /// Anything else to put in front of the agent.
    pub note: Option<String>,
}

/// One variant of an `ask_as_variant`: the child workspace and the thread working in it.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(target_os = "macos", derive(uniffi::Record))]
pub struct VariantRun {
    pub workspace: String,
    pub thread: String,
}

/// The request as the agent reads it.
pub fn render_prompt(text: &str, context: &AskContext, workspace_title: &str, branch: &str, variant: Option<(usize, usize)>) -> String {
    let mut out = String::new();
    out.push_str(&format!("[Pyro Studio] Workspace: {workspace_title} (branch {branch}).\n"));
    if let Some(s) = &context.selection {
        out.push_str(&format!("Selected element: {}\n", s.element));
        match (&s.source_file, s.source_line) {
            (Some(f), Some(l)) => out.push_str(&format!("Starting point: {f}:{l}{}\n", s.component.as_ref().map(|c| format!(" (component {c})")).unwrap_or_default())),
            (Some(f), None) => out.push_str(&format!("Starting point: {f}\n")),
            _ => {
                if let Some(c) = &s.component {
                    out.push_str(&format!("Component: {c}\n"));
                }
            }
        }
        if let Some(r) = &s.matched_rule {
            out.push_str(&format!("Styled by: {r}\n"));
        }
        if let Some(t) = &s.text {
            out.push_str(&format!("Its text: {t:?}\n"));
        }
    }
    if let Some(r) = &context.route {
        out.push_str(&format!("Route: {r}\n"));
    }
    if let Some(s) = &context.state {
        out.push_str(&format!("State: {s}\n"));
    }
    if let Some(p) = &context.pending_edit_intents_json {
        out.push_str(&format!("Edits applied on the live page and not yet in code (EditIntents):\n{p}\n"));
    }
    if let Some(n) = &context.note {
        out.push_str(&format!("{n}\n"));
    }
    if let Some((i, n)) = variant {
        out.push_str(&format!("This is variant {i} of {n}: take your own approach; the other variants are made in parallel in their own workspaces.\n"));
    }
    out.push_str("The starting point is where to look first, not a limit.\n\nRequest:\n");
    out.push_str(text);
    out
}

/// Folds one event into the thread's messages. Returns true when the thread's saved form changed
/// in a way worth writing to disk (everything but text deltas).
pub fn apply_event(thread: &mut ThreadInfo, event: &ThreadEvent, now_ms: u64) -> bool {
    let next_id = |t: &ThreadInfo| t.messages.last().map(|m| m.id + 1).unwrap_or(1);
    thread.updated_ms = now_ms;
    match event {
        ThreadEvent::Started { session_id, model } => {
            if session_id.is_some() {
                thread.session_id = session_id.clone();
            }
            if thread.model.is_none() {
                thread.model = model.clone();
            }
            true
        }
        ThreadEvent::TextDelta { text } => {
            match thread.messages.last_mut() {
                Some(m) if m.role == MessageRole::Assistant => m.text.push_str(text),
                _ => {
                    let id = next_id(thread);
                    thread.messages.push(ThreadMessage { id, role: MessageRole::Assistant, text: text.clone(), tool_id: None, tool_name: None, tool_params_json: None, tool_result: None, is_error: false, edited_path: None, at_ms: now_ms });
                }
            }
            false
        }
        ThreadEvent::ToolCall { id, name, params_json } => {
            let mid = next_id(thread);
            thread.messages.push(ThreadMessage { id: mid, role: MessageRole::Tool, text: name.clone(), tool_id: Some(id.clone()), tool_name: Some(name.clone()), tool_params_json: Some(params_json.clone()), tool_result: None, is_error: false, edited_path: None, at_ms: now_ms });
            true
        }
        ThreadEvent::ToolResult { id, result, is_error } => {
            if let Some(m) = thread.messages.iter_mut().rev().find(|m| m.tool_id.as_deref() == Some(id.as_str())) {
                m.tool_result = Some(result.clone());
                m.is_error = *is_error;
            }
            true
        }
        ThreadEvent::FileEdit { path, .. } => {
            if let Some(m) = thread.messages.iter_mut().rev().find(|m| m.role == MessageRole::Tool && m.edited_path.is_none()) {
                m.edited_path = Some(path.clone());
            }
            true
        }
        ThreadEvent::ApprovalNeeded { .. } => {
            thread.status = ThreadStatus::WaitingForApproval;
            true
        }
        ThreadEvent::Done { cost_usd, is_error, result, .. } => {
            thread.cost_usd += cost_usd.unwrap_or(0.0);
            if *is_error {
                thread.status = ThreadStatus::Failed;
                thread.error = result.clone().or_else(|| Some("The agent reported an error.".into()));
            } else {
                thread.status = ThreadStatus::Idle;
                thread.error = None;
            }
            true
        }
        ThreadEvent::Failed { message } => {
            thread.status = ThreadStatus::Failed;
            thread.error = Some(message.clone());
            let id = next_id(thread);
            thread.messages.push(ThreadMessage { id, role: MessageRole::Note, text: message.clone(), tool_id: None, tool_name: None, tool_params_json: None, tool_result: None, is_error: true, edited_path: None, at_ms: now_ms });
            true
        }
        ThreadEvent::Stopped => {
            thread.status = ThreadStatus::Idle;
            let id = next_id(thread);
            thread.messages.push(ThreadMessage { id, role: MessageRole::Note, text: "Stopped.".into(), tool_id: None, tool_name: None, tool_params_json: None, tool_result: None, is_error: false, edited_path: None, at_ms: now_ms });
            true
        }
    }
}

/// The threads, in memory and on disk.
pub struct ThreadStore {
    dir: PathBuf,
    threads: Mutex<HashMap<String, ThreadInfo>>,
}

impl ThreadStore {
    /// Loads `<dir>/*.json`. A file that does not read is skipped. Threads that were running
    /// when the app quit come back idle (their process is gone).
    pub fn load(dir: &Path) -> ThreadStore {
        let mut threads = HashMap::new();
        if let Ok(read) = std::fs::read_dir(dir) {
            for entry in read.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|e| e == "json") {
                    if let Some(mut t) = std::fs::read_to_string(&path).ok().and_then(|s| serde_json::from_str::<ThreadInfo>(&s).ok()) {
                        if matches!(t.status, ThreadStatus::Running | ThreadStatus::WaitingForApproval) {
                            t.status = ThreadStatus::Idle;
                        }
                        threads.insert(t.id.clone(), t);
                    }
                }
            }
        }
        ThreadStore { dir: dir.to_path_buf(), threads: Mutex::new(threads) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, ThreadInfo>> {
        self.threads.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self, t: &ThreadInfo) -> Result<(), AssistantError> {
        std::fs::create_dir_all(&self.dir).map_err(|e| AssistantError::Storage { message: format!("Could not create {}: {e}", self.dir.display()) })?;
        let path = self.dir.join(format!("{}.json", t.id));
        let tmp = self.dir.join(format!("{}.json.tmp", t.id));
        let text = serde_json::to_string_pretty(t).map_err(|e| AssistantError::Storage { message: e.to_string() })?;
        std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path)).map_err(|e| AssistantError::Storage { message: format!("Could not write {}: {e}", path.display()) })
    }

    pub fn insert(&self, t: ThreadInfo) -> Result<(), AssistantError> {
        self.write(&t)?;
        self.lock().insert(t.id.clone(), t);
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<ThreadInfo> {
        self.lock().get(id).cloned()
    }

    /// Changes a thread in memory; `save` also writes it. Returns the result of `f` and the new
    /// state, or None when there is no such thread.
    pub fn update<T>(&self, id: &str, save: bool, f: impl FnOnce(&mut ThreadInfo) -> T) -> Option<(T, ThreadInfo)> {
        let mut map = self.lock();
        let t = map.get_mut(id)?;
        let out = f(t);
        let snapshot = t.clone();
        drop(map);
        if save {
            let _ = self.write(&snapshot);
        }
        Some((out, snapshot))
    }

    /// Newest first.
    pub fn list(&self, project: Option<&str>) -> Vec<ThreadInfo> {
        let mut v: Vec<ThreadInfo> = self.lock().values().filter(|t| project.is_none_or(|p| t.project == p)).cloned().collect();
        v.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms).then(a.id.cmp(&b.id)));
        v
    }

    pub fn remove(&self, id: &str) {
        self.lock().remove(id);
        let _ = std::fs::remove_file(self.dir.join(format!("{id}.json")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(id: &str) -> ThreadInfo {
        ThreadInfo {
            id: id.into(),
            title: "t".into(),
            provider: ProviderKind::ClaudeCode,
            project: "p".into(),
            workspace: "w".into(),
            status: ThreadStatus::Idle,
            permission: PermissionMode::Edit,
            model: None,
            session_id: None,
            messages: Vec::new(),
            variant_of: None,
            error: None,
            cost_usd: 0.0,
            created_ms: 1,
            updated_ms: 1,
        }
    }

    #[test]
    fn events_become_messages() {
        let mut t = thread("a");
        for e in [
            ThreadEvent::Started { session_id: Some("s1".into()), model: Some("haiku".into()) },
            ThreadEvent::TextDelta { text: "Hel".into() },
            ThreadEvent::TextDelta { text: "lo".into() },
            ThreadEvent::ToolCall { id: "c1".into(), name: "Edit".into(), params_json: "{}".into() },
            ThreadEvent::FileEdit { path: "index.html".into(), tool: "Edit".into() },
            ThreadEvent::ToolResult { id: "c1".into(), result: "ok".into(), is_error: false },
            ThreadEvent::TextDelta { text: "Done".into() },
            ThreadEvent::Done { cost_usd: Some(0.5), input_tokens: None, output_tokens: None, is_error: false, result: None },
        ] {
            apply_event(&mut t, &e, 5);
        }
        assert_eq!(t.session_id.as_deref(), Some("s1"));
        let shape: Vec<(MessageRole, &str)> = t.messages.iter().map(|m| (m.role, m.text.as_str())).collect();
        assert_eq!(shape, [(MessageRole::Assistant, "Hello"), (MessageRole::Tool, "Edit"), (MessageRole::Assistant, "Done")]);
        assert_eq!(t.messages[1].tool_result.as_deref(), Some("ok"));
        assert_eq!(t.messages[1].edited_path.as_deref(), Some("index.html"));
        assert_eq!((t.status, t.cost_usd), (ThreadStatus::Idle, 0.5));
        apply_event(&mut t, &ThreadEvent::Failed { message: "boom".into() }, 6);
        assert_eq!((t.status, t.error.as_deref()), (ThreadStatus::Failed, Some("boom")));
    }

    #[test]
    fn threads_persist_and_reload() {
        let dir = std::env::temp_dir().join(format!("pyro-studio-threads-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = ThreadStore::load(&dir);
        store.insert(thread("a")).unwrap();
        let mut running = thread("b");
        running.status = ThreadStatus::Running;
        store.insert(running).unwrap();
        store
            .update("a", true, |t| {
                apply_event(t, &ThreadEvent::Started { session_id: Some("sess".into()), model: None }, 9);
                apply_event(t, &ThreadEvent::TextDelta { text: "hi".into() }, 9);
            })
            .unwrap();
        std::fs::write(dir.join("junk.json"), "{not json").unwrap();
        let again = ThreadStore::load(&dir);
        let a = again.get("a").unwrap();
        assert_eq!((a.session_id.as_deref(), a.messages.len(), a.messages[0].text.as_str()), (Some("sess"), 1, "hi"));
        // A thread that was running when the app quit comes back idle.
        assert_eq!(again.get("b").unwrap().status, ThreadStatus::Idle);
        assert_eq!(again.list(Some("p")).len(), 2);
        assert!(again.list(Some("other")).is_empty());
        again.remove("a");
        assert!(ThreadStore::load(&dir).get("a").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_prompt_carries_the_selection_and_pending_edits() {
        let ctx = AskContext {
            selection: Some(SelectionContext { element: "button.cta".into(), component: Some("Hero".into()), source_file: Some("src/Hero.tsx".into()), source_line: Some(42), matched_rule: Some("bg-blue-500".into()), text: Some("Start".into()) }),
            pending_edit_intents_json: Some(r#"[{"op":"style"}]"#.into()),
            route: Some("/pricing".into()),
            state: Some("signed-in".into()),
            note: None,
        };
        let p = render_prompt("Make it bolder", &ctx, "Pricing polish", "studio/pricing-polish", Some((2, 3)));
        for needle in ["Selected element: button.cta", "src/Hero.tsx:42 (component Hero)", "bg-blue-500", "/pricing", "signed-in", r#"[{"op":"style"}]"#, "variant 2 of 3", "Request:\nMake it bolder"] {
            assert!(p.contains(needle), "{needle} in {p}");
        }
        let bare = render_prompt("Hi", &AskContext::default(), "W", "b", None);
        assert!(!bare.contains("Selected") && bare.ends_with("Request:\nHi"));
    }
}
