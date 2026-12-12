//! What the Swift shell sees of Build (UniFFI): work items, Brief, Plan, Compare, Map and the
//! chat timeline. Everything crosses as JSON text in the formats of `build::*`.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};

use crate::boards_ffi::{failed, from_action, from_boards, js, Boards, BoardsFfiError};
use crate::build::brief::{read_brief, resolve_brief, sync_brief, write_brief, Brief, Side, SyncOutcome};
use crate::build::chat::{read_events, record_event, send, timeline, LocalAsk, Recipient, StudioEvent};
use crate::build::compare::{compare, gather_evidence};
use crate::build::items::{local_work_item, start_item, thread_refs, work_item, workspace_of, workspace_of_key};
use crate::build::map::build_map;
use crate::build::plan::{read_plan, screen_prompt, sql_preview, write_plan, ChangePlan, DatabasePlan, QuickScreen};

#[derive(uniffi::Object)]
pub struct Build {
    boards: Arc<Boards>,
}

struct Ask(Arc<crate::assistant::AssistantCore>);

impl LocalAsk for Ask {
    fn ask(&self, thread: &str, text: &str) -> Result<(), String> {
        self.0.ask(thread, text, Default::default()).map_err(|e| e.message().to_string())
    }
}

impl Build {
    fn worktree(&self, project: &str, card: &str) -> Result<PathBuf, BoardsFfiError> {
        workspace_of_key(&self.boards.hub, project, card).and_then(|w| w.path).map(PathBuf::from).ok_or_else(|| failed("NoWorkspace", format!("Work on {card} has not started.")))
    }

    fn card(&self, project: &str, card: &str) -> Result<crate::boards::model::Card, BoardsFfiError> {
        let link = self.boards.hub.linked_board(project).ok_or_else(|| failed("NoBoard", "This project is not linked to a Boards board yet."))?;
        Ok(self.boards.hub.api.get_card(card).map_err(from_boards).map(|d| d.card).or_else(|e| {
            self.boards.hub.cache(&link.key).snapshot().and_then(|s| s.overview.card(card).cloned()).ok_or(e)
        })?)
    }
}

#[uniffi::export]
impl Build {
    #[uniffi::constructor]
    pub fn new(boards: Arc<Boards>) -> Arc<Build> {
        Arc::new(Build { boards })
    }

    /// The work items: the board's cards in progress or with a workspace, plus the workspaces no card
    /// shows (scratch, variants, tickets not on the board). Without a linked and loaded board only the
    /// workspaces: `[WorkItem]`, `card` says which are cards.
    pub fn items(&self, project: String) -> Result<String, BoardsFfiError> {
        let hub = &self.boards.hub;
        let threads = self.boards.core().map(|c| c.list_threads(Some(project.clone()))).unwrap_or_default();
        let snap = hub.linked_board(&project).and_then(|link| hub.cache(&link.key).snapshot());
        let mut items: Vec<_> = match &snap {
            Some(snap) => snap.overview.cards.iter().map(|c| work_item(hub, &project, &snap.overview, c, &snap.runs, &threads)).filter(|i| i.workspace.is_some() || i.group == Some(crate::boards::model::StatusGroup::InProgress)).collect(),
            None => vec![],
        };
        let wss = self.boards.workspaces().manager().list_workspaces(project.clone()).map_err(|e| failed("Workspace", e.message()))?;
        for w in wss.iter().filter(|w| w.kind != crate::workspace::WorkspaceKind::Base) {
            let key = crate::overview::local_key(w);
            // A workspace whose ticket matches a card is that card's work item already: one row, one folder key.
            if items.iter().any(|i| i.key.eq_ignore_ascii_case(&key) || i.workspace.as_deref() == Some(w.id.as_str())) {
                continue;
            }
            items.push(local_work_item(w, &threads));
        }
        Ok(js(&items))
    }

    /// Overview without a board: `{rows, waiting}` (see `overview::build_local_overview`).
    pub fn local_overview(&self, project: String) -> Result<String, BoardsFfiError> {
        let wss = self.boards.workspaces().manager().list_workspaces(project.clone()).map_err(|e| failed("Workspace", e.message()))?;
        let core = self.boards.core();
        let threads = core.as_ref().map(|c| c.list_threads(Some(project.clone()))).unwrap_or_default();
        let approvals = core.as_ref().map(|c| c.pending_approvals()).unwrap_or_default();
        Ok(js(&crate::overview::build_local_overview(&wss, &threads, &approvals)))
    }

    /// Start work on a card: workspace, seeded brief, card move (see `Boards.move_card` for `confirm`).
    pub fn start(&self, project: String, card: String, confirm_moves: bool) -> Result<String, BoardsFfiError> {
        let core = self.boards.core().ok_or_else(|| failed("Failed", "Connect the assistant first (Boards.attach)."))?;
        Ok(start_item(core.bus(), &self.boards.hub, &project, &card, confirm_moves).map_err(from_action)?.to_string())
    }

    /// Unified threads of the item: `[{kind: local|robodev, id, title, status, waiting}]`.
    pub fn threads(&self, project: String, card: String) -> Result<String, BoardsFfiError> {
        let ws = workspace_of_key(&self.boards.hub, &project, &card);
        let link = self.boards.hub.linked_board(&project);
        let run = link.and_then(|l| self.boards.hub.cache(&l.key).snapshot()).and_then(|s| s.runs.get(&card).cloned());
        let local = self.boards.core().map(|c| c.list_threads(Some(project.clone()))).unwrap_or_default();
        Ok(js(&thread_refs(&local, ws.as_ref().map(|w| w.id.as_str()), run.as_ref())))
    }

    // ───────── brief ─────────

    /// `{brief, markdown}`; None while there is no brief.
    pub fn brief(&self, project: String, card: String) -> Result<Option<String>, BoardsFfiError> {
        let dir = self.worktree(&project, &card)?;
        Ok(read_brief(&dir, &card).map(|b| json!({"brief": b, "markdown": b.to_markdown()}).to_string()))
    }

    /// Writes `brief.md` from the person's edit (markdown).
    pub fn save_brief(&self, project: String, card: String, markdown: String) -> Result<(), BoardsFfiError> {
        let dir = self.worktree(&project, &card)?;
        write_brief(&dir, &card, &Brief::from_markdown(&markdown)).map_err(|e| failed("Io", e))
    }

    /// Two-way sync with the card description: `{outcome: in_sync|seeded|pushed|pulled|conflict, ours?, theirs?}`.
    pub fn sync_brief(&self, project: String, card: String) -> Result<String, BoardsFfiError> {
        let dir = self.worktree(&project, &card)?;
        let c = self.card(&project, &card)?;
        let out = match sync_brief(self.boards.hub.api.as_ref(), &dir, &c).map_err(from_boards)? {
            SyncOutcome::InSync => json!({"outcome": "in_sync"}),
            SyncOutcome::Seeded => json!({"outcome": "seeded"}),
            SyncOutcome::Pushed => json!({"outcome": "pushed"}),
            SyncOutcome::Pulled => json!({"outcome": "pulled"}),
            SyncOutcome::Conflict { ours, theirs } => json!({"outcome": "conflict", "ours": ours, "theirs": theirs}),
        };
        Ok(out.to_string())
    }

    /// `side`: `mine` (the file wins, the card gets it) or `theirs`.
    pub fn resolve_brief(&self, project: String, card: String, side: String) -> Result<(), BoardsFfiError> {
        let dir = self.worktree(&project, &card)?;
        let c = self.card(&project, &card)?;
        let side = if side == "mine" { Side::Mine } else { Side::Theirs };
        resolve_brief(self.boards.hub.api.as_ref(), &dir, &c, side).map_err(from_boards)
    }

    // ───────── plan ─────────

    pub fn plan(&self, project: String, card: String) -> Result<Option<String>, BoardsFfiError> {
        Ok(read_plan(&self.worktree(&project, &card)?, &card).map(|p| js(&p)))
    }

    pub fn save_plan(&self, project: String, card: String, plan_json: String) -> Result<(), BoardsFfiError> {
        let dir = self.worktree(&project, &card)?;
        let plan: ChangePlan = serde_json::from_str(&plan_json).map_err(|e| failed("Invalid", e))?;
        write_plan(&dir, &plan).map_err(|e| failed("Io", e))
    }

    /// The migration for a database plan (`DatabasePlan` JSON), as SQL.
    pub fn sql_preview(&self, database_json: String) -> Result<String, BoardsFfiError> {
        let d: DatabasePlan = serde_json::from_str(&database_json).map_err(|e| failed("Invalid", e))?;
        Ok(sql_preview(&d))
    }

    /// The project's SQL dialect (`postgres`, `mysql`, `sqlite`).
    pub fn dialect(&self, project: String, card: String) -> Result<String, BoardsFfiError> {
        Ok(js(&crate::build::plan::detect_dialect(&self.worktree(&project, &card)?)).trim_matches('"').to_string())
    }

    /// The prompt that asks an agent to build a quick screen (`QuickScreen` JSON).
    pub fn quick_screen_prompt(&self, card: String, screen_json: String) -> Result<String, BoardsFfiError> {
        let s: QuickScreen = serde_json::from_str(&screen_json).map_err(|e| failed("Invalid", e))?;
        Ok(screen_prompt(&card, &s))
    }

    // ───────── compare, map ─────────

    /// Now, Planned, Built: `{verdicts, missing, extra, done, total}`. `passing_e2e` names the
    /// e2e plans that pass on this commit.
    pub fn compare(&self, project: String, card: String, passing_e2e: Vec<String>) -> Result<String, BoardsFfiError> {
        let dir = self.worktree(&project, &card)?;
        let plan = read_plan(&dir, &card).ok_or_else(|| failed("NoPlan", format!("{card} has no plan yet.")))?;
        let base = workspace_of_key(&self.boards.hub, &project, &card).map(|w| w.base).unwrap_or_else(|| "main".into());
        Ok(js(&compare(&plan, &gather_evidence(&dir, &base, passing_e2e))))
    }

    /// The app map of a workspace: `{detected_by, nodes, edges}`; `work_items` says who touches what.
    pub fn map(&self, project: String, workspace: String) -> Result<String, BoardsFfiError> {
        let manager = self.boards.workspaces().manager();
        let ws = manager.workspace(project.clone(), workspace).map_err(|e| failed("Workspace", e.message()))?;
        let root = ws.path.clone().map(PathBuf::from).ok_or_else(|| failed("Parked", "The workspace is parked."))?;
        let work: Vec<_> = manager
            .list_workspaces(project)
            .map_err(|e| failed("Workspace", e.message()))?
            .into_iter()
            .filter_map(|w| {
                let key = w.ticket.clone()?;
                let dir = PathBuf::from(w.path.clone()?);
                let ev = gather_evidence(&dir, &w.base, vec![]);
                Some((key.clone(), read_plan(&dir, &key), ev.changed_files))
            })
            .collect();
        Ok(js(&build_map(&root, &work)))
    }

    // ───────── chat ─────────

    /// The merged timeline: `[{at_ms, source: comment|local|robodev|studio, author, kind, text, thread, ref_id}]`.
    pub fn timeline(&self, project: String, card: String) -> Result<String, BoardsFfiError> {
        let hub = &self.boards.hub;
        // With a card: its comments and Robodev's run join in. Without one (no board, or work the board does not show) the
        // timeline is the local threads and Studio's events.
        let link = hub.linked_board(&project);
        let cache = link.as_ref().map(|l| hub.cache(&l.key));
        let detail = cache.as_ref().and_then(|c| c.detail(&card));
        let run = cache.as_ref().and_then(|c| c.snapshot()).and_then(|s| s.runs.get(&card).cloned());
        let ws = workspace_of_key(hub, &project, &card);
        let local: Vec<_> = self.boards.core().map(|c| c.list_threads(Some(project.clone()))).unwrap_or_default().into_iter().filter(|t| ws.as_ref().is_some_and(|w| t.workspace == w.id)).collect();
        let events = ws.and_then(|w| w.path).map(|p| read_events(&PathBuf::from(p), &card)).unwrap_or_default();
        Ok(js(&timeline(&detail.unwrap_or_default(), run.as_ref(), &local, &events)))
    }

    /// `to_json`: `{"to":"local","thread":"..."}`, `{"to":"robodev"}` or `{"to":"comment"}`.
    pub fn send(&self, project: String, card: String, to_json: String, text: String) -> Result<String, BoardsFfiError> {
        let to: Recipient = serde_json::from_str(&to_json).map_err(|e| failed("Invalid", e))?;
        let core = self.boards.core().ok_or_else(|| failed("Failed", "Connect the assistant first (Boards.attach)."))?;
        let sent = send(self.boards.hub.api.as_ref(), &Ask(core), &card, &to, &text).map_err(from_boards)?;
        if let Some(link) = self.boards.hub.linked_board(&project) {
            let _ = self.boards.hub.cache(&link.key).refresh_card(&card);
        }
        Ok(js(&json!({"to": sent.to})))
    }

    /// Records something Studio did, for the timeline (`saved`, `shared`, `checks`, ...).
    pub fn record_event(&self, project: String, card: String, kind: String, text: String) -> Result<(), BoardsFfiError> {
        let dir = self.worktree(&project, &card)?;
        let at_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        record_event(&dir, &card, &StudioEvent { at_ms, kind, text }).map_err(|e| failed("Io", e))
    }
}

#[allow(dead_code)]
fn _unused(_: Value) {}
