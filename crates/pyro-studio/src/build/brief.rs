//! `brief.md`: the problem, acceptance criteria (a checklist), what is out of scope, and links
//! to States and flows. Seeded from the card description and kept in step with it: either side
//! may change; when both did since the last sync it is a conflict the person resolves.
//!
//! ```text
//! # PYRO-1: Pricing page: annual toggle
//!
//! ## Problem
//! People cannot see the annual price.
//!
//! ## Acceptance criteria
//! - [ ] Toggle switches monthly and annual
//! - [x] Annual shows 20% off
//!
//! ## Out of scope
//! - Coupons
//!
//! ## Links
//! - state: pricing-annual
//! - flow: checkout
//! ```

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::boards::api::{BoardsApi, BoardsError};
use crate::boards::model::Card;

use super::{sha_hex, work_dir, write_atomic};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Criterion {
    pub text: String,
    pub done: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtraSection {
    pub title: String,
    pub lines: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Brief {
    pub title: String,
    pub problem: String,
    pub criteria: Vec<Criterion>,
    pub out_of_scope: Vec<String>,
    /// `state: <id>`, `flow: <id>`, or any URL.
    pub links: Vec<String>,
    /// Sections of the card description Studio does not know, kept as they are.
    pub extra: Vec<ExtraSection>,
}

// ───────────────────────────── html ─────────────────────────────

#[derive(Debug, PartialEq)]
enum Block {
    Heading(String),
    Para(String),
    Item(String),
}

fn decode(s: &str) -> String {
    s.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&")
}

fn encode(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Block-level text of a description: headings, paragraphs and list items; inline tags dropped.
fn blocks(html: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut cur: Option<(char, String)> = None;
    let mut rest = html;
    while let Some(i) = rest.find('<') {
        if let Some((_, buf)) = cur.as_mut() {
            buf.push_str(&rest[..i]);
        }
        let Some(j) = rest[i..].find('>') else { break };
        let tag = rest[i + 1..i + j].trim().to_lowercase();
        rest = &rest[i + j + 1..];
        let (closing, name) = match tag.strip_prefix('/') {
            Some(n) => (true, n.trim().to_string()),
            None => (false, tag.split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("").to_string()),
        };
        let kind = match name.as_str() {
            "h1" | "h2" | "h3" | "h4" => 'h',
            "p" => 'p',
            "li" => 'l',
            _ => ' ',
        };
        if kind == ' ' {
            if name == "br" {
                if let Some((_, b)) = cur.as_mut() {
                    b.push(' ');
                }
            }
            continue;
        }
        if closing {
            if let Some((k, b)) = cur.take() {
                let t = decode(b.trim());
                if !t.is_empty() {
                    out.push(match k {
                        'h' => Block::Heading(t),
                        'l' => Block::Item(t),
                        _ => Block::Para(t),
                    });
                }
            }
        } else {
            cur = Some((kind, String::new()));
        }
    }
    if let Some((_, b)) = cur.take() {
        let t = decode(b.trim());
        if !t.is_empty() {
            out.push(Block::Para(t));
        }
    }
    if out.is_empty() && !html.trim().is_empty() && !html.contains('<') {
        out.push(Block::Para(decode(html.trim())));
    }
    out
}

fn section_of(title: &str) -> &'static str {
    let t = title.to_lowercase();
    if t.starts_with("problem") {
        "problem"
    } else if t.starts_with("acceptance") {
        "criteria"
    } else if t.starts_with("out of scope") {
        "scope"
    } else if t.starts_with("links") {
        "links"
    } else {
        "extra"
    }
}

impl Brief {
    pub fn from_card(card: &Card) -> Brief {
        let mut b = Brief::from_html(&card.description_html);
        b.title = format!("{}: {}", card.key, card.title);
        b
    }

    pub fn from_html(html: &str) -> Brief {
        let mut b = Brief::default();
        let mut section = "problem";
        let mut extra_title = String::new();
        for block in blocks(html) {
            match block {
                Block::Heading(t) => {
                    section = section_of(&t);
                    if section == "extra" {
                        extra_title = t.clone();
                        b.extra.push(ExtraSection { title: t, lines: vec![] });
                    }
                }
                Block::Para(t) | Block::Item(t) => match section {
                    "problem" => {
                        if !b.problem.is_empty() {
                            b.problem.push('\n');
                        }
                        b.problem.push_str(&t);
                    }
                    "criteria" => b.criteria.push(Criterion { text: t.trim_start_matches("[ ]").trim_start_matches("[x]").trim().to_string(), done: t.starts_with("[x]") }),
                    "scope" => b.out_of_scope.push(t),
                    "links" => b.links.push(t),
                    _ => {
                        if let Some(e) = b.extra.iter_mut().rev().find(|e| e.title == extra_title) {
                            e.lines.push(t);
                        }
                    }
                },
            }
        }
        b
    }

    /// The description Boards stores: HTML. Done flags stay local.
    pub fn to_html(&self) -> String {
        let list = |items: Vec<&String>| format!("<ul>{}</ul>", items.iter().map(|i| format!("<li>{}</li>", encode(i))).collect::<String>());
        let mut h = String::new();
        if !self.problem.is_empty() {
            h.push_str("<h2>Problem</h2>");
            for l in self.problem.lines() {
                h.push_str(&format!("<p>{}</p>", encode(l)));
            }
        }
        if !self.criteria.is_empty() {
            h.push_str("<h2>Acceptance criteria</h2>");
            h.push_str(&list(self.criteria.iter().map(|c| &c.text).collect()));
        }
        if !self.out_of_scope.is_empty() {
            h.push_str("<h2>Out of scope</h2>");
            h.push_str(&list(self.out_of_scope.iter().collect()));
        }
        if !self.links.is_empty() {
            h.push_str("<h2>Links</h2>");
            h.push_str(&list(self.links.iter().collect()));
        }
        for e in &self.extra {
            h.push_str(&format!("<h2>{}</h2>", encode(&e.title)));
            for l in &e.lines {
                h.push_str(&format!("<p>{}</p>", encode(l)));
            }
        }
        h
    }

    pub fn to_markdown(&self) -> String {
        let mut m = format!("# {}\n", self.title);
        let mut sec = |title: &str, body: String| {
            if !body.is_empty() {
                m.push_str(&format!("\n## {title}\n{body}"));
            }
        };
        sec("Problem", if self.problem.is_empty() { String::new() } else { format!("{}\n", self.problem) });
        sec("Acceptance criteria", self.criteria.iter().map(|c| format!("- [{}] {}\n", if c.done { 'x' } else { ' ' }, c.text)).collect());
        sec("Out of scope", self.out_of_scope.iter().map(|i| format!("- {i}\n")).collect());
        sec("Links", self.links.iter().map(|i| format!("- {i}\n")).collect());
        for e in &self.extra {
            sec(&e.title, e.lines.iter().map(|l| format!("{l}\n")).collect());
        }
        m
    }

    pub fn from_markdown(text: &str) -> Brief {
        let mut b = Brief::default();
        let mut section = "problem";
        for line in text.lines() {
            if let Some(t) = line.strip_prefix("# ") {
                b.title = t.trim().into();
            } else if let Some(t) = line.strip_prefix("## ") {
                section = section_of(t);
                if section == "extra" {
                    b.extra.push(ExtraSection { title: t.trim().into(), lines: vec![] });
                }
            } else if line.trim().is_empty() {
                continue;
            } else {
                let item = line.trim_start().strip_prefix("- ").map(str::trim);
                match section {
                    "problem" => {
                        if !b.problem.is_empty() {
                            b.problem.push('\n');
                        }
                        b.problem.push_str(line.trim());
                    }
                    "criteria" => {
                        let t = item.unwrap_or(line.trim());
                        let (done, t) = match t.strip_prefix("[x] ").or_else(|| t.strip_prefix("[X] ")) {
                            Some(r) => (true, r),
                            None => (false, t.strip_prefix("[ ] ").unwrap_or(t)),
                        };
                        b.criteria.push(Criterion { text: t.trim().into(), done });
                    }
                    "scope" => b.out_of_scope.push(item.unwrap_or(line.trim()).into()),
                    "links" => b.links.push(item.unwrap_or(line.trim()).into()),
                    _ => {
                        if let Some(e) = b.extra.last_mut() {
                            e.lines.push(line.trim().into());
                        }
                    }
                }
            }
        }
        b
    }

    /// What two briefs are compared by: the text, not the ticks.
    fn canon(&self) -> String {
        let mut c = self.clone();
        c.title.clear();
        for k in &mut c.criteria {
            k.done = false;
        }
        sha_hex(&c.to_html())
    }

    pub fn state_ids(&self) -> Vec<String> {
        self.links.iter().filter_map(|l| l.strip_prefix("state:")).map(|s| s.trim().to_string()).collect()
    }
}

// ───────────────────────────── sync ─────────────────────────────

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SyncState {
    /// Hash of the brief (as html) both sides had at the last sync.
    synced: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SyncOutcome {
    /// Nothing differs.
    InSync,
    /// `brief.md` did not exist: written from the card.
    Seeded,
    /// Only the file changed: the card now has it.
    Pushed,
    /// Only the card changed: `brief.md` now has it.
    Pulled,
    /// Both changed since the last sync; nothing was written.
    Conflict { ours: Box<Brief>, theirs: Box<Brief> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// Keep the file; the card gets it.
    Mine,
    /// Take the card; the file gets it.
    Theirs,
}

fn brief_file(worktree: &Path, key: &str) -> std::path::PathBuf {
    work_dir(worktree, key).join("brief.md")
}

fn sync_file(worktree: &Path, key: &str) -> std::path::PathBuf {
    work_dir(worktree, key).join("brief.sync.json")
}

pub fn read_brief(worktree: &Path, key: &str) -> Option<Brief> {
    std::fs::read_to_string(brief_file(worktree, key)).ok().map(|t| Brief::from_markdown(&t))
}

pub fn write_brief(worktree: &Path, key: &str, b: &Brief) -> std::io::Result<()> {
    write_atomic(&brief_file(worktree, key), &b.to_markdown())
}

fn mark_synced(worktree: &Path, key: &str, b: &Brief) -> std::io::Result<()> {
    write_atomic(&sync_file(worktree, key), &serde_json::to_string_pretty(&SyncState { synced: b.canon() }).unwrap_or_default())
}

/// Keeps the done ticks of criteria that survive a pull.
fn keep_ticks(mut next: Brief, old: &Brief) -> Brief {
    for c in &mut next.criteria {
        c.done = old.criteria.iter().any(|o| o.done && o.text == c.text);
    }
    next
}

/// Brings `brief.md` and the card description in step. `card` is the card as Boards has it now.
pub fn sync_brief(api: &dyn BoardsApi, worktree: &Path, card: &Card) -> Result<SyncOutcome, BoardsError> {
    let io = |e: std::io::Error| BoardsError::Server { message: format!("Cannot write the brief: {e}") };
    let key = &card.key;
    let theirs = Brief::from_card(card);
    let Some(ours) = read_brief(worktree, key) else {
        write_brief(worktree, key, &theirs).map_err(io)?;
        mark_synced(worktree, key, &theirs).map_err(io)?;
        return Ok(SyncOutcome::Seeded);
    };
    let last: SyncState = std::fs::read_to_string(sync_file(worktree, key)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let (mine_changed, card_changed) = (ours.canon() != last.synced, theirs.canon() != last.synced);
    if ours.canon() == theirs.canon() {
        mark_synced(worktree, key, &ours).map_err(io)?;
        return Ok(SyncOutcome::InSync);
    }
    match (mine_changed, card_changed) {
        (true, true) => Ok(SyncOutcome::Conflict { ours: Box::new(ours), theirs: Box::new(theirs) }),
        (true, false) => {
            api.update_card(key, &crate::boards::model::CardUpdate { description_html: Some(ours.to_html()), ..Default::default() })?;
            mark_synced(worktree, key, &ours).map_err(io)?;
            Ok(SyncOutcome::Pushed)
        }
        (false, _) => {
            let next = keep_ticks(theirs, &ours);
            write_brief(worktree, key, &next).map_err(io)?;
            mark_synced(worktree, key, &next).map_err(io)?;
            Ok(SyncOutcome::Pulled)
        }
    }
}

/// Settles a conflict: `Mine` writes the file's brief to the card, `Theirs` the card's to the file.
pub fn resolve_brief(api: &dyn BoardsApi, worktree: &Path, card: &Card, side: Side) -> Result<(), BoardsError> {
    let io = |e: std::io::Error| BoardsError::Server { message: format!("Cannot write the brief: {e}") };
    let key = &card.key;
    match side {
        Side::Mine => {
            let ours = read_brief(worktree, key).unwrap_or_default();
            api.update_card(key, &crate::boards::model::CardUpdate { description_html: Some(ours.to_html()), ..Default::default() })?;
            mark_synced(worktree, key, &ours).map_err(io)
        }
        Side::Theirs => {
            let old = read_brief(worktree, key).unwrap_or_default();
            let next = keep_ticks(Brief::from_card(card), &old);
            write_brief(worktree, key, &next).map_err(io)?;
            mark_synced(worktree, key, &next).map_err(io)
        }
    }
}
