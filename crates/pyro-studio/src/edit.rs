//! Live editing: an edit session over the frames of one canvas.
//!
//! A session is a list of *changes*, each an [`EditIntent`] (what the designer meant: this
//! property of this element, this class, this text, this design token), applied live to every
//! frame in one engine command, so one paint pass shows it everywhere. The intents are plain
//! data (`serde`), the contract of phase 7 (write back to source) and of agents: `pending()`
//! lists what changed, old to new, each with the locator of its element.
//!
//! How it works, and where it stops:
//! - Overrides are inline styles, class edits and attribute edits on the page's own elements, and
//!   custom properties on the root (or an injected `<style id="__pyro-edit-tokens">` for a token
//!   whose light and dark values live in separate rules). The page's first values are kept in
//!   `window.__pyroEdit` of each frame, so undo and `revert` restore them exactly.
//! - A [`Target`] names an element by its path (child indexes from `<html>`) and by a locator
//!   (tag, id, classes, `data-pyro-src`, the component source when the inspector knew it). When the
//!   path no longer names the same element (after a reload or HMR) the locator finds it again.
//! - After a reload the page has lost its overrides: `maintain` notices (the render stamp moved and
//!   the registry is gone, or an element it edited was replaced) and `reapply` puts them back.
//! - Undo and redo walk steps; an edit marked `coalesce` that touches the same keys as the last step
//!   joins it, so one scrub of a field is one step.
//! - Forced states are the engine's own input (a pointer move for hover, a held button for active,
//!   `focus()` for focus, `focus({focusVisible: true})` for focus-visible). Dark mode is the
//!   viewport's colour scheme (which `prefers-color-scheme` and `light-dark()` follow) plus, when
//!   the stylesheets use them, the `.dark` class or the `data-theme` attribute on `<html>`.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

pub use crate::engine::Forced;
use crate::engine::FrameId;
use crate::host::FrameHost;
use crate::inspect::Source;

/// Where a token's value applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Light,
    Dark,
    Both,
}

/// An element, locatable after the page was rebuilt and mappable to source.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Target {
    /// Child-element indexes from `<html>`: the same element in every frame of a route.
    pub path: Vec<u32>,
    pub tag: String,
    pub id: String,
    pub classes: Vec<String>,
    /// `data-pyro-src` of the element or its nearest ancestor that has one.
    pub data_src: Option<String>,
    /// Where the element is written (JSX, or a line of the served `.html` file), when the inspector found it.
    pub source: Option<Source>,
    /// The element's own text (collapsed whitespace): with tag and classes it identifies an
    /// element the inspector could not place in the source.
    #[serde(default)]
    pub text: String,
}

impl Target {
    /// Reads the locator of the element `path` names in `frame`.
    pub fn locate(engine: &dyn FrameHost, frame: FrameId, path: &[u32], source: Option<Source>) -> Result<Target, String> {
        #[derive(Deserialize)]
        struct Raw {
            tag: String,
            id: String,
            classes: Vec<String>,
            data_src: Option<String>,
            #[serde(default)]
            text: String,
        }
        let script = format!(
            "(function(p){{let e=document.documentElement;for(const i of p){{e=e&&e.children[i]}}if(!e)return null;const s=e.closest('[data-pyro-preview]')?{{getAttribute:()=>'pyro-preview'}}:e.closest('[data-pyro-src]');return {{tag:e.tagName.toLowerCase(),id:e.id||'',classes:[...e.classList],data_src:s?s.getAttribute('data-pyro-src'):null,text:[...e.childNodes].filter(n=>n.nodeType===3).map(n=>n.data).join('').replace(/\\s+/g,' ').trim()}}}})({})",
            json(&path)
        );
        let raw: Option<Raw> = serde_json::from_str(&engine.query(frame, script)?).map_err(|e| e.to_string())?;
        let raw = raw.ok_or("the element is not in this frame")?;
        Ok(Target { path: path.to_vec(), tag: raw.tag, id: raw.id, classes: raw.classes, data_src: raw.data_src, source, text: raw.text })
    }

    /// A short name for lists: `button#save.primary`.
    pub fn label(&self) -> String {
        let mut s = self.tag.clone();
        if !self.id.is_empty() {
            s += &format!("#{}", self.id);
        }
        for c in self.classes.iter().take(2) {
            s += &format!(".{c}");
        }
        s
    }

    fn path_key(&self) -> String {
        self.path.iter().map(u32::to_string).collect::<Vec<_>>().join(".")
    }
}

/// What the designer meant. Serializes as `{"type": "set_style", ...}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EditIntent {
    /// `value` empty removes the inline declaration.
    SetStyle { target: Target, property: String, value: String },
    SetClass { target: Target, add: Vec<String>, remove: Vec<String> },
    SetText { target: Target, text: String },
    /// `value: None` removes the attribute.
    SetAttribute { target: Target, name: String, value: Option<String> },
    /// A design token (a custom property such as `--color-accent`).
    SetToken { name: String, value: String, scope: Scope },
    // ── Structure (phase 8). `index` counts the parent's child *elements*; for `Move` and
    // `Reorder` it is the position after the moved element left its old place. `before` is the
    // sibling element that follows the node after the edit (None: it is the last child): the
    // anchor write-back uses when the DOM children and the JSX children do not line up.
    /// Puts a new node into `parent` at `index`.
    Insert { parent: Target, index: u32, node: NodeSpec, #[serde(default)] before: Option<Target> },
    Move { target: Target, new_parent: Target, index: u32, #[serde(default)] before: Option<Target> },
    /// A `Move` within the element's own parent.
    Reorder { target: Target, index: u32, #[serde(default)] before: Option<Target> },
    /// Puts `targets` (siblings) into a new `wrapper` that takes the place of the first.
    Wrap { targets: Vec<Target>, wrapper: NodeSpec },
    /// Replaces the element by its children.
    Unwrap { target: Target },
    Delete { target: Target },
    /// A copy right after the element.
    Duplicate { target: Target },
    /// Siblings become a new component `name` (in `file`, relative to the project, or the same file).
    ExtractComponent { targets: Vec<Target>, name: String, #[serde(default)] file: Option<String> },
}

/// A prop written on a component usage: `name="value"`, or `name={value}` when `expr`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Prop {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub expr: bool,
}

/// A node to insert: an HTML element or a component of the project.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NodeSpec {
    Element {
        tag: String,
        #[serde(default)]
        classes: Vec<String>,
        #[serde(default)]
        text: String,
        #[serde(default)]
        attrs: Vec<(String, String)>,
        #[serde(default)]
        children: Vec<NodeSpec>,
    },
    Component {
        name: String,
        /// File of the component, relative to the project (`src/components/Card.tsx`).
        file: String,
        /// `export default` (else a named export).
        #[serde(default)]
        default_export: bool,
        #[serde(default)]
        props: Vec<Prop>,
        /// Text between the tags, when the component takes children.
        #[serde(default)]
        text: String,
        #[serde(default)]
        children: Vec<NodeSpec>,
    },
}

impl NodeSpec {
    pub fn element(tag: &str, classes: &str, text: &str) -> NodeSpec {
        NodeSpec::Element { tag: tag.into(), classes: classes.split_whitespace().map(str::to_string).collect(), text: text.into(), attrs: vec![], children: vec![] }
    }
    pub fn label(&self) -> String {
        match self {
            NodeSpec::Element { tag, .. } => format!("<{tag}>"),
            NodeSpec::Component { name, .. } => format!("<{name}>"),
        }
    }
}

/// Which kind of change an intent is (for lists): edits of one element, or of the structure.
pub fn is_structural(i: &EditIntent) -> bool {
    matches!(i, EditIntent::Insert { .. } | EditIntent::Move { .. } | EditIntent::Reorder { .. } | EditIntent::Wrap { .. } | EditIntent::Unwrap { .. } | EditIntent::Delete { .. } | EditIntent::Duplicate { .. } | EditIntent::ExtractComponent { .. })
}

/// The key a change has in the session: structure edits never replace one another.
pub(crate) fn change_key(c: &Change) -> String {
    if is_structural(&c.intent) {
        format!("struct|{}", c.id)
    } else {
        c.intent.key()
    }
}

impl EditIntent {
    pub fn target(&self) -> Option<&Target> {
        match self {
            EditIntent::SetStyle { target, .. } | EditIntent::SetClass { target, .. } | EditIntent::SetText { target, .. } | EditIntent::SetAttribute { target, .. } => Some(target),
            _ => None,
        }
    }

    /// Every element the intent names (the one of an element edit, the several of a structure edit).
    pub fn targets(&self) -> Vec<&Target> {
        match self {
            EditIntent::Insert { parent, .. } => vec![parent],
            EditIntent::Move { target, new_parent, .. } => vec![target, new_parent],
            EditIntent::Reorder { target, .. } | EditIntent::Unwrap { target } | EditIntent::Delete { target } | EditIntent::Duplicate { target } => vec![target],
            EditIntent::Wrap { targets, .. } | EditIntent::ExtractComponent { targets, .. } => targets.iter().collect(),
            _ => self.target().into_iter().collect(),
        }
    }

    pub fn is_structural(&self) -> bool {
        is_structural(self)
    }

    /// What two intents share when the later one replaces the earlier.
    pub fn key(&self) -> String {
        match self {
            EditIntent::SetStyle { target, property, .. } => format!("style|{}|{property}", target.path_key()),
            EditIntent::SetClass { target, .. } => format!("class|{}", target.path_key()),
            EditIntent::SetText { target, .. } => format!("text|{}", target.path_key()),
            EditIntent::SetAttribute { target, name, .. } => format!("attr|{}|{name}", target.path_key()),
            EditIntent::SetToken { name, scope, .. } => format!("token|{name}|{scope:?}"),
            _ => "struct|".into(),
        }
    }

    /// The new value as a list shows it.
    pub fn new_value(&self) -> String {
        match self {
            EditIntent::SetStyle { value, .. } => value.clone(),
            EditIntent::SetClass { add, remove, .. } => add.iter().map(|c| format!("+{c}")).chain(remove.iter().map(|c| format!("-{c}"))).collect::<Vec<_>>().join(" "),
            EditIntent::SetText { text, .. } => text.clone(),
            EditIntent::SetAttribute { value, .. } => value.clone().unwrap_or_default(),
            EditIntent::SetToken { value, .. } => value.clone(),
            EditIntent::Insert { node, index, .. } => format!("insert {} at {index}", node.label()),
            EditIntent::Move { target, index, .. } => format!("move {} to {index}", target.label()),
            EditIntent::Reorder { target, index, .. } => format!("move {} to {index}", target.label()),
            EditIntent::Wrap { targets, wrapper } => format!("wrap {} element(s) in {}", targets.len(), wrapper.label()),
            EditIntent::Unwrap { target } => format!("unwrap {}", target.label()),
            EditIntent::Delete { target } => format!("delete {}", target.label()),
            EditIntent::Duplicate { target } => format!("duplicate {}", target.label()),
            EditIntent::ExtractComponent { name, targets, .. } => format!("extract {} element(s) as <{name}>", targets.len()),
        }
    }

    /// What is edited: a property, `class`, `text`, an attribute or a token name.
    pub fn property(&self) -> String {
        match self {
            EditIntent::SetStyle { property, .. } => property.clone(),
            EditIntent::SetClass { .. } => "class".into(),
            EditIntent::SetText { .. } => "text".into(),
            EditIntent::SetAttribute { name, .. } => format!("[{name}]"),
            EditIntent::SetToken { name, .. } => name.clone(),
            _ => "structure".into(),
        }
    }
}

/// One live override: the intent, and the value it replaced.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub id: u64,
    pub intent: EditIntent,
    /// The element's value before the first edit of this key (computed style, class list, text,
    /// attribute, or the token's raw value); `None` when it had none.
    pub old: Option<String>,
    pub new: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    /// Overrides off in every frame.
    Before,
    After,
    /// Overrides on; the canvas draws the frames' pixels from before the first edit on their left half.
    Split,
}

/// What an apply, undo or redo did to the frames.
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// Per frame: operations that found their element, and those that did not.
    pub frames: Vec<(FrameId, u32, u32)>,
    /// Frames that could not be asked at all (closed, the page is gone): they are in `frames`
    /// with every operation missing; this says why.
    pub skipped: Vec<(FrameId, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DarkStrategy {
    /// A selector mentions `.dark`.
    pub class: bool,
    /// A selector mentions `[data-theme=dark]`.
    pub attr: Option<String>,
    /// A `prefers-color-scheme` media query is used.
    pub media: bool,
    /// `light-dark()` is used.
    pub light_dark: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Token {
    pub name: String,
    /// Colors, Typography, Spacing, Radius, Sizing, Effects, Other.
    pub group: String,
    /// As declared on the root (light).
    pub value: String,
    /// As declared for dark, when a separate rule does.
    pub dark: Option<String>,
    /// What it is now for this frame: colours as `rgb()`, lengths in px.
    pub resolved: Option<String>,
    /// Style rules whose declarations read it with `var()`.
    pub usage: u32,
    pub file: Option<String>,
    pub line: Option<u32>,
    /// `(old, new)` while the session overrides it.
    pub changed: Option<(String, String)>,
}

struct Step {
    /// `(key, before, after)`.
    entries: Vec<(String, Option<Change>, Option<Change>)>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Forcing {
    pub state: Forced,
    pub dark: Option<bool>,
}

pub struct EditSession {
    frames: Vec<FrameId>,
    changes: Vec<Change>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    next_id: u64,
    view: View,
    stamps: HashMap<FrameId, u64>,
    forced: HashMap<FrameId, (Vec<u32>, Forcing)>,
    strategy: Option<DarkStrategy>,
}

impl EditSession {
    pub fn new(frames: Vec<FrameId>) -> EditSession {
        EditSession { frames, changes: Vec::new(), undo: Vec::new(), redo: Vec::new(), next_id: 1, view: View::After, stamps: HashMap::new(), forced: HashMap::new(), strategy: None }
    }

    pub fn set_frames(&mut self, frames: Vec<FrameId>) {
        self.frames = frames;
    }
    pub fn frames(&self) -> &[FrameId] {
        &self.frames
    }
    pub fn view(&self) -> View {
        self.view
    }
    /// What changed, old to new, oldest first: what Save writes back.
    pub fn pending(&self) -> Vec<Change> {
        self.changes.clone()
    }
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    // MARK: Apply

    /// Applies `intents` as one undo step to every frame. `coalesce`: join the previous step when
    /// it edited the same keys (one scrub of a field is one step).
    pub fn apply(&mut self, engine: &dyn FrameHost, intents: Vec<EditIntent>, coalesce: bool) -> Result<Report, String> {
        if intents.is_empty() {
            return Ok(Report::default());
        }
        let olds = self.read_olds(engine, &intents)?;
        let mut entries = Vec::new();
        for (intent, old) in intents.into_iter().zip(olds) {
            if intent.is_structural() {
                let id = self.take_id();
                let after = Change { id, new: intent.new_value(), intent, old: None };
                entries.push((format!("struct|{id}"), None, Some(after)));
                continue;
            }
            let key = intent.key();
            let before = self.changes.iter().find(|c| c.intent.key() == key).cloned();
            let intent = match (&before, intent) {
                (Some(Change { intent: EditIntent::SetClass { add: a0, remove: r0, .. }, .. }), EditIntent::SetClass { target, add, remove }) => {
                    // Later class edits stack on earlier ones.
                    let mut a: Vec<String> = a0.iter().filter(|c| !remove.contains(c)).cloned().collect();
                    let mut r: Vec<String> = r0.iter().filter(|c| !add.contains(c)).cloned().collect();
                    for c in add {
                        if !a.contains(&c) {
                            a.push(c);
                        }
                    }
                    for c in remove {
                        if !r.contains(&c) {
                            r.push(c);
                        }
                    }
                    EditIntent::SetClass { target, add: a, remove: r }
                }
                (_, intent) => intent,
            };
            let old = before.as_ref().map_or(old, |b| b.old.clone());
            let id = before.as_ref().map_or_else(|| self.take_id(), |b| b.id);
            let after = Change { id, new: intent.new_value(), intent, old };
            entries.push((key, before, Some(after)));
        }
        self.commit(entries, coalesce);
        let all = self.view == View::Before;
        self.view = if all { View::After } else { self.view };
        let keys: Vec<String> = self.undo.last().map(|s| s.entries.iter().map(|e| e.0.clone()).collect()).unwrap_or_default();
        let ops = if all { self.ops_for_all(true) } else { self.ops_for_keys(&keys) };
        self.run(engine, &self.frames.clone(), &ops)
    }

    fn take_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Records `entries` as the newest step and updates the change list to their `after`.
    fn commit(&mut self, entries: Vec<(String, Option<Change>, Option<Change>)>, coalesce: bool) {
        for (key, _, after) in &entries {
            self.set_change(key, after.clone());
        }
        self.redo.clear();
        let same = |top: &Step| top.entries.len() == entries.len() && top.entries.iter().zip(&entries).all(|(a, b)| a.0 == b.0);
        match self.undo.last_mut() {
            Some(top) if coalesce && same(top) => {
                for (t, e) in top.entries.iter_mut().zip(entries) {
                    t.2 = e.2;
                }
            }
            _ => self.undo.push(Step { entries }),
        }
    }

    fn set_change(&mut self, key: &str, change: Option<Change>) {
        let at = self.changes.iter().position(|c| change_key(c) == key);
        match (at, change) {
            (Some(i), Some(c)) => self.changes[i] = c,
            (Some(i), None) => {
                self.changes.remove(i);
            }
            (None, Some(c)) => self.changes.push(c),
            (None, None) => {}
        }
    }

    pub fn undo(&mut self, engine: &dyn FrameHost) -> Result<Report, String> {
        let Some(step) = self.undo.pop() else { return Ok(Report::default()) };
        let r = self.walk(engine, &step, true);
        self.redo.push(step);
        r
    }

    pub fn redo(&mut self, engine: &dyn FrameHost) -> Result<Report, String> {
        let Some(step) = self.redo.pop() else { return Ok(Report::default()) };
        let r = self.walk(engine, &step, false);
        self.undo.push(step);
        r
    }

    /// Moves the changes to the step's `before` (backwards) or `after`, and the frames with them.
    fn walk(&mut self, engine: &dyn FrameHost, step: &Step, backwards: bool) -> Result<Report, String> {
        let mut gone: Vec<Change> = Vec::new();
        for (key, before, after) in &step.entries {
            let (from, to) = if backwards { (after, before) } else { (before, after) };
            if to.is_none() {
                gone.extend(from.clone());
            }
            self.set_change(key, to.clone());
        }
        let keys: Vec<String> = step.entries.iter().map(|e| e.0.clone()).collect();
        let mut ops = self.ops_for_keys(&keys);
        ops.extend(gone.iter().rev().filter(|c| !matches!(c.intent, EditIntent::SetToken { .. })).map(|c| op(c, false)));
        if self.view == View::Before {
            // The frames show the originals; the change list moved on without them.
            return Ok(Report::default());
        }
        self.run(engine, &self.frames.clone(), &ops)
    }

    /// Drops the override `id` (an undoable step).
    pub fn revert(&mut self, engine: &dyn FrameHost, id: u64) -> Result<Report, String> {
        let Some(c) = self.changes.iter().find(|c| c.id == id).cloned() else { return Ok(Report::default()) };
        let key = change_key(&c);
        let step = vec![(key.clone(), Some(c.clone()), None)];
        self.set_change(&key, None);
        self.undo.push(Step { entries: step });
        self.redo.clear();
        let mut ops = self.ops_for_keys(std::slice::from_ref(&key));
        if !matches!(c.intent, EditIntent::SetToken { .. }) {
            ops.push(op(&c, false));
        }
        if self.view == View::Before {
            return Ok(Report::default());
        }
        self.run(engine, &self.frames.clone(), &ops)
    }

    // MARK: Write-back

    /// Takes the overrides of changes `ids` off the pages without restoring the originals: the
    /// source was rewritten, and the page (after HMR) shows the new values itself. The changes stay
    /// in `pending` until `forget`, so `restore` can put them back if the page did not follow.
    pub fn release(&mut self, engine: &dyn FrameHost, ids: &[u64]) -> Result<Report, String> {
        let ops: Vec<serde_json::Value> = self.changes.iter().filter(|c| ids.contains(&c.id)).map(|c| {
            let mut o = op(c, true);
            o["kind"] = match &c.intent {
                EditIntent::SetToken { .. } => "token".into(),
                _ => o["kind"].clone(),
            };
            o["key"] = change_key(c).into();
            o
        }).collect();
        if ops.is_empty() {
            return Ok(Report::default());
        }
        let script = format!("(function(ops){{{PRELUDE}{RELEASE}}})({})", json(&ops));
        let mut report = Report::default();
        for (&f, a) in self.frames.iter().zip(engine.eval_many(self.frames.clone(), script)) {
            match a {
                Ok(a) => {
                    let v: (u32, u32) = serde_json::from_str(&a).map_err(|e| e.to_string())?;
                    report.frames.push((f, v.0, v.1));
                }
                Err(e) => {
                    report.frames.push((f, 0, ids.len() as u32));
                    report.skipped.push((f, e));
                }
            }
        }
        Ok(report)
    }

    /// Puts released overrides back on the pages.
    pub fn restore(&mut self, engine: &dyn FrameHost, ids: &[u64]) -> Result<Report, String> {
        let keys: Vec<String> = self.changes.iter().filter(|c| ids.contains(&c.id) && !c.intent.is_structural()).map(change_key).collect();
        let ops = self.ops_for_keys(&keys);
        self.run(engine, &self.frames.clone(), &ops)
    }

    /// Drops changes `ids` from the list for good (they are in the source now). The undo history
    /// goes with them: it could not undo what was written.
    pub fn forget(&mut self, ids: &[u64]) {
        self.changes.retain(|c| !ids.contains(&c.id));
        self.undo.clear();
        self.redo.clear();
    }

    /// The computed value, class list, text, attribute or token value a change shows on the page
    /// now: what `release` is verified against.
    pub fn read_back(&self, engine: &dyn FrameHost, ids: &[u64]) -> Result<Vec<(u64, Option<String>)>, String> {
        let list: Vec<&Change> = self.changes.iter().filter(|c| ids.contains(&c.id)).collect();
        if self.frames.is_empty() {
            return Ok(Vec::new());
        }
        let asks: Vec<serde_json::Value> = list.iter().map(|c| read_op(&c.intent)).collect();
        let vals = self.read_first(engine, &asks)?;
        Ok(list.iter().map(|c| c.id).zip(vals).collect())
    }

    /// Takes the structure previews off the pages (last in, first out) but keeps the changes:
    /// React owns the DOM, and a re-render that finds nodes where it did not put them fails, so
    /// write-back calls this before the files are written. `resume_structure` puts them back.
    pub fn suspend_structure(&mut self, engine: &dyn FrameHost) -> Result<Report, String> {
        let mut ops: Vec<serde_json::Value> = self.changes.iter().filter(|c| c.intent.is_structural()).map(|c| op(c, false)).collect();
        ops.reverse();
        self.run(engine, &self.frames.clone(), &ops)
    }

    pub fn resume_structure(&mut self, engine: &dyn FrameHost) -> Result<Report, String> {
        let ops: Vec<serde_json::Value> = self.changes.iter().filter(|c| c.intent.is_structural()).map(|c| op(c, true)).collect();
        self.run(engine, &self.frames.clone(), &ops)
    }

    /// Whether a structure change is on the page of `frame` and still where it put things.
    /// `Some(false)`: a re-render clobbered it (`reapply` puts it back).
    pub fn structure_intact(&self, engine: &dyn FrameHost, frame: FrameId) -> Option<bool> {
        if !self.changes.iter().any(|c| c.intent.is_structural()) {
            return None;
        }
        let v = engine.query(frame, "(function(){const R=window.__pyroEdit;if(!R||!R.struct||!R.struct.size)return 0;return R.structOk&&!R.structOk()?2:1})()".to_string()).ok()?;
        let want = self.changes.iter().filter(|c| c.intent.is_structural()).count();
        let _ = want;
        Some(v.trim() == "1")
    }

    /// Drops every override and the undo history.
    pub fn clear(&mut self, engine: &dyn FrameHost) -> Result<Report, String> {
        let ops = self.ops_for_all(false);
        self.changes.clear();
        self.undo.clear();
        self.redo.clear();
        self.view = View::After;
        self.run(engine, &self.frames.clone(), &ops)
    }

    /// Before: the originals in every frame; After and Split: the overrides.
    pub fn set_view(&mut self, engine: &dyn FrameHost, view: View) -> Result<Report, String> {
        let was = self.view;
        self.view = view;
        if (was == View::Before) == (view == View::Before) {
            return Ok(Report::default());
        }
        let ops = self.ops_for_all(view != View::Before);
        self.run(engine, &self.frames.clone(), &ops)
    }

    // MARK: Reload and HMR

    /// Frames whose page no longer carries the session's overrides (reloaded, or the element was
    /// replaced). Cheap: only frames whose render stamp moved are asked.
    pub fn maintain(&mut self, engine: &dyn FrameHost) -> Vec<FrameId> {
        let mut lost = Vec::new();
        if self.changes.is_empty() && self.forced.is_empty() || self.view == View::Before {
            return lost;
        }
        for &f in &self.frames {
            let Some(stamp) = engine.generation(f) else { continue };
            if self.stamps.insert(f, stamp) == Some(stamp) {
                continue;
            }
            let ok = engine.query(f, CHECK_JS.to_string()).is_ok_and(|v| v == "\"ok\"");
            if !ok {
                lost.push(f);
            }
        }
        lost
    }

    /// Puts every override, and the forced states, back on `frames`.
    pub fn reapply(&mut self, engine: &dyn FrameHost, frames: &[FrameId]) -> Result<Report, String> {
        let ops = self.ops_for_all(true);
        let report = self.run(engine, frames, &ops)?;
        for &f in frames {
            let Some((path, forcing)) = self.forced.get(&f).cloned() else { continue };
            if let Some(dark) = forcing.dark {
                self.apply_dark(engine, f, Some(dark));
            }
            if forcing.state != Forced::None {
                engine.force(f, path, forcing.state);
            }
        }
        Ok(report)
    }

    // MARK: Forced states

    /// Forces `state` on the element `path` names in `frame`.
    pub fn force_state(&mut self, engine: &dyn FrameHost, frame: FrameId, path: Vec<u32>, state: Forced) -> bool {
        let ok = engine.force(frame, path.clone(), state);
        let entry = self.forced.entry(frame).or_insert((path.clone(), Forcing { state: Forced::None, dark: None }));
        entry.0 = path;
        entry.1.state = state;
        ok
    }

    /// Dark or light in `frame`; `None` goes back to the page's own.
    pub fn set_dark(&mut self, engine: &dyn FrameHost, frame: FrameId, dark: Option<bool>) {
        self.apply_dark(engine, frame, dark);
        let entry = self.forced.entry(frame).or_insert((Vec::new(), Forcing { state: Forced::None, dark: None }));
        entry.1.dark = dark;
    }

    pub fn forcing(&self, frame: FrameId) -> Option<Forcing> {
        self.forced.get(&frame).map(|f| f.1)
    }

    fn apply_dark(&mut self, engine: &dyn FrameHost, frame: FrameId, dark: Option<bool>) {
        let strategy = self.dark_strategy(engine, frame);
        engine.set_scheme(frame, dark == Some(true));
        let script = format!(
            "(function(d,s){{const R=window.__pyroEdit||(window.__pyroEdit={{orig:new Map(),rules:new Map()}});const h=document.documentElement;if(!R.dark){{R.dark={{cls:h.classList.contains('dark'),attr:s.attr?h.getAttribute(s.attr):null}}}}if(s.class){{if(d===true)h.classList.add('dark');else if(d===false)h.classList.remove('dark');else R.dark.cls?h.classList.add('dark'):h.classList.remove('dark');}}if(s.attr){{if(d===null){{R.dark.attr===null?h.removeAttribute(s.attr):h.setAttribute(s.attr,R.dark.attr)}}else h.setAttribute(s.attr,d?'dark':'light');}}return 1}})({},{})",
            json(&dark),
            json(&serde_json::json!({"class": strategy.class, "attr": strategy.attr.as_ref().map(|_| "data-theme")}))
        );
        let _ = engine.eval(frame, script);
    }

    /// How the page's stylesheets switch to dark (read once).
    pub fn dark_strategy(&mut self, engine: &dyn FrameHost, frame: FrameId) -> DarkStrategy {
        if let Some(s) = &self.strategy {
            return s.clone();
        }
        let s: DarkStrategy = engine.query(frame, DARK_JS.to_string()).ok().and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default();
        self.strategy = Some(s.clone());
        s
    }

    // MARK: Tokens

    /// The design tokens of `frame`'s page, as of now (an overridden token shows its new value in
    /// `resolved` and `changed`).
    pub fn tokens(&self, engine: &dyn FrameHost, frame: FrameId) -> Result<Vec<Token>, String> {
        #[derive(Deserialize)]
        struct Raw {
            name: String,
            value: String,
            dark: Option<String>,
            resolved: Option<String>,
            usage: u32,
            file: Option<String>,
        }
        let raws: Vec<Raw> = serde_json::from_str(&engine.query(frame, TOKENS_JS.to_string())?).map_err(|e| e.to_string())?;
        let mut files: HashMap<String, Vec<String>> = HashMap::new();
        let mut out = Vec::new();
        for r in raws {
            let line = r.file.as_ref().filter(|f| f.starts_with('/')).and_then(|f| {
                let lines = files.entry(f.clone()).or_insert_with(|| std::fs::read_to_string(f).map(|t| t.lines().map(str::to_owned).collect()).unwrap_or_default());
                lines.iter().position(|l| l.contains(&format!("{}:", r.name)) || l.contains(&format!("{} :", r.name))).map(|i| i as u32 + 1)
            });
            let changed = self.changes.iter().filter_map(|c| match &c.intent {
                EditIntent::SetToken { name, value, .. } if *name == r.name => Some((c.old.clone().unwrap_or_default(), value.clone())),
                _ => None,
            });
            let changed = changed.last();
            out.push(Token { group: group_of(&r.name, &r.value).into(), name: r.name, value: r.value, dark: r.dark, resolved: r.resolved, usage: r.usage, file: r.file, line, changed });
        }
        Ok(out)
    }

    // MARK: Operations

    /// The old values of the keys the session has not seen, read once from the first frame.
    fn read_olds(&self, engine: &dyn FrameHost, intents: &[EditIntent]) -> Result<Vec<Option<String>>, String> {
        let mut asks = Vec::new();
        for i in intents {
            let key = i.key();
            let known = match i {
                EditIntent::SetToken { name, .. } => self.changes.iter().any(|c| matches!(&c.intent, EditIntent::SetToken { name: n, .. } if n == name)),
                _ => self.changes.iter().any(|c| c.intent.key() == key),
            };
            asks.push(if known { serde_json::Value::Null } else { read_op(i) });
        }
        if asks.iter().all(serde_json::Value::is_null) {
            return Ok(vec![None; intents.len()]);
        }
        self.read_first(engine, &asks)
    }

    /// Answers `asks` (`read_op`s) from the first frame that has each element: the frame the
    /// session lists first may be a State frame that lacks it.
    fn read_first(&self, engine: &dyn FrameHost, asks: &[serde_json::Value]) -> Result<Vec<Option<String>>, String> {
        let script = format!("(function(ops){{{PRELUDE}return ops.map(o=>{{if(!o)return null;if(o.kind==='token')return getComputedStyle(document.documentElement).getPropertyValue(o.name).trim();const e=find(o.t);if(!e)return null;switch(o.kind){{case 'style':return getComputedStyle(e).getPropertyValue(o.prop);case 'class':return e.getAttribute('class')||'';case 'text':return e.textContent;case 'attr':return e.getAttribute(o.name);}}return null}})}})({})", json(&asks));
        let mut out: Vec<Option<String>> = vec![None; asks.len()];
        let mut first_error = None;
        for (n, &frame) in self.frames.iter().enumerate() {
            let vals: Result<Vec<Option<String>>, String> = engine.query(frame, script.clone()).and_then(|j| serde_json::from_str(&j).map_err(|e| e.to_string()));
            match vals {
                Ok(vals) => {
                    for (slot, v) in out.iter_mut().zip(vals) {
                        if slot.is_none() {
                            *slot = v;
                        }
                    }
                }
                Err(e) if n == 0 => first_error = Some(e),
                Err(_) => {}
            }
            if asks.iter().zip(&out).all(|(a, o)| a.is_null() || o.is_some()) {
                return Ok(out);
            }
        }
        match first_error {
            Some(e) if out.iter().all(Option::is_none) => Err(e),
            _ => Ok(out),
        }
    }

    fn ops_for_keys(&self, keys: &[String]) -> Vec<serde_json::Value> {
        let mut ops = Vec::new();
        let mut tokens: Vec<String> = Vec::new();
        for key in keys {
            if let Some(rest) = key.strip_prefix("token|") {
                let name = rest.rsplit_once('|').map_or(rest, |x| x.0).to_string();
                if !tokens.contains(&name) {
                    ops.push(self.token_op(&name));
                    tokens.push(name);
                }
            } else if let Some(c) = self.changes.iter().find(|c| &change_key(c) == key) {
                ops.push(op(c, true));
            }
        }
        ops
    }

    fn ops_for_all(&self, on: bool) -> Vec<serde_json::Value> {
        let mut ops = Vec::new();
        let mut tokens: Vec<String> = Vec::new();
        for c in &self.changes {
            if let EditIntent::SetToken { name, .. } = &c.intent {
                if !tokens.contains(name) {
                    ops.push(if on { self.token_op(name) } else { serde_json::json!({"kind":"token","name":name,"inline":null,"rules":[]}) });
                    tokens.push(name.clone());
                }
            } else {
                ops.push(op(c, on));
            }
        }
        if !on {
            // Structure comes off last-in first-out.
            ops.reverse();
        }
        ops
    }

    /// The root declaration and rules that realise all of one token's overrides.
    fn token_op(&self, name: &str) -> serde_json::Value {
        let mut both = None;
        let mut light = None;
        let mut dark = None;
        let mut base = String::new();
        for c in &self.changes {
            if let EditIntent::SetToken { name: n, value, scope } = &c.intent {
                if n != name {
                    continue;
                }
                base = c.old.clone().unwrap_or_default();
                match scope {
                    Scope::Both => both = Some(value.clone()),
                    Scope::Light => light = Some(value.clone()),
                    Scope::Dark => dark = Some(value.clone()),
                }
            }
        }
        let strategy = self.strategy.clone().unwrap_or_default();
        let mut inline = both.clone();
        let mut rules = Vec::new();
        if light.is_some() || dark.is_some() {
            let pair = both.clone().map(|v| (v.clone(), v)).or_else(|| light_dark_args(&base));
            if let Some((a, b)) = pair {
                // A value written as light-dark(a, b): replace the half that was meant.
                inline = Some(format!("light-dark({}, {})", light.clone().unwrap_or(a), dark.clone().unwrap_or(b)));
            } else {
                let decl = |v: &str| format!("--{}:{v} !important", name.trim_start_matches('-'));
                let (dark_sel, light_sel) = if strategy.class {
                    ("html.dark".to_string(), "html:not(.dark)".to_string())
                } else if let Some(attr) = &strategy.attr {
                    (format!("html[{attr}=\"dark\"]"), format!("html:not([{attr}=\"dark\"])"))
                } else {
                    (String::new(), String::new())
                };
                for (v, sel, scheme) in [(dark.as_ref(), &dark_sel, "dark"), (light.as_ref(), &light_sel, "light")] {
                    let Some(v) = v else { continue };
                    if !sel.is_empty() {
                        rules.push(format!("{sel}{{{}}}", decl(v)));
                    } else if strategy.media {
                        rules.push(format!("@media (prefers-color-scheme: {scheme}){{html{{{}}}}}", decl(v)));
                    } else {
                        inline = Some(v.clone());
                    }
                }
            }
        }
        serde_json::json!({"kind":"token","name":name,"inline":inline,"rules":rules})
    }

    fn run(&self, engine: &dyn FrameHost, frames: &[FrameId], ops: &[serde_json::Value]) -> Result<Report, String> {
        if ops.is_empty() {
            return Ok(Report::default());
        }
        let script = format!("(function(ops){{{PRELUDE}{STRUCT_JS}{RUN}}})({})", json(&ops));
        let answers = engine.eval_many(frames.to_vec(), script);
        let mut report = Report::default();
        let mut first_error = None;
        for (&f, a) in frames.iter().zip(answers) {
            match a {
                Ok(a) => {
                    let v: (u32, u32) = serde_json::from_str(&a).map_err(|e| format!("{e}: {a}"))?;
                    report.frames.push((f, v.0, v.1));
                }
                // A frame that cannot answer (a State frame closed meanwhile) is skipped and
                // reported; the others still got the edit.
                Err(e) => {
                    report.frames.push((f, 0, ops.len() as u32));
                    report.skipped.push((f, e.clone()));
                    first_error.get_or_insert(e);
                }
            }
        }
        match first_error {
            Some(e) if report.skipped.len() == frames.len() => Err(e),
            _ => Ok(report),
        }
    }
}

fn json<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

fn target_json(t: &Target) -> serde_json::Value {
    serde_json::json!({"path": t.path, "tag": t.tag, "id": t.id, "classes": t.classes, "data_src": t.data_src})
}

fn read_op(i: &EditIntent) -> serde_json::Value {
    match i {
        i if i.is_structural() => serde_json::Value::Null,
        EditIntent::SetStyle { target, property, .. } => serde_json::json!({"kind":"style","t":target_json(target),"prop":property}),
        EditIntent::SetClass { target, .. } => serde_json::json!({"kind":"class","t":target_json(target)}),
        EditIntent::SetText { target, .. } => serde_json::json!({"kind":"text","t":target_json(target)}),
        EditIntent::SetAttribute { target, name, .. } => serde_json::json!({"kind":"attr","t":target_json(target),"name":name}),
        EditIntent::SetToken { name, .. } => serde_json::json!({"kind":"token","name":name}),
        _ => serde_json::Value::Null,
    }
}

/// The operation that puts a change on (or, `on` false, takes it off) a page. Tokens go through
/// `token_op`, which needs every change of the name.
fn op(c: &Change, on: bool) -> serde_json::Value {
    let (set, key) = (on, change_key(c));
    if c.intent.is_structural() {
        return struct_op(c, on, key);
    }
    match &c.intent {
        EditIntent::SetStyle { target, property, value } => serde_json::json!({"kind":"style","set":set,"key":key,"t":target_json(target),"prop":property,"value":value}),
        EditIntent::SetClass { target, add, remove } => serde_json::json!({"kind":"class","set":set,"key":key,"t":target_json(target),"add":add,"remove":remove}),
        EditIntent::SetText { target, text } => serde_json::json!({"kind":"text","set":set,"key":key,"t":target_json(target),"text":text}),
        EditIntent::SetAttribute { target, name, value } => serde_json::json!({"kind":"attr","set":set,"key":key,"t":target_json(target),"name":name,"value":value}),
        EditIntent::SetToken { name, value, .. } => serde_json::json!({"kind":"token","name":name,"inline":if on { Some(value.clone()) } else { None },"rules":[]}),
        _ => serde_json::Value::Null,
    }
}

/// The operation of a structure change (see `STRUCT_JS`).
fn struct_op(c: &Change, on: bool, key: String) -> serde_json::Value {
    let t = target_json;
    let body = match &c.intent {
        EditIntent::Insert { parent, index, node, .. } => serde_json::json!({"op":"insert","t":t(parent),"index":index,"spec":node}),
        EditIntent::Move { target, new_parent, index, .. } => serde_json::json!({"op":"move","t":t(target),"p":t(new_parent),"index":index}),
        EditIntent::Reorder { target, index, .. } => serde_json::json!({"op":"reorder","t":t(target),"index":index}),
        EditIntent::Wrap { targets, wrapper } => serde_json::json!({"op":"wrap","ts":targets.iter().map(t).collect::<Vec<_>>(),"spec":wrapper}),
        EditIntent::Unwrap { target } => serde_json::json!({"op":"unwrap","t":t(target)}),
        EditIntent::Delete { target } => serde_json::json!({"op":"delete","t":t(target)}),
        EditIntent::Duplicate { target } => serde_json::json!({"op":"duplicate","t":t(target)}),
        _ => serde_json::json!({"op":"noop"}),
    };
    let mut o = body;
    o["kind"] = "struct".into();
    o["set"] = on.into();
    o["key"] = key.into();
    o
}

/// `a` and `b` of `light-dark(a, b)`.
fn light_dark_args(v: &str) -> Option<(String, String)> {
    let inner = v.trim().strip_prefix("light-dark(")?.strip_suffix(')')?;
    let mut depth = 0;
    for (i, c) in inner.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => return Some((inner[..i].trim().to_string(), inner[i + 1..].trim().to_string())),
            _ => {}
        }
    }
    None
}

fn group_of(name: &str, value: &str) -> &'static str {
    let n = name.trim_start_matches('-');
    let starts = |ps: &[&str]| ps.iter().any(|p| n == *p || n.starts_with(&format!("{p}-")));
    if starts(&["color", "colors"]) {
        "Colors"
    } else if starts(&["font", "text", "leading", "tracking", "letter-spacing", "line-height"]) {
        "Typography"
    } else if starts(&["spacing", "space", "gap", "padding", "margin"]) {
        "Spacing"
    } else if starts(&["radius", "rounded"]) {
        "Radius"
    } else if starts(&["shadow", "inset-shadow", "drop-shadow", "blur", "ease", "animate", "opacity"]) {
        "Effects"
    } else if starts(&["container", "size", "width", "height", "breakpoint"]) {
        "Sizing"
    } else {
        let v = value.trim();
        if v.starts_with('#') || v.starts_with("rgb") || v.starts_with("hsl") || v.starts_with("oklch") || v.starts_with("light-dark(") || v.starts_with("color-mix(") {
            "Colors"
        } else {
            "Other"
        }
    }
}

/// Helpers every script of the session starts with: the element of a target.
const PRELUDE: &str = r#"
function byPath(p){let e=document.documentElement;for(const i of p){e=e&&e.children[i];}return e||null;}
function find(t){
  const ok=x=>x&&x.tagName&&x.tagName.toLowerCase()===t.tag&&(!t.id||x.id===t.id);
  let e=byPath(t.path);
  if(ok(e))return e;
  if(t.id){const x=document.getElementById(t.id);if(ok(x))return x;}
  try{
    const sel=t.tag+t.classes.map(c=>'.'+c.replace(/[^\w-]/g,'\\$&')).join('');
    const all=[...document.querySelectorAll(sel)];
    if(t.data_src){const m=all.filter(x=>{const s=x.closest('[data-pyro-src]');return s&&s.getAttribute('data-pyro-src')===t.data_src;});if(m.length)return m[0];}
    if(all.length===1)return all[0];
  }catch(_){}
  return null;
}
"#;

/// Runs `ops` (see `op`, `token_op`) on this page; answers `[found, missing]`.
const RUN: &str = r#"
const R=window.__pyroEdit||(window.__pyroEdit={orig:new Map(),rules:new Map()});
if(!R.rules)R.rules=new Map();
let found=0,missing=0;
(function(){
  // When the whole session is replayed and a re-render disturbed what the structure operations
  // placed, take them all off (last in, first out) so the replay starts from the page's own DOM.
  const S=R.struct;if(!S||!S.size||!R.structOk||R.structOk())return;
  const so=ops.filter(o=>o.kind==='struct'&&o.set);
  if(![...S.keys()].every(k=>so.some(o=>o.key===k)))return;
  const recs=[...S.entries()].reverse();
  for(const [k,r] of recs){try{r.undo();}catch(_){}S.delete(k);}
  R.snap=new Map();
})();
function rebuild(){
  let s=document.getElementById('__pyro-edit-tokens');
  const css=[...R.rules.values()].flat().join('\n');
  if(!css){if(s)s.remove();return;}
  if(!s){s=document.createElement('style');s.id='__pyro-edit-tokens';document.head.appendChild(s);}
  if(s.textContent!==css)s.textContent=css;
}
for(const o of ops){
  if(o.kind==='struct'){const r=structOp(o);if(r)found++;else missing++;continue;}
  if(o.kind==='token'){
    const root=document.documentElement,k='token|'+o.name;
    if(!R.orig.has(k))R.orig.set(k,{el:root,prev:root.style.getPropertyValue(o.name)});
    const e=R.orig.get(k);
    if(o.inline!==null){root.style.setProperty(o.name,o.inline);e.exp=[o.name,o.inline];}
    else{if(e.prev)root.style.setProperty(o.name,e.prev);else root.style.removeProperty(o.name);e.exp=null;}
    if(o.rules.length)R.rules.set(o.name,o.rules);else R.rules.delete(o.name);
    rebuild();found++;continue;
  }
  const e=find(o.t);
  if(!e){missing++;continue;}
  found++;
  let reg=R.orig.get(o.key);
  if(reg&&reg.el!==e){reg=null;}
  if(!reg){
    reg={el:e};
    if(o.kind==='style'){reg.prev=[e.style.getPropertyValue(o.prop),e.style.getPropertyPriority(o.prop)];reg.had=e.hasAttribute('style');}
    else if(o.kind==='class')reg.prev=e.getAttribute('class');
    else if(o.kind==='text')reg.prev=e.innerHTML;
    else if(o.kind==='attr')reg.prev=e.getAttribute(o.name);
    R.orig.set(o.key,reg);
  }
  if(o.set){
    if(o.kind==='style'){if(o.value==='')e.style.removeProperty(o.prop);else e.style.setProperty(o.prop,o.value);reg.exp=[o.prop,e.style.getPropertyValue(o.prop)];}
    else if(o.kind==='class'){for(const c of o.remove)e.classList.remove(c);for(const c of o.add)e.classList.add(c);}
    else if(o.kind==='text'){e.textContent=o.text;}
    else if(o.kind==='attr'){if(o.value===null)e.removeAttribute(o.name);else e.setAttribute(o.name,o.value);}
  }else{
    if(o.kind==='style'){if(reg.prev[0]==='')e.style.removeProperty(o.prop);else e.style.setProperty(o.prop,reg.prev[0],reg.prev[1]);if(!reg.had&&!e.style.length)e.removeAttribute('style');}
    else if(o.kind==='class'){if(reg.prev===null)e.removeAttribute('class');else e.setAttribute('class',reg.prev);}
    else if(o.kind==='text'){e.innerHTML=reg.prev;}
    else if(o.kind==='attr'){if(reg.prev===null)e.removeAttribute(o.name);else e.setAttribute(o.name,reg.prev);}
    R.orig.delete(o.key);
  }
}
return [found,missing];
"#;

/// Structure operations on the live DOM (kind `struct`). Each applied operation leaves a record
/// in `R.struct` (by change key) with `undo()` and `ok()`: `ok` is false once something else
/// (a React re-render) moved or removed what the operation put there. Applying an operation whose
/// record is still `ok` does nothing, so replaying the whole session is safe.
const STRUCT_JS: &str = r#"
function sBuild(s){
  if(s.kind==='component'){
    const d=document.createElement('div');
    d.setAttribute('data-pyro-placeholder',s.name);
    d.style.cssText='display:block;min-height:24px;padding:8px 12px;border:1px dashed #8a8a8a;border-radius:6px;background:rgba(120,120,255,.08);color:#667;font:12px/16px ui-monospace,monospace';
    d.textContent='\u2039'+s.name+'\u203a'+(s.text?' '+s.text:'');
    return d;
  }
  const e=document.createElement(s.tag);
  for(const c of s.classes||[])e.classList.add(c);
  for(const [k,v] of s.attrs||[])e.setAttribute(k,v);
  if(s.text)e.appendChild(document.createTextNode(s.text));
  for(const c of s.children||[])e.appendChild(sBuild(c));
  return e;
}
function sAt(parent,idx,node){const k=parent.children[idx];if(k)parent.insertBefore(node,k);else parent.appendChild(node);}
function sOrder(list){return list.slice().sort((a,b)=>a.compareDocumentPosition(b)&Node.DOCUMENT_POSITION_FOLLOWING?-1:1);}
function sSnap(){
  // Where every node a structure operation touched is now: what a re-render would disturb.
  const S=R.struct;const snap=new Map();
  if(S)for(const v of S.values())for(const n of v.nodes)snap.set(n,n.parentNode);
  R.snap=snap;
}
function sOk(){
  if(!R.snap)return true;
  for(const [n,p] of R.snap){if(n.parentNode!==p)return false;}
  return true;
}
function structOp(o){
  const S=R.struct||(R.struct=new Map());
  R.structOk=sOk;
  const had=S.get(o.key);
  if(had){
    if(o.set&&sOk())return true;
    try{had.undo();}catch(_){}
    S.delete(o.key);
    sSnap();
    if(!o.set)return true;
  }
  if(!o.set)return true;
  let rec=null;
  if(o.op==='noop'){rec={undo(){},nodes:[]};}
  else if(o.op==='insert'){
    const p=find(o.t);if(!p)return false;
    const n=sBuild(o.spec);n.setAttribute('data-pyro-preview','1');sAt(p,o.index,n);
    rec={undo(){n.remove();},nodes:[n]};
  }else if(o.op==='move'||o.op==='reorder'){
    const n=find(o.t);if(!n)return false;
    const np=o.op==='move'?find(o.p):n.parentNode;if(!np||n.contains(np))return false;
    const op=n.parentNode,nx=n.nextSibling;
    n.remove();sAt(np,o.index,n);
    rec={undo(){op.insertBefore(n,nx&&nx.parentNode===op?nx:null);},nodes:[n]};
  }else if(o.op==='wrap'){
    const ts=sOrder(o.ts.map(find).filter(Boolean));if(!ts.length||ts.length!==o.ts.length)return false;
    const w=sBuild(o.spec);w.setAttribute('data-pyro-preview','1');
    const olds=ts.map(t=>({p:t.parentNode,n:t.nextSibling}));
    ts[0].parentNode.insertBefore(w,ts[0]);
    for(const t of ts)w.appendChild(t);
    rec={undo(){for(let i=ts.length-1;i>=0;i--){const x=olds[i];x.p.insertBefore(ts[i],x.n&&x.n.parentNode===x.p?x.n:null);}w.remove();},nodes:[w,...ts]};
  }else if(o.op==='unwrap'){
    const w=find(o.t);if(!w||!w.parentNode)return false;
    const p=w.parentNode,nx=w.nextSibling,kids=[...w.childNodes];
    for(const k of kids)p.insertBefore(k,w);
    w.remove();
    rec={undo(){p.insertBefore(w,nx&&nx.parentNode===p?nx:null);for(const k of kids)w.appendChild(k);},nodes:[w,...kids]};
  }else if(o.op==='delete'){
    const n=find(o.t);if(!n||!n.parentNode)return false;
    const p=n.parentNode,nx=n.nextSibling;n.remove();
    rec={undo(){p.insertBefore(n,nx&&nx.parentNode===p?nx:null);},nodes:[n]};
  }else if(o.op==='duplicate'){
    const n=find(o.t);if(!n||!n.parentNode)return false;
    const c=n.cloneNode(true);c.setAttribute('data-pyro-preview','1');n.after(c);
    rec={undo(){c.remove();},nodes:[c]};
  }else return false;
  S.set(o.key,rec);
  sSnap();
  return true;
}
"#;

/// Forgets overrides without restoring: the source holds them now.
const RELEASE: &str = r#"
const R=window.__pyroEdit;
if(!R)return [0,0];
let n=0;
function rebuild(){
  let s=document.getElementById('__pyro-edit-tokens');
  const css=R.rules?[...R.rules.values()].flat().join('\n'):'';
  if(!css){if(s)s.remove();return;}
  if(s&&s.textContent!==css)s.textContent=css;
}
for(const o of ops){
  if(o.kind==='token'){
    document.documentElement.style.removeProperty(o.name);
    if(R.rules)R.rules.delete(o.name);
    R.orig.delete('token|'+o.name);
    rebuild();n++;continue;
  }
  const reg=R.orig.get(o.key);
  if(o.kind==='style'){
    const e=reg?reg.el:find(o.t);
    if(e){e.style.removeProperty(o.prop);if(!(reg&&reg.had)&&!e.style.length)e.removeAttribute('style');}
  }
  R.orig.delete(o.key);n++;
}
return [n,0];
"#;

/// `"ok"` while this page still carries what the session applied.
const CHECK_JS: &str = r#"(function(){const R=window.__pyroEdit;if(!R)return 'lost';if(R.struct&&R.structOk&&!R.structOk())return 'stale';for(const [k,v] of R.orig){if(!v.el.isConnected)return 'stale';if(v.exp&&v.el.style.getPropertyValue(v.exp[0])!==v.exp[1])return 'stale';}return 'ok';})()"#;

const DARK_JS: &str = r#"(function(){
const s={class:false,attr:null,media:false,light_dark:false};
function walk(list){for(const r of list){
  if(r.selectorText!==undefined){const t=r.selectorText;if(/\.dark\b/.test(t))s.class=true;if(/\[data-theme\s*=\s*["']?dark/.test(t))s.attr='data-theme';}
  const txt=(r.media&&r.media.mediaText)||r.conditionText||'';
  if(/prefers-color-scheme/.test(txt))s.media=true;
  if(r.style&&/light-dark\(/.test(r.style.cssText||''))s.light_dark=true;
  if(r.cssRules&&r.cssRules.length)walk(r.cssRules);
}}
for(const sh of document.styleSheets){let l;try{l=sh.cssRules}catch(e){continue}if(l)walk(l);}
return s;})()"#;

/// Custom properties declared on the root (and the dark variants), with their usage counts.
const TOKENS_JS: &str = r#"(function(){
const rootish=t=>t.split(',').map(x=>x.trim()).some(x=>x===':root'||x==='html'||x===':host'||x==='html:root'||x===':root:root');
const darkish=t=>/\.dark\b|\[data-theme\s*=\s*["']?dark/.test(t);
const tokens=new Map(),usage=new Map();
function sheetId(s){const o=s.ownerNode;return (o&&o.getAttribute&&o.getAttribute('data-vite-dev-id'))||null;}
function walk(list,sid,dark){for(const r of list){
  if(r.selectorText!==undefined&&r.style){
    const t=r.selectorText;
    if(rootish(t)||darkish(t)){
      const isDark=dark||darkish(t);
      for(let i=0;i<r.style.length;i++){const n=r.style[i];if(!n.startsWith('--'))continue;
        const v=r.style.getPropertyValue(n).trim();
        let e=tokens.get(n);if(!e){e={name:n,value:'',dark:null,file:sid};tokens.set(n,e);}
        if(isDark)e.dark=v;else{e.value=v;if(sid)e.file=sid;}}
    }
    const css=r.style.cssText||'';
    if(css.indexOf('var(')>=0){const seen=new Set();for(const m of css.matchAll(/var\(\s*(--[\w-]+)/g)){if(seen.has(m[1]))continue;seen.add(m[1]);usage.set(m[1],(usage.get(m[1])||0)+1);}}
  }
  const txt=(r.media&&r.media.mediaText)||'';
  if(r.cssRules&&r.cssRules.length)walk(r.cssRules,sid,dark||/prefers-color-scheme\s*:\s*dark/.test(txt));
}}
for(const sh of document.styleSheets){
  if(sh.ownerNode&&sh.ownerNode.id==='__pyro-edit-tokens')continue;
  let l;try{l=sh.cssRules}catch(e){continue}if(l)walk(l,sheetId(sh),false);}
const root=document.documentElement,cs=getComputedStyle(root);
const probe=document.createElement('i');probe.style.cssText='position:absolute;visibility:hidden;pointer-events:none';
root.appendChild(probe);
const out=[];
for(const e of tokens.values()){
  if(e.value===''&&e.dark===null)continue;
  const raw=(e.value||e.dark||'');
  let resolved=null;
  try{
    if(/^(#|rgb|hsl|oklch|oklab|color\(|light-dark|color-mix|var\()/.test(raw)||e.name.startsWith('--color')){probe.style.color='';probe.style.color='var('+e.name+')';resolved=getComputedStyle(probe).color;}
    else if(/(rem|em|px|vw|vh|calc)/.test(raw)&&!/^[a-z-]+\(/.test(raw.replace(/^calc/,'x(')+'')){probe.style.paddingLeft='';probe.style.paddingLeft='var('+e.name+')';resolved=getComputedStyle(probe).paddingLeft;}
    else resolved=cs.getPropertyValue(e.name).trim()||null;
  }catch(_){}
  out.push({name:e.name,value:e.value||e.dark||'',dark:e.value?e.dark:null,resolved,usage:usage.get(e.name)||0,file:e.file});
}
probe.remove();
return out;})()"#;
