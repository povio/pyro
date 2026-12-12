//! One messaging-first timeline per work item: card comments, local assistant threads, Robodev
//! messages (plan, questions, results) and Studio events (saved, shared, checks), in time
//! order. Sending goes to the chosen recipient.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::assistant::thread::{MessageRole, ThreadInfo};
use crate::boards::api::{BoardsApi, BoardsError};
use crate::boards::model::*;

use super::work_dir;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Comment,
    Local,
    Robodev,
    Studio,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatEntry {
    pub at_ms: u64,
    pub source: Source,
    pub author: String,
    /// `comment`, `message`, `plan`, `question`, `answer`, `result`, `saved`, `shared`, `checks` ...
    pub kind: String,
    pub text: String,
    /// The local thread's id, for `Source::Local`.
    pub thread: Option<String>,
    /// The comment id, run message id or thread message id.
    pub ref_id: String,
}

/// Something Studio did on the work item's behalf. Appended by whoever did it (the owner of the
/// workspace buttons calls `record_event`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudioEvent {
    pub at_ms: u64,
    pub kind: String,
    pub text: String,
}

fn events_file(worktree: &Path, key: &str) -> std::path::PathBuf {
    work_dir(worktree, key).join("events.jsonl")
}

pub fn record_event(worktree: &Path, key: &str, e: &StudioEvent) -> std::io::Result<()> {
    use std::io::Write;
    let file = events_file(worktree, key);
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(file)?;
    writeln!(f, "{}", serde_json::to_string(e).unwrap_or_default())
}

pub fn read_events(worktree: &Path, key: &str) -> Vec<StudioEvent> {
    std::fs::read_to_string(events_file(worktree, key)).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// HTML as plain text, for a timeline line.
pub fn html_to_text(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    let mut tag = String::new();
    for ch in html.chars() {
        match ch {
            '<' => {
                in_tag = true;
                tag.clear();
            }
            '>' if in_tag => {
                in_tag = false;
                let t = tag.trim_start_matches('/').split_whitespace().next().unwrap_or("").to_lowercase();
                if matches!(t.as_str(), "p" | "br" | "li" | "h1" | "h2" | "h3" | "ul" | "ol") && !out.ends_with('\n') && !out.is_empty() {
                    out.push('\n');
                }
            }
            c if in_tag => tag.push(c),
            c => out.push(c),
        }
    }
    out.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&").trim().to_string()
}

pub fn timeline(detail: &CardDetail, run: Option<&AgentRun>, local: &[ThreadInfo], events: &[StudioEvent]) -> Vec<ChatEntry> {
    let mut out = vec![];
    for c in &detail.comments {
        out.push(ChatEntry { at_ms: c.created_at, source: Source::Comment, author: c.author.name.clone(), kind: "comment".into(), text: html_to_text(&c.html), thread: None, ref_id: c.id.clone() });
    }
    if let Some(r) = run {
        for m in &r.messages {
            let (kind, author) = match m.kind {
                AgentMessageKind::Answer | AgentMessageKind::Feedback => ("answer", "You"),
                AgentMessageKind::Plan => ("plan", "Robodev"),
                AgentMessageKind::Question => ("question", "Robodev"),
                AgentMessageKind::Result => ("result", "Robodev"),
                AgentMessageKind::Review => ("review", "Robodev"),
                AgentMessageKind::Status => ("status", "Robodev"),
            };
            out.push(ChatEntry { at_ms: m.at_ms, source: Source::Robodev, author: author.into(), kind: kind.into(), text: m.text.clone(), thread: None, ref_id: m.id.clone() });
        }
    }
    for t in local {
        for m in &t.messages {
            let (kind, author) = match m.role {
                MessageRole::User => ("message", "You".to_string()),
                MessageRole::Assistant => ("message", t.title.clone()),
                MessageRole::Note => ("note", "Studio".to_string()),
                MessageRole::Tool => continue,
            };
            out.push(ChatEntry { at_ms: m.at_ms, source: Source::Local, author, kind: kind.into(), text: m.text.clone(), thread: Some(t.id.clone()), ref_id: format!("{}#{}", t.id, m.id) });
        }
    }
    for e in events {
        out.push(ChatEntry { at_ms: e.at_ms, source: Source::Studio, author: "Studio".into(), kind: e.kind.clone(), text: e.text.clone(), thread: None, ref_id: format!("ev-{}", e.at_ms) });
    }
    out.sort_by(|a, b| a.at_ms.cmp(&b.at_ms).then((a.source as u8).cmp(&(b.source as u8))).then(a.ref_id.cmp(&b.ref_id)));
    out
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "to", rename_all = "snake_case")]
pub enum Recipient {
    /// A local assistant thread.
    Local { thread: String },
    /// The Robodev agent on the card: answers its question, or gives feedback on its plan.
    Robodev,
    /// A comment on the card.
    Comment,
}

/// The app's way to ask a local thread (the assistant core's `ask`).
pub trait LocalAsk: Send + Sync {
    fn ask(&self, thread: &str, text: &str) -> Result<(), String>;
}

/// What sending did, in a few words for the UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Sent {
    pub to: String,
}

pub fn send(api: &dyn BoardsApi, local: &dyn LocalAsk, card: &str, to: &Recipient, text: &str) -> Result<Sent, BoardsError> {
    if text.trim().is_empty() {
        return Err(BoardsError::Invalid { message: "Write something first.".into() });
    }
    match to {
        Recipient::Local { thread } => {
            local.ask(thread, text).map_err(|m| BoardsError::Invalid { message: m })?;
            Ok(Sent { to: "the assistant".into() })
        }
        Recipient::Comment => {
            api.create_comment(card, &format!("<p>{}</p>", text.replace('&', "&amp;").replace('<', "&lt;")), None)?;
            Ok(Sent { to: "the card".into() })
        }
        Recipient::Robodev => {
            let run = api.agent_run(card)?.ok_or_else(|| BoardsError::Invalid { message: "Robodev has not started on this card. Start it first.".into() })?;
            match run.wait {
                Some(AgentWait::Question { .. }) => {
                    api.answer_agent_question(&run.id, text)?;
                    Ok(Sent { to: "Robodev (answer)".into() })
                }
                Some(AgentWait::PlanApproval { .. }) => {
                    api.request_plan_changes(&run.id, text)?;
                    Ok(Sent { to: "Robodev (plan feedback)".into() })
                }
                Some(AgentWait::SignOff { .. }) => {
                    api.send_back(&run.id, text)?;
                    Ok(Sent { to: "Robodev (sent back)".into() })
                }
                None => {
                    api.create_comment(card, &format!("<p>{}</p>", text.replace('&', "&amp;").replace('<', "&lt;")), None)?;
                    Ok(Sent { to: "the card (Robodev is not waiting for you)".into() })
                }
            }
        }
    }
}
