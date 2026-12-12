//! Work items: a card, its workspace, its files on the branch, and its threads.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::assistant::actions::{ActionBus, ActionError, Actor};
use crate::assistant::thread::{ThreadInfo, ThreadStatus};
use crate::boards::model::*;
use crate::boards::BoardsHub;
use crate::workspace::Workspace;

use super::brief::read_brief;
use super::compare::{compare, gather_evidence};
use super::plan::{read_plan, ChangePlan};

/// Plan progress as the Compare tab shows it: changes the workspace has evidence for, of all changes (not the plan's own marks).
fn plan_progress(dir: &std::path::Path, base: &str, plan: &ChangePlan) -> (u32, u32) {
    let c = compare(plan, &gather_evidence(dir, base, vec![]));
    (c.done, c.total)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadKind {
    Local,
    Robodev,
}

/// One row of the unified thread list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadRef {
    pub kind: ThreadKind,
    pub id: String,
    pub title: String,
    /// Plain words: "Working", "Waiting for your approval", "Idle".
    pub status: String,
    /// The thread waits for the person.
    pub waiting: bool,
}

pub fn thread_refs(local: &[ThreadInfo], workspace: Option<&str>, run: Option<&AgentRun>) -> Vec<ThreadRef> {
    let mut out: Vec<ThreadRef> = local
        .iter()
        .filter(|t| workspace.is_some_and(|w| t.workspace == w))
        .map(|t| ThreadRef {
            kind: ThreadKind::Local,
            id: t.id.clone(),
            title: t.title.clone(),
            status: match t.status {
                ThreadStatus::Idle => "Idle",
                ThreadStatus::Running => "Working",
                ThreadStatus::WaitingForApproval => "Waiting for your approval",
                ThreadStatus::Failed => "Failed",
            }
            .into(),
            waiting: t.status == ThreadStatus::WaitingForApproval,
        })
        .collect();
    if let Some(r) = run {
        out.push(ThreadRef { kind: ThreadKind::Robodev, id: r.id.clone(), title: "Robodev".into(), status: r.status_text.clone(), waiting: r.status == AgentStatus::WaitingOnMe });
    }
    out
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WorkItem {
    pub key: String,
    pub title: String,
    pub column: String,
    pub group: Option<StatusGroup>,
    pub assignees: Vec<String>,
    pub workspace: Option<String>,
    pub worktree: Option<PathBuf>,
    pub has_brief: bool,
    /// Plan progress: (built, total).
    pub plan: Option<(u32, u32)>,
    pub criteria: Option<(u32, u32)>,
    pub threads: Vec<ThreadRef>,
    /// False for work that has no Boards card (a scratch workspace, a variant, or a ticket the board does not show).
    pub card: bool,
}

/// The work item of a workspace without a card. Its key is the ticket, or else the workspace id: the same
/// folder key (`.pyro-studio/work/<KEY>`) a card with that ticket gets, so connecting Boards later merges them.
pub fn local_work_item(ws: &Workspace, local: &[ThreadInfo]) -> WorkItem {
    let worktree = ws.path.clone().map(PathBuf::from);
    let key = crate::overview::local_key(ws);
    let brief = worktree.as_ref().and_then(|p| read_brief(p, &key));
    let plan = worktree.as_ref().and_then(|p| read_plan(p, &key));
    let progress = plan.as_ref().zip(worktree.as_ref()).map(|(p, dir)| plan_progress(dir, &ws.base, p));
    WorkItem {
        title: ws.title.clone(),
        column: if ws.status == crate::workspace::WorkspaceStatus::Parked { "Parked".into() } else { "Active".into() },
        group: None,
        assignees: vec![],
        workspace: Some(ws.id.clone()),
        worktree,
        has_brief: brief.is_some(),
        criteria: brief.map(|b| (b.criteria.iter().filter(|c| c.done).count() as u32, b.criteria.len() as u32)),
        plan: progress,
        threads: thread_refs(local, Some(ws.id.as_str()), None),
        card: false,
        key,
    }
}

/// The workspace of a card, if work has started.
pub fn workspace_of(hub: &BoardsHub, project: &str, key: &str) -> Option<Workspace> {
    hub.manager.list_workspaces(project.to_string()).ok()?.into_iter().find(|w| w.ticket.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(key)))
}

/// The workspace of a work item key: a card's ticket, or else a workspace id (work without a card).
pub fn workspace_of_key(hub: &BoardsHub, project: &str, key: &str) -> Option<Workspace> {
    let all = hub.manager.list_workspaces(project.to_string()).ok()?;
    all.iter().find(|w| w.ticket.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(key))).or_else(|| all.iter().find(|w| w.kind != crate::workspace::WorkspaceKind::Base && w.id.eq_ignore_ascii_case(key))).cloned()
}

pub fn work_item(hub: &BoardsHub, project: &str, overview: &BoardOverview, card: &Card, runs: &std::collections::BTreeMap<String, AgentRun>, local: &[ThreadInfo]) -> WorkItem {
    let ws = workspace_of(hub, project, &card.key);
    let worktree = ws.as_ref().and_then(|w| w.path.clone()).map(PathBuf::from);
    let brief = worktree.as_ref().and_then(|p| read_brief(p, &card.key));
    let plan = worktree.as_ref().and_then(|p| read_plan(p, &card.key));
    let progress = plan.as_ref().zip(worktree.as_ref()).map(|(p, dir)| plan_progress(dir, ws.as_ref().map(|w| w.base.as_str()).unwrap_or("main"), p));
    WorkItem {
        key: card.key.clone(),
        title: card.title.clone(),
        column: overview.column(&card.column_id).map(|c| c.title.clone()).unwrap_or_default(),
        group: overview.group_of(card),
        assignees: card.assignees.iter().map(|a| a.name.clone()).collect(),
        workspace: ws.as_ref().map(|w| w.id.clone()),
        worktree,
        has_brief: brief.is_some(),
        criteria: brief.map(|b| (b.criteria.iter().filter(|c| c.done).count() as u32, b.criteria.len() as u32)),
        plan: progress,
        threads: thread_refs(local, ws.as_ref().map(|w| w.id.as_str()), runs.get(&card.key)),
        card: true,
    }
}

/// Start work on a card: the workspace, the brief seeded from the card, the card moved (the
/// first time on a board the move needs the person's `confirm`). Everything goes through the bus.
pub fn start_item(bus: &ActionBus, hub: &BoardsHub, project: &str, key: &str, confirm_moves: bool) -> Result<Value, ActionError> {
    let link = hub.linked_board(project).ok_or_else(|| ActionError::Failed { code: "NoBoard".into(), message: "This project is not linked to a Boards board yet.".into() })?;
    let overview = hub.api.board_overview(&link.key).map_err(crate::boards::boards_err)?;
    let card = overview.card(key).ok_or_else(|| ActionError::Failed { code: "NotFound".into(), message: format!("{key} is not on the board.") })?.clone();
    let ws = bus.perform_value("start_work", json!({"project": project, "title": card.title, "ticket": card.key}), Actor::User)?;
    let ws_id = ws.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    if let Some(path) = ws.get("path").and_then(|v| v.as_str()) {
        let _ = super::brief::sync_brief(hub.api.as_ref(), std::path::Path::new(path), &card);
    }
    let moved = bus.perform_value("boards.move_card", json!({"project": project, "workspace": ws_id, "trigger": "start_work", "confirm": confirm_moves}), Actor::User);
    Ok(match moved {
        Ok(v) => json!({"workspace": ws, "move": v}),
        Err(ActionError::Failed { code, message }) if code == "ConsentNeeded" => json!({"workspace": ws, "move": null, "consent_needed": message}),
        Err(e) => return Err(e),
    })
}
