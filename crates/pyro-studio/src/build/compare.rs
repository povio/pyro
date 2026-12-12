//! Now, Planned, Built. Now is the base branch, Planned is Now with the plan applied, Built is
//! the workspace. For each plan change: is it built (commits touching the target, States that
//! exist, e2e plans passing)? And drift: things built that the plan does not mention, and
//! things planned that are not built.

use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use super::map::{detect_routes, Route};
use super::plan::{ChangeKind, ChangePlan, ChangeStatus, PlanChange};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitInfo {
    pub sha: String,
    pub subject: String,
    pub files: Vec<String>,
}

/// What the workspace shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    /// Files that differ from base: committed on the branch and not yet saved.
    pub changed_files: Vec<String>,
    pub commits: Vec<CommitInfo>,
    /// Text added on the branch (for database tables).
    pub added_text: String,
    /// State ids that exist in the workspace.
    pub states: Vec<String>,
    /// e2e plans that passed on this commit (names).
    pub passing_e2e: Vec<String>,
    pub routes: Vec<Route>,
}

fn git(dir: &Path, args: &[&str]) -> String {
    Command::new("git").current_dir(dir).env("GIT_OPTIONAL_LOCKS", "0").args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default()
}

/// Reads the evidence from git (`base...HEAD` plus uncommitted files) and from `.pyro-studio`.
pub fn gather_evidence(worktree: &Path, base: &str, passing_e2e: Vec<String>) -> Evidence {
    let range = format!("{base}..HEAD");
    let log = git(worktree, &["log", "--reverse", "--name-only", "--format=@@%h%x09%s", &range]);
    let mut commits: Vec<CommitInfo> = vec![];
    for line in log.lines() {
        if let Some(h) = line.strip_prefix("@@") {
            let (sha, subject) = h.split_once('\t').unwrap_or((h, ""));
            commits.push(CommitInfo { sha: sha.into(), subject: subject.into(), files: vec![] });
        } else if !line.trim().is_empty() {
            if let Some(c) = commits.last_mut() {
                c.files.push(line.trim().into());
            }
        }
    }
    let mut changed: Vec<String> = commits.iter().flat_map(|c| c.files.clone()).collect();
    for l in git(worktree, &["status", "--porcelain", "-uall"]).lines() {
        if l.len() > 3 {
            changed.push(l[3..].trim().trim_matches('"').to_string());
        }
    }
    changed.sort();
    changed.dedup();
    let diff = git(worktree, &["diff", "-U0", &format!("{base}...HEAD")]);
    let added_text: String = diff.lines().filter(|l| l.starts_with('+') && !l.starts_with("+++")).map(|l| format!("{}\n", &l[1..])).collect();
    let states = std::fs::read_dir(worktree.join(".pyro-studio/states")).into_iter().flatten().flatten().filter_map(|e| e.path().file_stem().map(|s| s.to_string_lossy().to_string())).collect();
    Evidence { changed_files: changed, commits, added_text, states, passing_e2e, routes: detect_routes(worktree) }
}

fn stem_of(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.split('.').next().unwrap_or(name).to_lowercase()
}

/// The files of the evidence that a change's target names.
fn files_for(change: &PlanChange, ev: &Evidence) -> Vec<String> {
    let t = change.target.trim();
    let tl = t.to_lowercase();
    let mut hit = vec![];
    for f in &ev.changed_files {
        let fl = f.to_lowercase();
        if f.starts_with(".pyro-studio/") {
            continue;
        }
        let matched = if t.starts_with('/') {
            ev.routes.iter().filter(|r| r.path == t).any(|r| r.file == *f)
                || (t != "/" && fl.contains(&t.trim_matches('/').to_lowercase()) && !fl.contains("node_modules"))
        } else if t.contains('/') || t.contains('.') {
            f == t || f.starts_with(&format!("{}/", t.trim_end_matches('/')))
        } else {
            stem_of(f) == tl || (change.kind == ChangeKind::Database && (fl.contains("migration") || fl.ends_with(".sql") || fl.contains("schema")) && ev.added_text.to_lowercase().contains(&tl))
        };
        if matched {
            hit.push(f.clone());
        }
    }
    hit
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub id: String,
    /// What the workspace shows: `Built` only with evidence.
    pub detected: ChangeStatus,
    pub declared: ChangeStatus,
    pub reasons: Vec<String>,
    pub commits: Vec<String>,
    pub files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extra {
    pub path: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compare {
    pub verdicts: Vec<Verdict>,
    /// Planned and not built: change ids.
    pub missing: Vec<String>,
    /// Built and not in the plan.
    pub extra: Vec<Extra>,
    pub done: u32,
    pub total: u32,
}

pub fn compare(plan: &ChangePlan, ev: &Evidence) -> Compare {
    let mut out = Compare { total: plan.changes.len() as u32, ..Compare::default() };
    let mut covered: Vec<String> = vec![];
    for c in &plan.changes {
        let files = files_for(c, ev);
        let mut reasons = vec![];
        let commits: Vec<String> = ev.commits.iter().filter(|k| k.files.iter().any(|f| files.contains(f))).map(|k| k.sha.clone()).collect();
        let mut evidence = !files.is_empty();
        if evidence {
            reasons.push(format!("{} changed ({} commit{})", files.join(", "), commits.len(), if commits.len() == 1 { "" } else { "s" }));
        }
        let state_id = c.target.strip_prefix("state:").map(String::from).or_else(|| c.states.first().cloned());
        if let Some(s) = state_id {
            if ev.states.contains(&s) {
                reasons.push(format!("State \"{s}\" exists"));
                evidence = true;
            }
        }
        for s in c.states.iter().filter(|s| ev.states.contains(s)) {
            reasons.push(format!("State \"{s}\" exists"));
            evidence = true;
        }
        if let Some(e) = ev.passing_e2e.iter().find(|e| e.to_lowercase().contains(&c.target.trim_matches('/').to_lowercase()) && !c.target.trim_matches('/').is_empty()) {
            reasons.push(format!("e2e plan \"{e}\" passes"));
        }
        covered.extend(files.iter().cloned());
        let detected = if evidence { ChangeStatus::Built } else if files.is_empty() && c.status == ChangeStatus::InProgress { ChangeStatus::InProgress } else { ChangeStatus::Planned };
        if !evidence && c.status == ChangeStatus::Built {
            reasons.push("Marked built, but nothing in the workspace shows it".into());
        }
        if detected != ChangeStatus::Built {
            out.missing.push(c.id.clone());
        } else {
            out.done += 1;
        }
        out.verdicts.push(Verdict { id: c.id.clone(), detected, declared: c.status, reasons, commits, files });
    }
    // Drift the other way: changed files no plan change accounts for.
    let accounted = |f: &str| {
        covered.iter().any(|c| c == f)
            || plan.screens.iter().any(|s| ev.routes.iter().any(|r| r.path == s.route && r.file == f))
            || plan.changes.iter().any(|c| c.kind == ChangeKind::Screen && ev.routes.iter().any(|r| r.path == c.target && r.file == f))
    };
    for f in &ev.changed_files {
        let noise = f.starts_with(".pyro-studio/") || f.ends_with(".lock") || f.ends_with("lock.json") || f.ends_with("bun.lockb") || f.contains("node_modules/") || f == "package.json";
        if !noise && !accounted(f) {
            let route = ev.routes.iter().find(|r| r.file == *f).map(|r| format!("Screen {} changed", r.path));
            out.extra.push(Extra { path: f.clone(), reason: route.unwrap_or_else(|| "Changed, and no plan change mentions it".into()) });
        }
    }
    out
}
