//! The Flow model (phase 10): a graph whose nodes are States and whose edges are links, "this
//! element, this action, leads to that State". Pure data (serde JSON), no I/O.
//!
//! ## File format (version 1)
//!
//! One JSON object per Flow at `<worktree>/.pyro-studio/flows/<id>.json`, fields in the order of
//! [`Flow`], pretty-printed, so a change is a reviewable diff. Example:
//!
//! ```json
//! {
//!   "version": 1,
//!   "id": "add-item",
//!   "name": "Add an item",
//!   "start": "home",
//!   "nodes": [
//!     { "state": "home", "x": 0.0, "y": 0.0 },
//!     { "state": "add-dialog", "x": 320.0, "y": 0.0 }
//!   ],
//!   "links": [
//!     {
//!       "id": "home-add",
//!       "from": "home",
//!       "to": "add-dialog",
//!       "element": { "role": "button", "name": "Add" },
//!       "action": "click",
//!       "steps_between": [ { "do": "wait" } ]
//!     }
//!   ]
//! }
//! ```
//!
//! A link is played from a fresh frame of `from`: the `action` is done on `element`, then
//! `steps_between` run (waits, follow-ups), then the page reached is compared with State `to`.
//! `action`: `click`, `submit` (Enter in the element), `press` (`value` is the key), `fill`
//! (`value` is the text), `hover`, `check`, `uncheck`. Cycles are allowed (a flow can loop back).

use std::collections::{BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use crate::states::model::{Step, Target};

pub const FORMAT_VERSION: u32 = 1;

fn version_one() -> u32 {
    FORMAT_VERSION
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

/// What a link does to its element.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    #[default]
    Click,
    /// Enter in the element (a form field), which submits its form.
    Submit,
    /// The key in `value`, at the element.
    Press,
    /// The text in `value`, replacing what the element holds.
    Fill,
    Hover,
    Check,
    Uncheck,
}

impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Action::Click => "click",
            Action::Submit => "submit",
            Action::Press => "press",
            Action::Fill => "fill",
            Action::Hover => "hover",
            Action::Check => "check",
            Action::Uncheck => "uncheck",
        }
    }

    pub fn parse(s: &str) -> Option<Action> {
        [Action::Click, Action::Submit, Action::Press, Action::Fill, Action::Hover, Action::Check, Action::Uncheck].into_iter().find(|a| a.name() == s)
    }
}

/// A State on the flow's canvas.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    /// The State's id.
    pub state: String,
    /// Where the node sits on the flow's graph (canvas units).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub x: f64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub y: f64,
    /// The user put the node here (by dragging it). A node that was not placed gets the automatic layered layout.
    #[serde(default, skip_serializing_if = "is_false")]
    pub placed: bool,
}

/// An edge: doing `action` at `element` in State `from` leads to State `to`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub id: String,
    pub from: String,
    pub to: String,
    pub element: Target,
    #[serde(default)]
    pub action: Action,
    /// The key (`press`) or the text (`fill`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// Run after the action, before the page is compared with `to`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps_between: Vec<Step>,
}

impl Link {
    /// "click button \"Add\"" for lists and events.
    pub fn describe(&self) -> String {
        let t = serde_json::to_string(&self.element).unwrap_or_default();
        match (&self.value, self.action) {
            (Some(v), Action::Press | Action::Fill) => format!("{} {v:?} at {t}", self.action.name()),
            _ => format!("{} {t}", self.action.name()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Flow {
    #[serde(default = "version_one")]
    pub version: u32,
    pub id: String,
    pub name: String,
    /// The node the flow starts at (a State id).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub start: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<Node>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Link>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
}

/// What is wrong with a flow.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum IssueKind {
    /// No start, or the start is not a node.
    NoStart,
    /// A node or link names a State that does not exist.
    DanglingState,
    /// A link's `from` or `to` is not one of the flow's nodes.
    DanglingNode,
    /// A node nothing leads to from the start.
    Unreachable,
    DuplicateNode,
    DuplicateLink,
    /// A `press` or `fill` link without a value, or a link whose element names nothing.
    BadLink,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Issue {
    pub kind: IssueKind,
    /// The node (State id) or link id it is about.
    pub subject: String,
    pub message: String,
}

impl Flow {
    pub fn new(id: &str, name: &str) -> Flow {
        Flow { version: FORMAT_VERSION, id: id.into(), name: name.into(), ..Flow::default() }
    }

    pub fn node(&self, state: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.state == state)
    }

    pub fn has_node(&self, state: &str) -> bool {
        self.node(state).is_some()
    }

    /// The links leaving `state`, in file order.
    pub fn out(&self, state: &str) -> Vec<&Link> {
        self.links.iter().filter(|l| l.from == state).collect()
    }

    /// Adds the node when the flow has none for `state`; the first node becomes the start.
    pub fn add_node(&mut self, state: &str, x: f64, y: f64) {
        if self.has_node(state) {
            return;
        }
        self.nodes.push(Node { state: state.into(), x, y, placed: false });
        if self.start.is_empty() {
            self.start = state.into();
        }
    }

    /// Moves a node on the canvas.
    pub fn place(&mut self, state: &str, x: f64, y: f64) -> bool {
        match self.nodes.iter_mut().find(|n| n.state == state) {
            Some(n) => {
                n.x = x;
                n.y = y;
                n.placed = true;
                true
            }
            None => false,
        }
    }

    /// Forgets where the user put the nodes: the canvas lays them out again.
    pub fn reset_layout(&mut self) {
        for n in &mut self.nodes {
            n.placed = false;
            n.x = 0.0;
            n.y = 0.0;
        }
    }

    /// Removes a node and the links that touch it; the start moves to the first node left.
    pub fn remove_node(&mut self, state: &str) {
        self.nodes.retain(|n| n.state != state);
        self.links.retain(|l| l.from != state && l.to != state);
        if self.start == state {
            self.start = self.nodes.first().map(|n| n.state.clone()).unwrap_or_default();
        }
    }

    /// Adds a link (both ends become nodes when they are not) and gives it an id when it has none.
    pub fn add_link(&mut self, mut link: Link) -> String {
        for state in [link.from.clone(), link.to.clone()] {
            if !self.has_node(&state) {
                let (x, y) = self.nodes.last().map_or((0.0, 0.0), |n| (n.x + 320.0, n.y));
                self.add_node(&state, x, y);
            }
        }
        if link.id.is_empty() || self.links.iter().any(|l| l.id == link.id) {
            let base = if link.id.is_empty() { format!("{}-{}", link.from, link.to) } else { link.id.clone() };
            let mut id = base.clone();
            let mut n = 2;
            while self.links.iter().any(|l| l.id == id) {
                id = format!("{base}-{n}");
                n += 1;
            }
            link.id = id;
        }
        let id = link.id.clone();
        self.links.push(link);
        id
    }

    pub fn remove_link(&mut self, id: &str) -> bool {
        let n = self.links.len();
        self.links.retain(|l| l.id != id);
        self.links.len() != n
    }

    /// The nodes reachable from the start, in breadth-first order (the start first).
    pub fn reachable(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut order = Vec::new();
        if self.start.is_empty() || !self.has_node(&self.start) {
            return order;
        }
        let mut queue = std::collections::VecDeque::from([self.start.clone()]);
        seen.insert(self.start.clone());
        while let Some(n) = queue.pop_front() {
            for l in self.out(&n) {
                if self.has_node(&l.to) && seen.insert(l.to.clone()) {
                    queue.push_back(l.to.clone());
                }
            }
            order.push(n);
        }
        order
    }

    /// Everything wrong with the flow. `states`: the ids of the States that exist.
    pub fn validate(&self, states: &BTreeSet<String>) -> Vec<Issue> {
        let mut out = Vec::new();
        let mut push = |kind, subject: &str, message: String| out.push(Issue { kind, subject: subject.to_owned(), message });
        if self.start.is_empty() || !self.has_node(&self.start) {
            push(IssueKind::NoStart, &self.start, if self.start.is_empty() { "The flow has no start.".into() } else { format!("The start {:?} is not a node of the flow.", self.start) });
        }
        let mut seen = HashSet::new();
        for n in &self.nodes {
            if !seen.insert(n.state.as_str()) {
                push(IssueKind::DuplicateNode, &n.state, format!("State {:?} is a node twice.", n.state));
            }
            if !states.contains(&n.state) {
                push(IssueKind::DanglingState, &n.state, format!("There is no State {:?}: it was deleted or renamed.", n.state));
            }
        }
        let mut ids = HashSet::new();
        for l in &self.links {
            if !ids.insert(l.id.as_str()) {
                push(IssueKind::DuplicateLink, &l.id, format!("Link id {:?} is used twice.", l.id));
            }
            for end in [&l.from, &l.to] {
                if !self.has_node(end) {
                    push(IssueKind::DanglingNode, &l.id, format!("Link {:?} goes to or from {end:?}, which is not a node of the flow.", l.id));
                }
            }
            if matches!(l.action, Action::Press | Action::Fill) && l.value.is_none() {
                push(IssueKind::BadLink, &l.id, format!("Link {:?} is a {} without a value.", l.id, l.action.name()));
            }
            if l.element == Target::default() {
                push(IssueKind::BadLink, &l.id, format!("Link {:?} names no element.", l.id));
            }
        }
        let reach: HashSet<String> = self.reachable().into_iter().collect();
        if !self.start.is_empty() && self.has_node(&self.start) {
            for n in &self.nodes {
                if !reach.contains(&n.state) {
                    push(IssueKind::Unreachable, &n.state, format!("Nothing leads to {:?} from the start.", n.state));
                }
            }
        }
        out.sort();
        out
    }
}

/// The text of a Flow file: pretty JSON, a newline at the end.
pub fn to_file_text(flow: &Flow) -> String {
    let mut t = serde_json::to_string_pretty(flow).expect("a Flow serializes");
    t.push('\n');
    t
}

/// A file-name-safe id from a name (`Add an item` is `add-an-item`; a name with no letters or digits is `flow`).
pub fn slug(name: &str) -> String {
    if name.chars().any(|c| c.is_ascii_alphanumeric()) { crate::states::model::slug(name) } else { "flow".into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(name: &str) -> Target {
        Target { role: Some("button".into()), name: Some(name.into()), ..Target::default() }
    }

    fn sample() -> Flow {
        let mut f = Flow::new("add-item", "Add an item");
        f.add_link(Link { from: "home".into(), to: "add-dialog".into(), element: target("Add"), steps_between: vec![Step::Wait { target: None, ms: None }], ..Link::default() });
        f.add_link(Link { from: "add-dialog".into(), to: "home".into(), element: target("Close"), ..Link::default() });
        f
    }

    #[test]
    fn file_text_is_stable_and_round_trips() {
        let f = sample();
        let text = to_file_text(&f);
        assert!(text.starts_with("{\n  \"version\": 1,\n  \"id\": \"add-item\""), "{text}");
        assert!(text.ends_with("}\n"));
        let back: Flow = serde_json::from_str(&text).unwrap();
        assert_eq!(back, f);
        assert_eq!(to_file_text(&back), text, "the same bytes again");
        assert!(text.contains("\"action\": \"click\""));
        assert!(!text.contains("\"value\""), "empty parts are left out");
        assert!(!text.contains("\"y\""), "zero positions are left out");
    }

    #[test]
    fn links_get_unique_ids_and_nodes() {
        let mut f = sample();
        assert_eq!(f.start, "home");
        assert_eq!(f.nodes.len(), 2);
        let again = f.add_link(Link { from: "home".into(), to: "add-dialog".into(), element: target("Add"), ..Link::default() });
        assert_eq!(again, "home-add-dialog-2");
        assert!(f.remove_link(&again));
        f.remove_node("home");
        assert_eq!(f.start, "add-dialog");
        assert!(f.links.is_empty());
    }

    #[test]
    fn validation_names_every_problem_and_allows_cycles() {
        let mut f = sample();
        let states: BTreeSet<String> = ["home", "add-dialog"].iter().map(|s| s.to_string()).collect();
        assert!(f.validate(&states).is_empty(), "a cycle is fine: {:?}", f.validate(&states));
        f.add_node("lonely", 0.0, 0.0);
        f.add_link(Link { from: "home".into(), to: "ghost".into(), element: target("X"), ..Link::default() });
        f.links.push(Link { id: "p".into(), from: "home".into(), to: "home".into(), element: target("Y"), action: Action::Press, ..Link::default() });
        f.links.push(Link { id: "dangling".into(), from: "home".into(), to: "nowhere".into(), element: target("Z"), ..Link::default() });
        let kinds: Vec<IssueKind> = f.validate(&states).into_iter().map(|i| i.kind).collect();
        for k in [IssueKind::DanglingState, IssueKind::Unreachable, IssueKind::BadLink, IssueKind::DanglingNode] {
            assert!(kinds.contains(&k), "{k:?} in {kinds:?}");
        }
        let mut g = Flow::new("g", "G");
        assert_eq!(g.validate(&states)[0].kind, IssueKind::NoStart);
        g.start = "home".into();
        assert_eq!(g.validate(&states)[0].kind, IssueKind::NoStart);
    }

    #[test]
    fn reachable_is_breadth_first() {
        let f = sample();
        assert_eq!(f.reachable(), vec!["home", "add-dialog"]);
    }
}
