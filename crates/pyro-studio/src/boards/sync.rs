//! The local copy of a board: one snapshot on disk, refreshed incrementally (only cards whose
//! `updatedAt` or agent status moved are fetched again), kept when Boards is unreachable, and
//! announced to a `BoardsListener`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::api::{BoardsApi, BoardsError};
use super::model::*;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub overview: BoardOverview,
    pub details: BTreeMap<String, CardDetail>,
    pub runs: BTreeMap<String, AgentRun>,
    pub fetched_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    New,
    Moved,
    Edited,
    Commented,
    AgentChanged,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardChange {
    pub key: String,
    pub kind: ChangeKind,
}

/// Hears about a board. Called on the thread that refreshed.
pub trait BoardsListener: Send + Sync {
    fn board_changed(&self, board: &str, changes: &[CardChange]);
    /// The connection went away (`online` false, with why) or came back.
    fn connection_changed(&self, online: bool, message: Option<String>);
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RefreshReport {
    pub changes: Vec<CardChange>,
    /// Cards fetched again (the incremental part).
    pub refetched: Vec<String>,
    pub offline: bool,
    pub error: Option<String>,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub struct BoardCache {
    file: PathBuf,
    board: String,
    api: Arc<dyn BoardsApi>,
    snap: RwLock<Option<Snapshot>>,
    online: AtomicBool,
    listener: Mutex<Option<Arc<dyn BoardsListener>>>,
}

impl BoardCache {
    /// `board` is the id or key; the snapshot lives in `<dir>/<board>.json`.
    pub fn open(dir: &Path, board: &str, api: Arc<dyn BoardsApi>) -> BoardCache {
        let file = dir.join(format!("{}.json", board.replace(['/', '\\'], "_")));
        let snap = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok());
        BoardCache { file, board: board.into(), api, snap: RwLock::new(snap), online: AtomicBool::new(true), listener: Mutex::new(None) }
    }

    pub fn set_listener(&self, l: Option<Arc<dyn BoardsListener>>) {
        *self.listener.lock().unwrap_or_else(|e| e.into_inner()) = l;
    }

    fn listener(&self) -> Option<Arc<dyn BoardsListener>> {
        self.listener.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn snapshot(&self) -> Option<Snapshot> {
        self.snap.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn is_online(&self) -> bool {
        self.online.load(Ordering::SeqCst)
    }

    pub fn api(&self) -> &Arc<dyn BoardsApi> {
        &self.api
    }

    fn save(&self, s: &Snapshot) {
        if let Some(dir) = self.file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.file.with_extension("tmp");
        if std::fs::write(&tmp, serde_json::to_vec(s).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.file);
        }
    }

    fn set_online(&self, online: bool, msg: Option<String>) {
        if self.online.swap(online, Ordering::SeqCst) != online {
            if let Some(l) = self.listener() {
                l.connection_changed(online, msg);
            }
        }
    }

    /// One incremental refresh. Never fails: trouble is in the report, and the old snapshot stays.
    pub fn refresh(&self) -> RefreshReport {
        let mut report = RefreshReport::default();
        let overview = match self.api.board_overview(&self.board) {
            Ok(o) => o,
            Err(e) => return self.trouble(report, e),
        };
        let old = self.snapshot().unwrap_or_default();
        let mut next = Snapshot { overview, details: BTreeMap::new(), runs: BTreeMap::new(), fetched_ms: now_ms() };
        for card in next.overview.cards.clone() {
            let prev = old.overview.card(&card.key);
            let unchanged = prev.is_some_and(|p| p.updated_at == card.updated_at && p.agent_status == card.agent_status && p.column_id == card.column_id) && old.details.contains_key(&card.key);
            if unchanged {
                next.details.insert(card.key.clone(), old.details[&card.key].clone());
                if let Some(r) = old.runs.get(&card.key) {
                    next.runs.insert(card.key.clone(), r.clone());
                }
                continue;
            }
            report.refetched.push(card.key.clone());
            match self.api.get_card(&card.key) {
                Ok(d) => {
                    next.details.insert(card.key.clone(), d);
                }
                Err(e) => return self.trouble(report, e),
            }
            if card.agent_status.is_some() {
                match self.api.agent_run(&card.key) {
                    Ok(Some(r)) => {
                        next.runs.insert(card.key.clone(), r);
                    }
                    Ok(None) => {}
                    Err(e) => return self.trouble(report, e),
                }
            }
            let kind = match prev {
                None => ChangeKind::New,
                Some(p) if p.column_id != card.column_id => ChangeKind::Moved,
                Some(p) if p.agent_status != card.agent_status => ChangeKind::AgentChanged,
                Some(_) => {
                    let (a, b) = (old.details.get(&card.key).map_or(0, |d| d.comments.len()), next.details[&card.key].comments.len());
                    if b > a { ChangeKind::Commented } else { ChangeKind::Edited }
                }
            };
            report.changes.push(CardChange { key: card.key.clone(), kind });
        }
        for p in &old.overview.cards {
            if next.overview.card(&p.key).is_none() {
                report.changes.push(CardChange { key: p.key.clone(), kind: ChangeKind::Removed });
            }
        }
        self.save(&next);
        *self.snap.write().unwrap_or_else(|e| e.into_inner()) = Some(next);
        self.set_online(true, None);
        if !report.changes.is_empty() {
            if let Some(l) = self.listener() {
                l.board_changed(&self.board, &report.changes);
            }
        }
        report
    }

    fn trouble(&self, mut report: RefreshReport, e: BoardsError) -> RefreshReport {
        report.offline = e.is_offline();
        report.error = Some(e.message());
        if report.offline {
            self.set_online(false, Some(e.message()));
        }
        report
    }

    /// Fetches one card again (after Studio changed it) and updates the snapshot.
    pub fn refresh_card(&self, key: &str) -> Result<CardDetail, BoardsError> {
        let d = self.api.get_card(key)?;
        let run = self.api.agent_run(key)?;
        let mut guard = self.snap.write().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = guard.as_mut() {
            if let Some(c) = s.overview.cards.iter_mut().find(|c| c.key == d.card.key) {
                *c = d.card.clone();
            }
            s.details.insert(d.card.key.clone(), d.clone());
            match run {
                Some(r) => {
                    s.runs.insert(d.card.key.clone(), r);
                }
                None => {
                    s.runs.remove(&d.card.key);
                }
            }
            self.save(s);
        }
        Ok(d)
    }

    /// A card as cached, else fetched.
    pub fn detail(&self, key: &str) -> Option<CardDetail> {
        if let Some(d) = self.snapshot().and_then(|s| s.details.get(key).cloned()) {
            return Some(d);
        }
        self.refresh_card(key).ok()
    }
}
