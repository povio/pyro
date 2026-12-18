//! Cards move with the buttons. The mapping from a Studio action to card changes is data
//! (`MoveConfig`, per board, by status group); `plan_move` turns it into the changes for one
//! card (pure, so a dry run is the same code), `apply_plan` performs them and keeps what is
//! needed to undo.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::api::{BoardsApi, BoardsError};
use super::model::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    StartWork,
    Share,
    /// Sign off (merged).
    SignOff,
    Park,
    Resume,
    Discard,
}

impl Trigger {
    pub fn parse(s: &str) -> Option<Trigger> {
        Some(match s {
            "start_work" => Trigger::StartWork,
            "share" => Trigger::Share,
            "sign_off" => Trigger::SignOff,
            "park" => Trigger::Park,
            "resume" => Trigger::Resume,
            "discard" => Trigger::Discard,
            _ => return None,
        })
    }
}

/// Where a card goes: a column of `group`; `prefer` are words that pick among several columns
/// of the group by title ("review" picks "In review"). With no match the card stays if it is in
/// the group already, else goes to the group's first column.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub group: StatusGroup,
    #[serde(default)]
    pub prefer: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveRule {
    pub trigger: Trigger,
    /// None: the column does not change.
    pub to: Option<Target>,
    #[serde(default)]
    pub assign_me: bool,
    #[serde(default)]
    pub link_branch: bool,
    #[serde(default)]
    pub link_pr: bool,
    /// Clears the branch and pull request links.
    #[serde(default)]
    pub unlink: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveConfig {
    /// The off switch.
    pub enabled: bool,
    /// The person allowed Studio to move cards on this board (asked once).
    pub consent: bool,
    pub rules: Vec<MoveRule>,
}

impl Default for MoveConfig {
    fn default() -> Self {
        let to = |g: StatusGroup, p: &[&str]| Some(Target { group: g, prefer: p.iter().map(|s| s.to_string()).collect() });
        MoveConfig {
            enabled: true,
            consent: false,
            rules: vec![
                MoveRule { trigger: Trigger::StartWork, to: to(StatusGroup::InProgress, &["progress", "doing"]), assign_me: true, link_branch: true, link_pr: false, unlink: false },
                MoveRule { trigger: Trigger::Share, to: to(StatusGroup::InProgress, &["review"]), assign_me: false, link_branch: false, link_pr: true, unlink: false },
                MoveRule { trigger: Trigger::SignOff, to: to(StatusGroup::Done, &[]), assign_me: false, link_branch: false, link_pr: false, unlink: false },
                MoveRule { trigger: Trigger::Park, to: to(StatusGroup::Todo, &["paused", "on hold"]), assign_me: false, link_branch: false, link_pr: false, unlink: false },
                MoveRule { trigger: Trigger::Resume, to: to(StatusGroup::InProgress, &["progress", "doing"]), assign_me: false, link_branch: false, link_pr: false, unlink: false },
                MoveRule { trigger: Trigger::Discard, to: None, assign_me: false, link_branch: false, link_pr: false, unlink: true },
            ],
        }
    }
}

/// What the workspace knows that a move may link.
#[derive(Clone, Debug, Default)]
pub struct MoveContext {
    pub me: Member,
    pub branch: Option<String>,
    pub pr_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PlannedChange {
    Column { from_id: String, from: String, to_id: String, to: String },
    Assign { person: Member },
    /// Sets (or with `to` None clears) a custom property that holds a link.
    Field { field: String, field_name: String, from: Option<Value>, to: Option<Value> },
    /// The board has no property for the link: Studio says it in a comment instead.
    Comment { html: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MovePlan {
    pub board: String,
    pub card: String,
    pub trigger: Trigger,
    pub changes: Vec<PlannedChange>,
}

impl MovePlan {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// One line per change, in plain words.
    pub fn describe(&self) -> Vec<String> {
        self.changes
            .iter()
            .map(|c| match c {
                PlannedChange::Column { from, to, .. } => format!("Move {} from \"{from}\" to \"{to}\"", self.card),
                PlannedChange::Assign { person } => format!("Assign {} to {}", person.name, self.card),
                PlannedChange::Field { field_name, to: Some(v), .. } => format!("Set {field_name} on {} to {}", self.card, v.as_str().unwrap_or("?")),
                PlannedChange::Field { field_name, to: None, .. } => format!("Clear {field_name} on {}", self.card),
                PlannedChange::Comment { .. } => format!("Comment on {}", self.card),
            })
            .collect()
    }
}

/// The column a target picks for a card now in `current`.
pub fn resolve_target<'a>(overview: &'a BoardOverview, current: &str, t: &Target) -> Option<&'a Column> {
    let mut cols: Vec<&Column> = overview.columns.iter().filter(|c| c.status_group == t.group).collect();
    cols.sort_by_key(|c| c.position);
    for word in &t.prefer {
        let w = word.to_lowercase();
        if let Some(c) = cols.iter().find(|c| c.title.to_lowercase().contains(&w)) {
            return Some(c);
        }
    }
    if cols.iter().any(|c| c.id == current) {
        return overview.column(current);
    }
    cols.first().copied()
}

fn find_field<'a>(o: &'a BoardOverview, words: &[&str]) -> Option<&'a FieldDef> {
    o.fields.iter().find(|f| {
        let n = f.name.to_lowercase();
        words.iter().any(|w| n == *w)
    })
}

pub fn plan_move(config: &MoveConfig, overview: &BoardOverview, card: &Card, trigger: Trigger, ctx: &MoveContext) -> MovePlan {
    let mut plan = MovePlan { board: overview.board.key.clone(), card: card.key.clone(), trigger, changes: vec![] };
    let Some(rule) = config.rules.iter().find(|r| r.trigger == trigger) else { return plan };
    if let Some(t) = &rule.to {
        if let Some(col) = resolve_target(overview, &card.column_id, t) {
            if col.id != card.column_id {
                let from = overview.column(&card.column_id).map(|c| c.title.clone()).unwrap_or_default();
                plan.changes.push(PlannedChange::Column { from_id: card.column_id.clone(), from, to_id: col.id.clone(), to: col.title.clone() });
            }
        }
    }
    if rule.assign_me && !ctx.me.id.is_empty() && !card.assignees.iter().any(|a| a.id == ctx.me.id) {
        plan.changes.push(PlannedChange::Assign { person: ctx.me.clone() });
    }
    let links = [(rule.link_branch, ctx.branch.as_deref(), "Branch", &["branch"][..], "branch"), (rule.link_pr, ctx.pr_url.as_deref(), "Pull request", &["pull request", "pr"][..], "pull request")];
    for (on, value, label, names, word) in links {
        let Some(v) = value.filter(|_| on) else { continue };
        match find_field(overview, names) {
            Some(f) => {
                let from = card.custom_fields.get(&f.name).cloned();
                if from.as_ref().and_then(|x| x.as_str()) != Some(v) {
                    plan.changes.push(PlannedChange::Field { field: f.id.clone(), field_name: f.name.clone(), from, to: Some(json!(v)) });
                }
            }
            None => plan.changes.push(PlannedChange::Comment { html: format!("<p>Studio linked the {word}: <code>{}</code> ({label})</p>", v.replace('<', "&lt;")) }),
        }
    }
    if rule.unlink {
        for names in [&["branch"][..], &["pull request", "pr"][..]] {
            if let Some(f) = find_field(overview, names) {
                if let Some(from) = card.custom_fields.get(&f.name).filter(|v| !v.is_null() && v.as_str() != Some("")) {
                    plan.changes.push(PlannedChange::Field { field: f.id.clone(), field_name: f.name.clone(), from: Some(from.clone()), to: None });
                }
            }
        }
    }
    plan
}

/// What `apply_plan` did, and how to take it back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MoveRecord {
    pub id: u64,
    pub plan: MovePlan,
    pub at_ms: u64,
    pub undone: bool,
    /// Changes the API cannot take back (assignment, comments).
    pub not_undoable: Vec<String>,
}

pub fn apply_plan(api: &dyn BoardsApi, plan: &MovePlan) -> Result<(), BoardsError> {
    for c in &plan.changes {
        match c {
            PlannedChange::Column { to_id, .. } => {
                api.update_card(&plan.card, &CardUpdate { column_id: Some(to_id.clone()), ..CardUpdate::default() })?;
            }
            PlannedChange::Assign { person } => {
                api.update_card(&plan.card, &CardUpdate { assignees: Some(vec![person.id.clone()]), ..CardUpdate::default() })?;
            }
            PlannedChange::Field { field, to, .. } => api.set_field_value(&plan.card, field, to.clone().unwrap_or(Value::Null))?,
            PlannedChange::Comment { html } => {
                api.create_comment(&plan.card, html, None)?;
            }
        }
    }
    Ok(())
}

/// Takes back what can be taken back; returns what could not.
pub fn undo_plan(api: &dyn BoardsApi, plan: &MovePlan) -> Result<Vec<String>, BoardsError> {
    let mut left = vec![];
    for c in plan.changes.iter().rev() {
        match c {
            PlannedChange::Column { from_id, .. } => {
                api.update_card(&plan.card, &CardUpdate { column_id: Some(from_id.clone()), ..CardUpdate::default() })?;
            }
            PlannedChange::Field { field, from, .. } => api.set_field_value(&plan.card, field, from.clone().unwrap_or(Value::Null))?,
            PlannedChange::Assign { person } => left.push(format!("{} stays assigned (unassigning is a manual step).", person.name)),
            PlannedChange::Comment { .. } => left.push("The comment stays on the card.".into()),
        }
    }
    Ok(left)
}
