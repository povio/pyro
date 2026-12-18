//! Overview: the cards of the linked board joined with Studio's own state (workspace, pull
//! request, threads, preview) and the "Waiting for you" list computed from all of it. Pure: give
//! it a snapshot, the workspaces and the threads.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::assistant::thread::ThreadInfo;
use crate::boards::model::*;
use crate::boards::sync::Snapshot;
use crate::build::items::{thread_refs, ThreadRef};
use crate::workspace::{ChecksState, PullRequest, PullRequestState, ReviewState, Workspace, WorkspaceKind, WorkspaceStatus};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitingKind {
    Conflicts,
    AgentQuestion,
    PlanApproval,
    SignOff,
    ChecksFailing,
    ChangesRequested,
    ReviewRequested,
    VariantToKeep,
    /// A local agent's action waits for Approve (appended: the order above is the sort order).
    AgentApproval,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    /// The card; None for work without one.
    pub card: Option<String>,
    pub workspace: Option<String>,
    pub kind: WaitingKind,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WorkspaceState {
    pub id: String,
    pub parked: bool,
    pub unsaved_files: u32,
    pub ahead: u32,
    pub behind: u32,
    pub conflicts: u32,
    pub preview_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AgentState {
    pub status: AgentStatus,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OverviewCard {
    pub key: String,
    pub title: String,
    pub column: String,
    pub group: Option<StatusGroup>,
    pub assignees: Vec<String>,
    pub mine: bool,
    pub priority: Option<String>,
    pub workspace: Option<WorkspaceState>,
    pub pull_request: Option<PullRequest>,
    pub agent: Option<AgentState>,
    pub threads: Vec<ThreadRef>,
    pub waiting: Vec<WaitingKind>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Overview {
    pub board: String,
    pub cards: Vec<OverviewCard>,
    pub waiting: Vec<Waiting>,
    /// Work that has no card (scratch workspaces).
    pub other_workspaces: Vec<WorkspaceState>,
}

fn mentions(v: &Value, me: &Member) -> bool {
    match v {
        Value::String(s) => !s.is_empty() && (s == &me.id || s == &me.email || s == &me.name),
        Value::Array(a) => a.iter().any(|x| mentions(x, me)),
        Value::Object(o) => ["id", "email", "name"].iter().any(|k| o.get(*k).is_some_and(|x| mentions(x, me))),
        _ => false,
    }
}

fn ws_state(w: &Workspace) -> WorkspaceState {
    WorkspaceState { id: w.id.clone(), parked: w.status == WorkspaceStatus::Parked, unsaved_files: w.changed_files.len() as u32, ahead: w.ahead, behind: w.behind, conflicts: w.conflicts.len() as u32, preview_url: w.dev_server.url.clone() }
}

fn order(k: WaitingKind) -> u8 {
    k as u8
}

pub fn build_overview(snap: &Snapshot, workspaces: &[Workspace], threads: &[ThreadInfo], me: &Member) -> Overview {
    let ov = &snap.overview;
    let mut out = Overview { board: ov.board.key.clone(), ..Overview::default() };
    let by_card: BTreeMap<String, &Workspace> = workspaces.iter().filter(|w| w.kind != WorkspaceKind::Variant).filter_map(|w| w.ticket.as_ref().map(|t| (t.to_uppercase(), w))).collect();
    for card in &ov.cards {
        let ws = by_card.get(&card.key.to_uppercase()).copied();
        let run = snap.runs.get(&card.key);
        let mine = card.assignees.iter().any(|a| a.id == me.id);
        let mut waiting: Vec<(WaitingKind, String)> = vec![];
        if let Some(r) = run.filter(|r| r.status == AgentStatus::WaitingOnMe) {
            match &r.wait {
                Some(AgentWait::PlanApproval { revision }) => waiting.push((WaitingKind::PlanApproval, format!("Robodev's plan (revision {revision}) waits for your approval."))),
                Some(AgentWait::Question { text }) => waiting.push((WaitingKind::AgentQuestion, format!("Robodev asks: {text}"))),
                Some(AgentWait::SignOff { what, .. }) => waiting.push((WaitingKind::SignOff, format!("Robodev waits for your sign-off ({what})."))),
                None => {}
            }
        }
        let pr = ws.and_then(|w| w.pull_request.clone());
        if let Some(w) = ws {
            if w.update_in_progress && !w.conflicts.is_empty() {
                waiting.push((WaitingKind::Conflicts, format!("Update from main stopped on {} conflicting file{}.", w.conflicts.len(), if w.conflicts.len() == 1 { "" } else { "s" })));
            }
        }
        if let Some(p) = pr.as_ref().filter(|p| p.state == PullRequestState::Open) {
            if p.checks == ChecksState::Fail {
                waiting.push((WaitingKind::ChecksFailing, format!("Checks fail on pull request #{}.", p.number)));
            }
            if p.review == ReviewState::ChangesRequested {
                waiting.push((WaitingKind::ChangesRequested, format!("Changes were requested on pull request #{}.", p.number)));
            }
        }
        let reviewer = card.custom_fields.iter().any(|(k, v)| k.to_lowercase().contains("reviewer") && mentions(v, me));
        if reviewer && !mine && (card.pr_url.is_some() || run.is_some_and(|r| r.pr_url.is_some())) {
            waiting.push((WaitingKind::ReviewRequested, "A review is waiting for you.".into()));
        }
        // A variant is waiting to be kept or discarded.
        for v in workspaces.iter().filter(|v| v.kind == WorkspaceKind::Variant && ws.is_some_and(|w| v.parent.as_deref() == Some(w.id.as_str()))) {
            if threads.iter().any(|t| t.variant_of.as_deref() == ws.map(|w| w.id.as_str()) && t.workspace == v.id) {
                waiting.push((WaitingKind::VariantToKeep, format!("The variant \"{}\" is ready to keep or discard.", v.title)));
            }
        }
        waiting.sort_by_key(|(k, _)| order(*k));
        for (kind, text) in &waiting {
            out.waiting.push(Waiting { card: Some(card.key.clone()), workspace: ws.map(|w| w.id.clone()), kind: *kind, text: text.clone() });
        }
        out.cards.push(OverviewCard {
            key: card.key.clone(),
            title: card.title.clone(),
            column: ov.column(&card.column_id).map(|c| c.title.clone()).unwrap_or_default(),
            group: ov.group_of(card),
            assignees: card.assignees.iter().map(|a| a.name.clone()).collect(),
            mine,
            priority: card.priority.clone(),
            workspace: ws.map(ws_state),
            pull_request: pr,
            agent: run.map(|r| AgentState { status: r.status, text: r.status_text.clone() }),
            threads: thread_refs(threads, ws.map(|w| w.id.as_str()), run),
            waiting: waiting.iter().map(|(k, _)| *k).collect(),
        });
    }
    for w in workspaces.iter().filter(|w| w.kind == WorkspaceKind::Scratch) {
        if w.update_in_progress && !w.conflicts.is_empty() {
            out.waiting.push(Waiting { card: None, workspace: Some(w.id.clone()), kind: WaitingKind::Conflicts, text: format!("Update from main stopped on {} conflicting file(s) in \"{}\".", w.conflicts.len(), w.title) });
        }
        out.other_workspaces.push(ws_state(w));
    }
    out.waiting.sort_by(|a, b| order(a.kind).cmp(&order(b.kind)).then(a.card.cmp(&b.card)));
    out
}

// ───────────────────────────── grouping, search, filters ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupBy {
    Column,
    StatusGroup,
    Assignee,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filter {
    pub search: Option<String>,
    pub mine: bool,
    pub has_workspace: bool,
    pub waiting_only: bool,
    pub agent: Option<AgentStatus>,
    pub column: Option<String>,
}

pub fn filter<'a>(o: &'a Overview, f: &Filter) -> Vec<&'a OverviewCard> {
    o.cards
        .iter()
        .filter(|c| f.search.as_deref().is_none_or(|s| c.title.to_lowercase().contains(&s.to_lowercase()) || c.key.eq_ignore_ascii_case(s) || c.assignees.iter().any(|a| a.to_lowercase().contains(&s.to_lowercase()))))
        .filter(|c| !f.mine || c.mine)
        .filter(|c| !f.has_workspace || c.workspace.is_some())
        .filter(|c| !f.waiting_only || !c.waiting.is_empty())
        .filter(|c| f.agent.is_none_or(|a| c.agent.as_ref().is_some_and(|s| s.status == a)))
        .filter(|c| f.column.as_deref().is_none_or(|col| c.column.eq_ignore_ascii_case(col)))
        .collect()
}

/// Groups in board order (columns, status groups) or by name (assignees; "Unassigned" last).
pub fn group<'a>(cards: &[&'a OverviewCard], by: GroupBy, columns: &[Column]) -> Vec<(String, Vec<&'a OverviewCard>)> {
    let mut groups: Vec<(String, Vec<&OverviewCard>)> = match by {
        GroupBy::Column => columns.iter().map(|c| (c.title.clone(), vec![])).collect(),
        GroupBy::StatusGroup => [StatusGroup::Todo, StatusGroup::InProgress, StatusGroup::Done].iter().map(|g| (g.label().to_string(), vec![])).collect(),
        GroupBy::Assignee => vec![],
    };
    for c in cards {
        let names: Vec<String> = match by {
            GroupBy::Column => vec![c.column.clone()],
            GroupBy::StatusGroup => vec![c.group.unwrap_or_default().label().to_string()],
            GroupBy::Assignee if c.assignees.is_empty() => vec!["Unassigned".into()],
            GroupBy::Assignee => c.assignees.clone(),
        };
        for n in names {
            match groups.iter_mut().find(|(g, _)| *g == n) {
                Some((_, v)) => v.push(c),
                None => groups.push((n, vec![c])),
            }
        }
    }
    if by == GroupBy::Assignee {
        groups.sort_by(|a, b| (a.0 == "Unassigned").cmp(&(b.0 == "Unassigned")).then(a.0.cmp(&b.0)));
    }
    groups.into_iter().filter(|(_, v)| !v.is_empty()).collect()
}

// ───────────────────────────── without Boards ─────────────────────────────

/// One workspace as a row of the Boards-free Overview.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LocalRow {
    /// The work item key: the ticket when there is one, else the workspace id.
    pub key: String,
    pub title: String,
    pub kind: String,
    pub ticket: Option<String>,
    pub parent: Option<String>,
    pub state: WorkspaceState,
    pub pull_request: Option<PullRequest>,
    pub threads: Vec<ThreadRef>,
    pub waiting: Vec<WaitingKind>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LocalWaiting {
    pub kind: WaitingKind,
    pub key: String,
    pub workspace: String,
    pub text: String,
    /// The approval to release, for `AgentApproval`.
    pub approval: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct LocalOverview {
    pub rows: Vec<LocalRow>,
    pub waiting: Vec<LocalWaiting>,
}

/// The key of a workspace's work item (and of its folder under `.pyro-studio/work/`, upper-cased).
pub fn local_key(w: &Workspace) -> String {
    w.ticket.clone().unwrap_or_else(|| w.id.clone())
}

/// Overview without a board: every non-base workspace with its state, and what waits for the
/// person that needs no Boards (conflicts, failing checks, requested changes, variants to keep,
/// agent approvals).
pub fn build_local_overview(workspaces: &[Workspace], threads: &[ThreadInfo], approvals: &[crate::assistant::actions::Approval]) -> LocalOverview {
    let mut out = LocalOverview::default();
    for w in workspaces.iter().filter(|w| w.kind != WorkspaceKind::Base) {
        let key = local_key(w);
        let mut waiting: Vec<(WaitingKind, String, Option<String>)> = vec![];
        if w.update_in_progress && !w.conflicts.is_empty() {
            waiting.push((WaitingKind::Conflicts, format!("Update from main stopped on {} conflicting file{} in \"{}\".", w.conflicts.len(), if w.conflicts.len() == 1 { "" } else { "s" }, w.title), None));
        }
        if let Some(p) = w.pull_request.as_ref().filter(|p| p.state == PullRequestState::Open) {
            if p.checks == ChecksState::Fail {
                waiting.push((WaitingKind::ChecksFailing, format!("Checks fail on pull request #{} (\"{}\").", p.number, w.title), None));
            }
            if p.review == ReviewState::ChangesRequested {
                waiting.push((WaitingKind::ChangesRequested, format!("Changes were requested on pull request #{} (\"{}\").", p.number, w.title), None));
            }
        }
        if w.kind == WorkspaceKind::Variant && w.parent.is_some() && threads.iter().any(|t| t.variant_of.is_some() && t.workspace == w.id) {
            waiting.push((WaitingKind::VariantToKeep, format!("The variant \"{}\" is ready to keep or discard.", w.title), None));
        }
        for t in threads.iter().filter(|t| t.workspace == w.id) {
            for a in approvals.iter().filter(|a| a.thread == t.id) {
                waiting.push((WaitingKind::AgentApproval, format!("The agent in \"{}\" wants to {}.", w.title, a.description.trim_end_matches('.').to_lowercase_first()), Some(a.id.clone())));
            }
        }
        waiting.sort_by_key(|(k, _, _)| order(*k));
        for (kind, text, approval) in &waiting {
            out.waiting.push(LocalWaiting { kind: *kind, key: key.clone(), workspace: w.id.clone(), text: text.clone(), approval: approval.clone() });
        }
        out.rows.push(LocalRow {
            key,
            title: w.title.clone(),
            kind: match w.kind { WorkspaceKind::Ticket => "ticket", WorkspaceKind::Scratch => "scratch", WorkspaceKind::Variant => "variant", WorkspaceKind::Base => "base" }.into(),
            ticket: w.ticket.clone(),
            parent: w.parent.clone(),
            state: ws_state(w),
            pull_request: w.pull_request.clone(),
            threads: thread_refs(threads, Some(w.id.as_str()), None),
            waiting: waiting.iter().map(|(k, _, _)| *k).collect(),
        });
    }
    out.waiting.sort_by_key(|w| order(w.kind));
    out
}

trait LowerFirst {
    fn to_lowercase_first(&self) -> String;
}

impl LowerFirst for str {
    fn to_lowercase_first(&self) -> String {
        let mut c = self.chars();
        c.next().map(|f| f.to_lowercase().collect::<String>() + c.as_str()).unwrap_or_default()
    }
}
