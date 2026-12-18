//! The ARIA tree of an element, as Playwright's `locator.ariaSnapshot()` and
//! `toMatchAriaSnapshot()` see it (their default mode): elements with an ARIA
//! role, with their accessible name, states and text, and no generic
//! containers. The `read: "aria"` step returns it as JSON; the client renders
//! it as YAML and matches templates against it.
//!
//! Node: `{role, name, checked?, disabled?, expanded?, level?, pressed?,
//! selected?, props: {url?, placeholder?}, children: [string | node]}`. The
//! root is a `fragment` holding the element's own node (or its content when
//! it has no role).
//!
//! `mode: "ai"` (`aria_tree_ai`) is Playwright's AI snapshot: elements
//! hidden for ARIA but visible on screen are kept, elements without a role
//! are `generic`, and visible elements that receive pointer events get a
//! ref (`ref: "e5"`, `f1e5` in a child frame) that the `ariaRef` locator
//! finds again; nodes also carry `active` and `cursor: "pointer"`.
use std::cell::RefCell;
use std::rc::{Rc, Weak};

use pyro_dom::layout::Layout;
use pyro_dom::{Dom, NodeId, NodeKind};
use pyro_webapi::PageDom;
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

use super::driver::{
    accessible_name_in_with_owns, attr, hidden_for_aria, js_number, local, natively_disabled, role_of_str,
    AriaOwnsCache, FxHashMap as HashMap, FxHashSet as HashSet, NameVisited, PseudoContent,
};

/// Most nodes one snapshot holds; past it the read fails instead of
/// building an unbounded reply.
const MAX_NODES: usize = 50_000;

#[inline]
fn is_checked_role(r: &str) -> bool {
    matches!(r, "checkbox" | "menuitemcheckbox" | "option" | "radio" | "switch" | "menuitemradio" | "treeitem")
}

#[inline]
fn is_disabled_role(r: &str) -> bool {
    matches!(
        r,
        "application"
            | "button"
            | "composite"
            | "gridcell"
            | "group"
            | "input"
            | "link"
            | "menuitem"
            | "scrollbar"
            | "separator"
            | "tab"
            | "checkbox"
            | "columnheader"
            | "combobox"
            | "grid"
            | "listbox"
            | "menu"
            | "menubar"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "option"
            | "radio"
            | "radiogroup"
            | "row"
            | "rowheader"
            | "searchbox"
            | "select"
            | "slider"
            | "spinbutton"
            | "switch"
            | "tablist"
            | "textbox"
            | "toolbar"
            | "tree"
            | "treegrid"
            | "treeitem"
    )
}

#[inline]
fn is_expanded_role(r: &str) -> bool {
    matches!(
        r,
        "application"
            | "button"
            | "checkbox"
            | "combobox"
            | "gridcell"
            | "link"
            | "listbox"
            | "menuitem"
            | "row"
            | "rowheader"
            | "tab"
            | "treeitem"
            | "columnheader"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "switch"
    )
}

#[inline]
fn is_level_role(r: &str) -> bool {
    matches!(r, "heading" | "listitem" | "row" | "treeitem")
}

#[inline]
fn is_selected_role(r: &str) -> bool {
    matches!(r, "gridcell" | "option" | "row" | "tab" | "rowheader" | "columnheader" | "treeitem")
}

#[derive(Clone, Copy)]
enum TriState {
    False,
    True,
    Mixed,
}

impl Serialize for TriState {
    #[inline]
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            TriState::False => serializer.serialize_bool(false),
            TriState::True => serializer.serialize_bool(true),
            TriState::Mixed => serializer.serialize_str("mixed"),
        }
    }
}

enum Child {
    Space,
    Text(String),
    Node(AriaNode),
}

pub(super) struct AriaNode {
    role: &'static str,
    name: String,
    checked: Option<TriState>,
    disabled: Option<bool>,
    expanded: Option<bool>,
    level: Option<u32>,
    pressed: Option<TriState>,
    selected: Option<bool>,
    url: Option<String>,
    placeholder: Option<String>,
    children: Vec<Child>,
    /// AI mode: the element's ref, whether it is the document's
    /// `activeElement`, and whether its cursor is `pointer`.
    aria_ref: Option<String>,
    active: bool,
    pointer: bool,
}

impl AriaNode {
    #[inline]
    fn new(role: &'static str, name: String) -> AriaNode {
        AriaNode {
            role,
            name,
            checked: None,
            disabled: None,
            expanded: None,
            level: None,
            pressed: None,
            selected: None,
            url: None,
            placeholder: None,
            children: Vec::new(),
            aria_ref: None,
            active: false,
            pointer: false,
        }
    }
}

struct PropsSer<'a> {
    url: Option<&'a str>,
    placeholder: Option<&'a str>,
}

impl Serialize for PropsSer<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let len = usize::from(self.url.is_some()) + usize::from(self.placeholder.is_some());
        let mut map = serializer.serialize_map(Some(len))?;
        if let Some(url) = self.url {
            map.serialize_entry("url", url)?;
        }
        if let Some(placeholder) = self.placeholder {
            map.serialize_entry("placeholder", placeholder)?;
        }
        map.end()
    }
}

struct ChildrenSer<'a>(&'a [Child]);

impl Serialize for ChildrenSer<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for c in self.0 {
            match c {
                Child::Space => {}
                Child::Text(t) => seq.serialize_element(t)?,
                Child::Node(n) => seq.serialize_element(n)?,
            }
        }
        seq.end()
    }
}

impl Serialize for AriaNode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("role", self.role)?;
        map.serialize_entry("name", &self.name)?;
        if self.active {
            map.serialize_entry("active", &true)?;
        }
        if let Some(r) = &self.aria_ref {
            map.serialize_entry("ref", r)?;
            if self.pointer {
                map.serialize_entry("cursor", "pointer")?;
            }
        }
        if let Some(v) = self.checked {
            map.serialize_entry("checked", &v)?;
        }
        if let Some(v) = self.disabled {
            map.serialize_entry("disabled", &v)?;
        }
        if let Some(v) = self.expanded {
            map.serialize_entry("expanded", &v)?;
        }
        if let Some(v) = self.level {
            map.serialize_entry("level", &v)?;
        }
        if let Some(v) = self.pressed {
            map.serialize_entry("pressed", &v)?;
        }
        if let Some(v) = self.selected {
            map.serialize_entry("selected", &v)?;
        }
        map.serialize_entry(
            "props",
            &PropsSer { url: self.url.as_deref(), placeholder: self.placeholder.as_deref() },
        )?;
        map.serialize_entry("children", &ChildrenSer(&self.children))?;
        map.end()
    }
}

#[derive(Serialize)]
struct IframeRef<'a> {
    #[serde(rename = "ref")]
    ref_id: &'a str,
    #[serde(rename = "frameId")]
    frame_id: &'a str,
}

/// Serializes an `AriaNode` with an `"iframes"` field directly to JSON without
/// building an intermediate `serde_json::Value` tree or `#[serde(flatten)]` buffering.
struct AriaNodeWithIframes<'a> {
    node: &'a AriaNode,
    iframes: &'a [(String, String)],
}

impl Serialize for AriaNodeWithIframes<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("role", self.node.role)?;
        map.serialize_entry("name", &self.node.name)?;
        if self.node.active {
            map.serialize_entry("active", &true)?;
        }
        if let Some(r) = &self.node.aria_ref {
            map.serialize_entry("ref", r)?;
            if self.node.pointer {
                map.serialize_entry("cursor", "pointer")?;
            }
        }
        if let Some(v) = self.node.checked {
            map.serialize_entry("checked", &v)?;
        }
        if let Some(v) = self.node.disabled {
            map.serialize_entry("disabled", &v)?;
        }
        if let Some(v) = self.node.expanded {
            map.serialize_entry("expanded", &v)?;
        }
        if let Some(v) = self.node.level {
            map.serialize_entry("level", &v)?;
        }
        if let Some(v) = self.node.pressed {
            map.serialize_entry("pressed", &v)?;
        }
        if let Some(v) = self.node.selected {
            map.serialize_entry("selected", &v)?;
        }
        map.serialize_entry(
            "props",
            &PropsSer { url: self.node.url.as_deref(), placeholder: self.node.placeholder.as_deref() },
        )?;
        map.serialize_entry("children", &ChildrenSer(&self.node.children))?;
        struct IframesSer<'a>(&'a [(String, String)]);
        impl Serialize for IframesSer<'_> {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
                for (r, fid) in self.0 {
                    seq.serialize_element(&IframeRef { ref_id: r, frame_id: fid })?;
                }
                seq.end()
            }
        }
        map.serialize_entry("iframes", &IframesSer(self.iframes))?;
        map.end()
    }
}

type SnapshotStamp = (u64, (u64, u64, u32, u32), u64);

#[inline]
fn snapshot_stamp(page: &PageDom, dom: &Dom, layout: &Layout) -> SnapshotStamp {
    let (obs, scroll) = layout.observation_stamp(dom);
    (page.id(), obs, scroll)
}

#[derive(Default)]
struct DefaultAriaCache {
    stamp: SnapshotStamp,
    root: Option<NodeId>,
    raw: Option<String>,
}

struct AiAriaCache {
    stamp: SnapshotStamp,
    root: NodeId,
    prefix: String,
    raw: String,
    iframes: Vec<(String, NodeId)>,
}

struct AgentAriaCache {
    stamp: SnapshotStamp,
    root: NodeId,
    prefix: String,
    opts: AgentSnapshotOptions,
    raw: String,
}

/// A document's refs: Playwright keeps one on each element (`_ariaRef`,
/// kept while its role and name stay the same) and the last AI snapshot's
/// ref → element map, which the `aria-ref` selector engine reads.
struct DocRefs {
    page: Weak<PageDom>,
    last_ref: u64,
    by_node: HashMap<NodeId, (String, String, String)>,
    last: HashMap<String, NodeId>,
}

thread_local! {
    static REFS: RefCell<Vec<DocRefs>> = const { RefCell::new(Vec::new()) };
    static DEFAULT_CACHE: RefCell<DefaultAriaCache> = RefCell::new(DefaultAriaCache::default());
    static AI_CACHE: RefCell<Option<AiAriaCache>> = const { RefCell::new(None) };
    static AGENT_CACHE: RefCell<Option<AgentAriaCache>> = const { RefCell::new(None) };
}

/// Forgets every snapshot's refs and caches: the thread's pages are gone (a
/// browser thread between two clients).
pub(crate) fn forget_refs() {
    REFS.with(|refs| refs.borrow_mut().clear());
    DEFAULT_CACHE.with(|c| *c.borrow_mut() = DefaultAriaCache::default());
    AI_CACHE.with(|c| *c.borrow_mut() = None);
    AGENT_CACHE.with(|c| *c.borrow_mut() = None);
}

fn is_page(w: &Weak<PageDom>, page: &PageDom) -> bool {
    w.strong_count() > 0 && std::ptr::eq(w.as_ptr(), page)
}

/// The element the last AI snapshot of `page` gave the ref `r`, if it is
/// still in that document (Playwright's `aria-ref` engine).
pub(super) fn ref_node(page: &PageDom, r: &str) -> Option<NodeId> {
    let node =
        REFS.with(|refs| refs.borrow().iter().find(|d| is_page(&d.page, page)).and_then(|d| d.last.get(r).copied()))?;
    let dom = page.dom.borrow();
    (dom.root_node(node, true).ok() == Some(page.document())).then_some(node)
}

/// AI mode's state for one walk.
struct Ai<'p> {
    prefix: &'p str,
    refs: DocRefs,
    /// `document.activeElement`: the focused element, else the body.
    active: Option<NodeId>,
    /// `<iframe>`s given a ref, in tree order.
    iframes: Vec<(String, NodeId)>,
}

struct Walk<'a, 'p> {
    dom: &'a Dom,
    layout: &'a Layout,
    doc: NodeId,
    count: usize,
    /// Playwright's `visited`: each element once, so an `aria-owns` target is
    /// not shown twice and an ownership cycle ends.
    visited: HashSet<NodeId>,
    ai: Option<Ai<'p>>,
    pseudo_content: PseudoContent,
    aria_owns: AriaOwnsCache,
    name_visited: NameVisited,
    option_selected: RefCell<pyro_dom::OptionSelectedCache>,
    has_shadows: bool,
    /// AI mode: whether the element being walked is shown (its text
    /// counts), and whether it is visible for ARIA (so its children need
    /// not look at their ancestors again).
    parent_visible: bool,
    parent_aria_visible: bool,
    /// Inherited `aria-disabled` state from DOM ancestors (`None` inside
    /// `aria-owns` subtrees whose DOM ancestors were not walked).
    parent_aria_disabled: Option<bool>,
}

/// Like [`squash`], but returns `s` directly with zero allocations when it is
/// already normalized ASCII.
fn squash_owned(s: String) -> String {
    let b = s.as_bytes();
    if b.is_empty() {
        return s;
    }
    if b[0] != b' ' && b[b.len() - 1] != b' ' {
        let mut prev_space = false;
        let mut clean = true;
        for &c in b {
            if c >= 0x80 || (c < 0x20) {
                clean = false;
                break;
            }
            if c == b' ' {
                if prev_space {
                    clean = false;
                    break;
                }
                prev_space = true;
            } else {
                prev_space = false;
            }
        }
        if clean {
            return s;
        }
    }
    squash(&s)
}

/// Playwright's `normalizeWhiteSpace`, single-pass without intermediate `Vec`.
fn squash(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(s.len());
    if s.is_ascii() {
        let mut first = true;
        for word in s.split_whitespace() {
            if !first {
                out.push(' ');
            }
            first = false;
            out.push_str(word);
        }
        return out;
    }
    let mut need_space = false;
    let mut any = false;
    for c in s.chars() {
        if matches!(c, '\u{200b}' | '\u{ad}') {
            continue;
        }
        if c.is_whitespace() {
            if any {
                need_space = true;
            }
        } else {
            if need_space {
                out.push(' ');
                need_space = false;
            }
            any = true;
            out.push(c);
        }
    }
    out
}

#[inline]
fn is_display_inline_cs(cs: Option<pyro_dom::style::ComputedStyle>) -> bool {
    cs.is_some_and(|c| c.box_kind == pyro_dom::style::BoxKind::Inline && !c.atomic_inline)
}

/// The typed ARIA tree under `root` (directly serializable without building
/// an intermediate `serde_json::Value` tree), or an error past the node budget.
pub(super) fn aria_node(dom: &Dom, layout: &Layout, doc: NodeId, root: NodeId) -> Result<AriaNode, String> {
    let mut w = Walk::new(dom, layout, doc, root, None);
    let mut top = AriaNode::new("fragment", String::new());
    // The root is checked against its ancestors too: inside a display:none
    // or aria-hidden subtree it gives an empty snapshot, as in Playwright.
    if !(dom.element(root).is_ok() && hidden_for_aria(dom, layout, root, true)) {
        w.visit(&mut top, root);
    }
    w.finish_node(top)
}

/// The tree under `root`, serialized directly to a `RawValue` and cached per
/// `(page, dom/style/scroll stamp, root)`.
pub(super) fn aria_tree_raw(page: &PageDom, root: NodeId) -> Result<Box<serde_json::value::RawValue>, String> {
    let dom = page.dom.borrow();
    let layout = page.layout();
    let stamp = snapshot_stamp(page, &dom, &layout);
    if let Some(hit) = DEFAULT_CACHE.with(|c| {
        let c = c.borrow();
        (c.stamp == stamp && c.root == Some(root)).then(|| c.raw.clone()).flatten()
    }) {
        if let Ok(raw) = serde_json::value::RawValue::from_string(hit) {
            return Ok(raw);
        }
    }
    let node = aria_node(&dom, &layout, page.document(), root)?;
    let json = serde_json::to_string(&node).unwrap_or_else(|_| "null".to_owned());
    let post_stamp = snapshot_stamp(page, &dom, &layout);
    DEFAULT_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        c.stamp = post_stamp;
        c.root = Some(root);
        c.raw = Some(json.clone());
    });
    Ok(serde_json::value::RawValue::from_string(json).expect("valid serialized json"))
}

/// The tree under `root`, or an error past the node budget.
pub(super) fn aria_tree(dom: &Dom, layout: &Layout, doc: NodeId, root: NodeId) -> Result<Value, String> {
    aria_node(dom, layout, doc, root).map(|n| serde_json::to_value(&n).unwrap_or(Value::Null))
}

/// Options for `mode: "agent"` direct `agent-browser` snapshot formatting.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AgentSnapshotOptions {
    #[serde(default)]
    pub interactive: bool,
    #[serde(default)]
    pub compact: bool,
    #[serde(default)]
    pub depth: Option<usize>,
    #[serde(default)]
    pub max_chars: Option<usize>,
    #[serde(default)]
    pub include_boxes: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AgentRefInfo {
    pub ref_id: String,
    pub role: &'static str,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AgentBox {
    #[serde(rename = "ref")]
    pub ref_id: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AgentSnapshotOutput {
    pub text: String,
    pub refs: std::collections::HashMap<String, AgentRefInfo>,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub boxes: Vec<AgentBox>,
}

fn walk_ai_with<R>(
    page: &Rc<PageDom>,
    root: NodeId,
    prefix: &str,
    f: impl FnOnce(&AriaNode, &Dom, &Layout, &Ai<'_>) -> R,
) -> Result<R, String> {
    let refs = REFS.with(|r| {
        let mut r = r.borrow_mut();
        r.retain(|d| d.page.strong_count() > 0);
        match r.iter().position(|d| is_page(&d.page, page)) {
            Some(i) => r.swap_remove(i),
            None => DocRefs { page: Rc::downgrade(page), last_ref: 0, by_node: HashMap::default(), last: HashMap::default() },
        }
    });
    let dom = page.dom.borrow();
    let layout = page.layout();
    let doc = page.document();
    let active = dom.active_element(doc).ok().flatten();
    let mut w = Walk::new(&dom, &layout, doc, root, Some(Ai { prefix, refs, active, iframes: Vec::new() }));
    if let Some(ai) = &mut w.ai {
        ai.refs.last.clear();
    }
    // Playwright checks the root against its ancestors as any element.
    w.parent_aria_visible = false;
    let mut top = AriaNode::new("fragment", String::new());
    w.visit(&mut top, root);
    let ai = w.ai.take().expect("ai walk");
    let res = match w.finish_node(top) {
        Ok(node) => Ok(f(&node, &dom, &layout, &ai)),
        Err(e) => Err(e),
    };
    REFS.with(|r| r.borrow_mut().push(ai.refs));
    res
}

/// The AI-mode tree under `root` (`ariaSnapshot({ mode: "ai" })`), new refs
/// named `{prefix}e{n}`, serialized directly to a `RawValue` (with `"iframes"`
/// populated via `resolve_frame`) and cached per `(page, stamp, root, prefix)`.
pub(super) fn aria_tree_ai_raw(
    page: &Rc<PageDom>,
    root: NodeId,
    prefix: &str,
    mut resolve_frame: impl FnMut(NodeId) -> Option<String>,
) -> Result<Box<serde_json::value::RawValue>, String> {
    let pre_stamp = {
        let dom = page.dom.borrow();
        let layout = page.layout();
        snapshot_stamp(page, &dom, &layout)
    };
    if let Some(hit) = AI_CACHE.with(|c| {
        let c = c.borrow();
        let entry = c.as_ref()?;
        if entry.stamp == pre_stamp && entry.root == root && entry.prefix == prefix && entry.iframes.is_empty() {
            Some(entry.raw.clone())
        } else {
            None
        }
    }) {
        if let Ok(raw) = serde_json::value::RawValue::from_string(hit) {
            return Ok(raw);
        }
    }
    walk_ai_with(page, root, prefix, |node, dom, layout, ai| {
        let frames: Vec<(String, String)> = ai
            .iframes
            .iter()
            .filter_map(|(r, owner)| resolve_frame(*owner).map(|fid| (r.clone(), fid)))
            .collect();
        let wrapped = AriaNodeWithIframes { node, iframes: &frames };
        let json = serde_json::to_string(&wrapped).unwrap_or_else(|_| "null".to_owned());
        let post_stamp = snapshot_stamp(page, dom, layout);
        AI_CACHE.with(|c| {
            *c.borrow_mut() = Some(AiAriaCache {
                stamp: post_stamp,
                root,
                prefix: prefix.to_owned(),
                raw: json.clone(),
                iframes: ai.iframes.clone(),
            });
        });
        AGENT_CACHE.with(|c| {
            let mut c = c.borrow_mut();
            if c.as_ref().is_some_and(|e| e.root != root || e.prefix != prefix) {
                *c = None;
            }
        });
        serde_json::value::RawValue::from_string(json).expect("valid serialized json")
    })
}

/// Direct `agent-browser` snapshot rendering without building an intermediate
/// `serde_json::Value` tree, cached per `(page, stamp, root, prefix, opts)`.
pub(super) fn aria_tree_agent_raw(
    page: &Rc<PageDom>,
    root: NodeId,
    prefix: &str,
    opts: &AgentSnapshotOptions,
) -> Result<Box<serde_json::value::RawValue>, String> {
    let pre_stamp = {
        let dom = page.dom.borrow();
        let layout = page.layout();
        snapshot_stamp(page, &dom, &layout)
    };
    if let Some(hit) = AGENT_CACHE.with(|c| {
        let c = c.borrow();
        let entry = c.as_ref()?;
        if entry.stamp == pre_stamp && entry.root == root && entry.prefix == prefix && entry.opts == *opts {
            Some(entry.raw.clone())
        } else {
            None
        }
    }) {
        if let Ok(raw) = serde_json::value::RawValue::from_string(hit) {
            return Ok(raw);
        }
    }
    walk_ai_with(page, root, prefix, |node, dom, layout, ai| {
        let mut out = render_agent_snapshot(node, opts);
        if opts.include_boxes && !out.refs.is_empty() {
            let mut keys: Vec<&String> = out.refs.keys().collect();
            keys.sort();
            keys.truncate(64);
            let mut boxes = Vec::with_capacity(keys.len());
            for r in keys {
                if let Some(&id) = ai.refs.last.get(r) {
                    if !layout.in_hidden_contents(dom, id) {
                        if let Some(rect) = layout.client_rect(dom, id) {
                            if rect.width > 0.0 && rect.height > 0.0 {
                                boxes.push(AgentBox {
                                    ref_id: format!("@{r}"),
                                    x: rect.x,
                                    y: rect.y,
                                    width: rect.width,
                                    height: rect.height,
                                });
                            }
                        }
                    }
                }
            }
            out.boxes = boxes;
        }
        let json = serde_json::to_string(&out).unwrap_or_else(|_| "null".to_owned());
        let post_stamp = snapshot_stamp(page, dom, layout);
        AGENT_CACHE.with(|c| {
            *c.borrow_mut() = Some(AgentAriaCache {
                stamp: post_stamp,
                root,
                prefix: prefix.to_owned(),
                opts: opts.clone(),
                raw: json.clone(),
            });
        });
        AI_CACHE.with(|c| {
            let mut c = c.borrow_mut();
            if c.as_ref().is_some_and(|e| e.root != root || e.prefix != prefix) {
                *c = None;
            }
        });
        serde_json::value::RawValue::from_string(json).expect("valid serialized json")
    })
}

impl<'a, 'p> Walk<'a, 'p> {
    fn new(dom: &'a Dom, layout: &'a Layout, doc: NodeId, root: NodeId, ai: Option<Ai<'p>>) -> Self {
        let parent_aria_disabled =
            Some(dom.parent_element(root).ok().flatten().is_some_and(|p| aria_disabled(dom, p, true)));
        Walk {
            dom,
            layout,
            doc,
            count: 0,
            visited: HashSet::default(),
            ai,
            pseudo_content: PseudoContent::new(),
            aria_owns: AriaOwnsCache::new(),
            name_visited: RefCell::new(Default::default()),
            option_selected: RefCell::new(Default::default()),
            has_shadows: dom.shadow_root_count() != 0,
            parent_visible: true,
            parent_aria_visible: true,
            parent_aria_disabled,
        }
    }

    fn finish_node(&self, mut top: AriaNode) -> Result<AriaNode, String> {
        if self.count > MAX_NODES {
            return Err(format!("the aria snapshot has more than {MAX_NODES} nodes"));
        }
        normalize_text(&mut top);
        normalize_generic(&mut top);
        Ok(top)
    }

    fn visit(&mut self, parent: &mut AriaNode, id: NodeId) {
        self.count += 1;
        if self.count > MAX_NODES {
            return;
        }
        let dom = self.dom;
        match dom.node(id).map(|n| &n.kind) {
            Ok(NodeKind::Text(t) | NodeKind::CData(t)) => {
                if self.parent_visible && parent.role != "textbox" && !t.is_empty() {
                    parent.children.push(Child::Text(t.to_string()));
                }
                return;
            }
            Ok(NodeKind::Element(_)) => {}
            _ => return,
        }
        if !self.visited.insert(id) {
            return;
        }
        // AI mode ("ariaOrVisible"): an element hidden for ARIA but shown
        // on screen stays, and a hidden one's children are still walked.
        let cs = self.layout.style().computed(dom, id);
        let (visible, aria_visible, cached_box_visible) = if self.ai.is_some() {
            let aria_visible = !hidden_for_aria(dom, self.layout, id, !self.parent_aria_visible);
            if aria_visible {
                (true, true, None)
            } else {
                let bv = self.box_visible_cs(id, cs);
                (bv, false, Some(bv))
            }
        } else if hidden_for_aria(dom, self.layout, id, false) {
            return;
        } else {
            (true, true, None)
        };
        let owned: Vec<NodeId> = attr(dom, id, "aria-owns")
            .map(|v| v.split_whitespace().filter_map(|i| dom.get_element_by_id(self.doc, i).ok().flatten()).collect())
            .unwrap_or_default();
        // An owned element can sit anywhere: like Playwright's
        // isElementHiddenForAria, its display:none / aria-hidden ancestors
        // hide it too, not only its own style. (AI mode checks each one as
        // it visits it.)
        let owned: Vec<NodeId> = if self.ai.is_some() || owned.is_empty() {
            owned
        } else {
            owned.into_iter().filter(|&o| !hidden_for_aria(dom, self.layout, o, true)).collect()
        };
        let saved = (self.parent_visible, self.parent_aria_visible, self.parent_aria_disabled);
        let cur_aria_disabled = match attr(dom, id, "aria-disabled") {
            Some(v) if v.eq_ignore_ascii_case("true") => Some(true),
            Some(v) if v.eq_ignore_ascii_case("false") => Some(false),
            _ => self.parent_aria_disabled,
        };
        (self.parent_visible, self.parent_aria_visible, self.parent_aria_disabled) =
            (visible, aria_visible, cur_aria_disabled);
        match if visible { self.node_for(id, cs, cached_box_visible) } else { None } {
            Some(mut node) => {
                self.content(&mut node, id, cs, &owned);
                parent.children.push(Child::Node(node));
            }
            None => self.content(parent, id, cs, &owned),
        }
        (self.parent_visible, self.parent_aria_visible, self.parent_aria_disabled) = saved;
    }

    fn box_visible_cs(&self, id: NodeId, cs: Option<pyro_dom::style::ComputedStyle>) -> bool {
        box_visible_with_cs(self.dom, self.layout, id, cs)
    }

    /// Playwright's `computeAriaRef` (refs "interactable"), `active` and
    /// the cursor, for a node of the AI tree.
    fn ai_fields(
        &mut self,
        node: &mut AriaNode,
        id: NodeId,
        cs: Option<pyro_dom::style::ComputedStyle>,
        pointer_events: bool,
        cached_box_visible: Option<bool>,
    ) {
        let Some(ai) = &self.ai else { return };
        node.active = ai.active == Some(id);
        if !pointer_events || !cached_box_visible.unwrap_or_else(|| self.box_visible_cs(id, cs)) {
            return;
        }
        let pointer = self.layout.computed_style_value(self.dom, id, "cursor") == "pointer";
        let ai = self.ai.as_mut().expect("ai walk");
        let refs = &mut ai.refs;
        let r = match refs.by_node.get(&id) {
            Some((role, name, r)) if role == node.role && *name == node.name => r.clone(),
            _ => {
                refs.last_ref += 1;
                let r = format!("{}e{}", ai.prefix, refs.last_ref);
                refs.by_node.insert(id, (node.role.to_owned(), node.name.clone(), r.clone()));
                r
            }
        };
        refs.last.insert(r.clone(), id);
        if node.role == "iframe" {
            ai.iframes.push((r.clone(), id));
        }
        node.aria_ref = Some(r);
        node.pointer = pointer;
    }

    /// Playwright's `toAriaNode`: `None` for elements without a role.
    fn node_for(
        &mut self,
        id: NodeId,
        cs: Option<pyro_dom::style::ComputedStyle>,
        cached_box_visible: Option<bool>,
    ) -> Option<AriaNode> {
        let dom = self.dom;
        let tag = local(dom, id);
        if tag == Some("iframe") {
            let mut n = AriaNode::new("iframe", String::new());
            if self.ai.is_some() {
                self.ai_fields(&mut n, id, cs, true, cached_box_visible);
            }
            return Some(n);
        }
        // AI mode's `includeGenericRole`: no role is `generic`.
        let r = match role_of_str(dom, id) {
            Some(r) => r,
            None if self.ai.is_some() => "generic",
            None => return None,
        };
        if matches!(r, "presentation" | "none") {
            return None;
        }
        // Playwright's `computeBox` calls only `display: inline` inline.
        if r == "generic" && only_text_child(dom, id) && is_display_inline_cs(cs) {
            return None;
        }
        let name = squash_owned(accessible_name_in_with_owns(
            dom,
            self.layout,
            self.doc,
            id,
            &self.pseudo_content,
            &self.aria_owns,
            &self.name_visited,
            self.parent_aria_visible,
        ));
        let mut n = AriaNode::new(r, name);
        if self.ai.is_some() {
            let pointer_events = !cs.is_some_and(|c| c.pointer_events_none);
            self.ai_fields(&mut n, id, cs, pointer_events, cached_box_visible);
        }
        if is_checked_role(r) {
            n.checked = Some(checked(dom, id, tag));
        }
        if is_disabled_role(r) {
            let ad = self.parent_aria_disabled.unwrap_or_else(|| aria_disabled(dom, id, true));
            n.disabled = Some(natively_disabled(dom, id) || ad);
        }
        if let Some(e) = expanded(dom, id, r, tag) {
            n.expanded = Some(e);
        }
        if is_level_role(r) {
            n.level = Some(level(dom, id, r, tag));
        }
        if r == "button" {
            n.pressed = Some(match attr(dom, id, "aria-pressed") {
                Some("true") => TriState::True,
                Some("mixed") => TriState::Mixed,
                _ => TriState::False,
            });
        }
        if is_selected_role(r) {
            let selected = if tag == Some("option") {
                dom.option_selected_cached_id(id, &mut self.option_selected.borrow_mut())
            } else {
                attr(dom, id, "aria-selected").is_some_and(|v| v.eq_ignore_ascii_case("true"))
            };
            n.selected = Some(selected);
        }
        if matches!(tag, Some("input" | "textarea")) {
            let ty = attr(dom, id, "type").unwrap_or("");
            if !(ty.eq_ignore_ascii_case("checkbox")
                || ty.eq_ignore_ascii_case("radio")
                || ty.eq_ignore_ascii_case("file"))
            {
                n.children.push(Child::Text(dom.value(id).unwrap_or_default()));
            }
        }
        Some(n)
    }

    /// Playwright's `processElement`: the element's content into `node`.
    fn content(&mut self, node: &mut AriaNode, id: NodeId, cs: Option<pyro_dom::style::ComputedStyle>, owned: &[NodeId]) {
        let dom = self.dom;
        let style = self.layout.style();
        let tag = local(dom, id);
        let block = tag == Some("br") || !is_display_inline_cs(cs);
        if block {
            node.children.push(Child::Space);
        }
        // CSS generated content (Playwright's `getCSSContent`), skipped when no
        // stylesheet in the document defines `::before`/`::after` content.
        let has_pseudo = *self.pseudo_content.get_or_init(|| style.may_have_generated_before_after(dom));
        let after = if has_pseudo {
            if let Some(before) =
                style.css_content(dom, id, Some(pyro_dom::style::PseudoElement::Before)).filter(|t| !t.is_empty())
            {
                node.children.push(Child::Text(before));
            }
            style.css_content(dom, id, Some(pyro_dom::style::PseudoElement::After)).filter(|t| !t.is_empty())
        } else {
            None
        };
        let assigned = if self.has_shadows && tag == Some("slot") {
            dom.assigned_nodes(id, false).unwrap_or_default()
        } else {
            Vec::new()
        };
        if !assigned.is_empty() {
            for c in assigned {
                self.visit(node, c);
            }
        } else {
            let mut child = dom.first_child(id).ok().flatten();
            if self.has_shadows {
                while let Some(c) = child {
                    if dom.assigned_slot(c).ok().flatten().is_none() {
                        self.visit(node, c);
                    }
                    child = dom.next_sibling(c).ok().flatten();
                }
                if let Some(shadow) = dom.shadow_root(id).ok().flatten() {
                    let mut child = dom.first_child(shadow).ok().flatten();
                    while let Some(c) = child {
                        self.visit(node, c);
                        child = dom.next_sibling(c).ok().flatten();
                    }
                }
            } else {
                while let Some(c) = child {
                    self.visit(node, c);
                    child = dom.next_sibling(c).ok().flatten();
                }
            }
        }
        if !owned.is_empty() {
            // AI mode: an owned element's ancestors are not this element's.
            let saved = (self.parent_aria_visible, self.parent_aria_disabled);
            if self.ai.is_some() {
                self.parent_aria_visible = false;
            }
            self.parent_aria_disabled = None;
            for &c in owned {
                self.visit(node, c);
            }
            (self.parent_aria_visible, self.parent_aria_disabled) = saved;
        }
        if let Some(after) = after {
            node.children.push(Child::Text(after));
        }
        if block {
            node.children.push(Child::Space);
        }
        if node.children.len() == 1 && matches!(&node.children[0], Child::Text(t) if *t == node.name) {
            node.children.clear();
        }
        if node.role == "link" {
            if let Some(href) = attr(dom, id, "href") {
                node.url = Some(href.to_owned());
            }
        } else if node.role == "textbox" {
            if let Some(p) = attr(dom, id, "placeholder").filter(|p| *p != node.name) {
                node.placeholder = Some(p.to_owned());
            }
        }
    }
}

/// Playwright's `computeBox(element).visible` (`isElementVisible`): shown
/// (`checkVisibility()` and `visibility: visible`, so not `hidden` or
/// `collapse`) with an area; a `display: contents` element through its
/// children (an element child visible, or a text child with a box).
pub(super) fn box_visible(dom: &Dom, layout: &Layout, id: NodeId) -> bool {
    box_visible_with_cs(dom, layout, id, layout.style().computed(dom, id))
}

fn box_visible_with_cs(dom: &Dom, layout: &Layout, id: NodeId, cs: Option<pyro_dom::style::ComputedStyle>) -> bool {
    if cs.is_some_and(|c| c.in_hidden_contents) {
        return false;
    }
    if cs.is_some_and(|c| c.display_contents) {
        let mut self_visible = None;
        return dom.children(id).into_iter().flatten().any(|c| match dom.node(c).map(|n| &n.kind) {
            Ok(NodeKind::Element(_)) => box_visible(dom, layout, c),
            Ok(NodeKind::Text(t)) => {
                !t.trim().is_empty()
                    && *self_visible.get_or_insert_with(|| layout.is_visible(dom, id))
                    && layout.text_rect(dom, c).is_some_and(|r| r.width > 0.0 && r.height > 0.0)
            }
            _ => false,
        });
    }
    !cs.is_some_and(|c| c.visibility_hidden)
        && layout.is_visible(dom, id)
        && layout.client_rect_already_visible(dom, id).is_some_and(|r| r.width > 0.0 && r.height > 0.0)
}

/// Like [`box_visible`], reusing an already-computed `client_rect` to avoid a
/// redundant layout query.
pub(super) fn box_visible_with_rect(
    dom: &Dom,
    layout: &Layout,
    id: NodeId,
    rect: Option<pyro_dom::layout::Rect>,
) -> bool {
    if layout.in_hidden_contents(dom, id) {
        return false;
    }
    if layout.style().computed(dom, id).is_some_and(|c| c.display_contents) {
        return box_visible(dom, layout, id);
    }
    layout.is_visible(dom, id)
        && !layout.style().has_visibility_hidden_inherited(dom, id)
        && rect.is_some_and(|r| r.width > 0.0 && r.height > 0.0)
}

fn only_text_child(dom: &Dom, id: NodeId) -> bool {
    let mut it = dom.children(id).into_iter().flatten();
    matches!((it.next(), it.next()), (Some(c), None) if matches!(dom.node(c).map(|n| &n.kind), Ok(NodeKind::Text(_))))
}

fn checked(dom: &Dom, id: NodeId, tag: Option<&str>) -> TriState {
    let is_input = tag == Some("input");
    if is_input && dom.control_state(id).ok().flatten().is_some_and(|c| c.indeterminate) {
        return TriState::Mixed;
    }
    let native = is_input
        && attr(dom, id, "type").is_some_and(|t| t.eq_ignore_ascii_case("checkbox") || t.eq_ignore_ascii_case("radio"));
    if native {
        return if dom.checked(id).unwrap_or(false) { TriState::True } else { TriState::False };
    }
    match attr(dom, id, "aria-checked") {
        Some("true") => TriState::True,
        Some("mixed") => TriState::Mixed,
        _ => TriState::False,
    }
}

/// Playwright's `hasExplicitAriaDisabled`: `aria-disabled` here or, through
/// `false`-less ancestors, above.
fn aria_disabled(dom: &Dom, id: NodeId, ancestor: bool) -> bool {
    let mut cur = Some(id);
    let mut is_ancestor = ancestor;
    while let Some(n) = cur {
        if !is_ancestor && !role_of_str(dom, n).is_some_and(is_disabled_role) {
            return false;
        }
        if let Some(v) = attr(dom, n, "aria-disabled") {
            if v.eq_ignore_ascii_case("true") {
                return true;
            }
            if v.eq_ignore_ascii_case("false") {
                return false;
            }
        }
        is_ancestor = true;
        cur = dom.parent_element(n).ok().flatten();
    }
    false
}

/// Playwright's `getAriaExpanded`, asked only for `kAriaExpandedRoles`: a
/// `<details>` (role `group`) is not one of them.
fn expanded(dom: &Dom, id: NodeId, role: &str, tag: Option<&str>) -> Option<bool> {
    if !is_expanded_role(role) {
        return None;
    }
    if tag == Some("details") {
        return Some(attr(dom, id, "open").is_some());
    }
    attr(dom, id, "aria-expanded").map(|v| v == "true")
}

fn heading_level(tag: Option<&str>) -> Option<u32> {
    match tag {
        Some("h1") => Some(1),
        Some("h2") => Some(2),
        Some("h3") => Some(3),
        Some("h4") => Some(4),
        Some("h5") => Some(5),
        Some("h6") => Some(6),
        _ => None,
    }
}

fn level(dom: &Dom, id: NodeId, role: &str, tag: Option<&str>) -> u32 {
    if let Some(l) = heading_level(tag) {
        return l;
    }
    if is_level_role(role) {
        // `Number(attr)` then `Number.isInteger(value) && value >= 1`.
        if let Some(v) = attr(dom, id, "aria-level").map(js_number).filter(|l| l.fract() == 0.0 && *l >= 1.0) {
            return if v > u32::MAX as f64 { u32::MAX } else { v as u32 };
        }
    }
    0
}

/// Playwright's `normalizeStringChildren`: adjacent text joined and
/// whitespace-normalized, a lone child equal to the name dropped.
fn normalize_text(node: &mut AriaNode) {
    let mut out = Vec::with_capacity(node.children.len());
    let mut buf = String::new();
    let flush = |buf: &mut String, out: &mut Vec<Child>| {
        if !buf.is_empty() {
            if !buf.bytes().all(|b| b == b' ') {
                let t = squash(buf);
                if !t.is_empty() {
                    out.push(Child::Text(t));
                }
            }
            buf.clear();
        }
    };
    for c in std::mem::take(&mut node.children) {
        match c {
            Child::Space => buf.push(' '),
            Child::Text(t) => buf.push_str(&t),
            Child::Node(mut n) => {
                flush(&mut buf, &mut out);
                normalize_text(&mut n);
                out.push(Child::Node(n));
            }
        }
    }
    flush(&mut buf, &mut out);
    if out.len() == 1 && matches!(&out[0], Child::Text(t) if *t == node.name) {
        out.clear();
    }
    node.children = out;
}

/// Playwright's `normalizeGenericRoles`: an unnamed `generic` with no
/// children, or (AI mode) with only one child that has a ref, gives way to
/// its children.
fn normalize_generic(node: &mut AriaNode) {
    let mut out = Vec::with_capacity(node.children.len());
    for c in std::mem::take(&mut node.children) {
        match c {
            Child::Space => {}
            Child::Text(t) => out.push(Child::Text(t)),
            Child::Node(mut n) => {
                normalize_generic(&mut n);
                let lone_refs = n.children.len() <= 1
                    && n.children.iter().all(|c| matches!(c, Child::Node(m) if m.aria_ref.is_some()));
                if n.role == "generic" && n.name.is_empty() && lone_refs {
                    out.append(&mut n.children);
                } else {
                    out.push(Child::Node(n));
                }
            }
        }
    }
    node.children = out;
}

const AGENT_INTERACTIVE_ROLES: &[&str] = &[
    "link",
    "button",
    "textbox",
    "searchbox",
    "checkbox",
    "radio",
    "switch",
    "combobox",
    "listbox",
    "option",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "slider",
    "spinbutton",
    "tab",
    "treeitem",
    "select",
    "input",
];

#[inline]
fn agent_is_interactive(node: &AriaNode) -> bool {
    AGENT_INTERACTIVE_ROLES.contains(&node.role) || (node.aria_ref.is_some() && node.pointer)
}

fn render_agent_snapshot(root: &AriaNode, opts: &AgentSnapshotOptions) -> AgentSnapshotOutput {
    let max_chars = opts.max_chars.unwrap_or(100_000);
    let mut text = String::with_capacity(max_chars.min(4096));
    let mut refs = std::collections::HashMap::new();
    let mut truncated = false;

    if opts.interactive {
        agent_collect_interactive(root, opts.depth, 0, max_chars, &mut text, &mut refs, &mut truncated);
    } else {
        agent_render_node(root, opts, 0, max_chars, &mut text, &mut refs, &mut truncated);
    }

    if text.len() > max_chars {
        let mut cut = max_chars;
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n… (snapshot truncated; use -i, -c, -d, or -s to narrow)");
        truncated = true;
    }

    AgentSnapshotOutput {
        text,
        refs,
        truncated,
        boxes: Vec::new(),
    }
}

fn agent_push_indent(out: &mut String, depth: usize) {
    const SPACES: &str = "                                ";
    let mut rem = depth * 2;
    while rem > 0 {
        let n = rem.min(SPACES.len());
        out.push_str(&SPACES[..n]);
        rem -= n;
    }
}

fn agent_collect_interactive(
    node: &AriaNode,
    max_depth: Option<usize>,
    depth: usize,
    max_chars: usize,
    out: &mut String,
    refs: &mut std::collections::HashMap<String, AgentRefInfo>,
    truncated: &mut bool,
) {
    if out.len() > max_chars {
        *truncated = true;
        return;
    }
    if let Some(limit) = max_depth {
        if depth > limit {
            return;
        }
    }
    if node.role != "fragment" && agent_is_interactive(node) {
        if let Some(ref r) = node.aria_ref {
            refs.insert(
                r.clone(),
                AgentRefInfo {
                    ref_id: r.clone(),
                    role: node.role,
                    name: node.name.clone(),
                },
            );
        }
        if !out.is_empty() {
            out.push('\n');
        }
        agent_write_node_line(out, node, 0, true);
        if out.len() > max_chars {
            *truncated = true;
            return;
        }
    }

    let next_depth = if node.role == "fragment" { depth } else { depth + 1 };
    for child in &node.children {
        if *truncated {
            return;
        }
        if let Child::Node(child_node) = child {
            agent_collect_interactive(child_node, max_depth, next_depth, max_chars, out, refs, truncated);
        }
    }
}

fn agent_render_node(
    node: &AriaNode,
    opts: &AgentSnapshotOptions,
    depth: usize,
    max_chars: usize,
    out: &mut String,
    refs: &mut std::collections::HashMap<String, AgentRefInfo>,
    truncated: &mut bool,
) {
    if out.len() > max_chars {
        *truncated = true;
        return;
    }
    if let Some(limit) = opts.depth {
        if depth > limit {
            return;
        }
    }

    if node.role == "fragment" {
        for child in &node.children {
            if *truncated {
                return;
            }
            agent_render_child(child, opts, depth, max_chars, out, refs, truncated);
        }
        return;
    }

    if let Some(ref r) = node.aria_ref {
        refs.insert(
            r.clone(),
            AgentRefInfo {
                ref_id: r.clone(),
                role: node.role,
                name: node.name.clone(),
            },
        );
    }

    let skip_wrapper = opts.compact
        && node.role == "generic"
        && node.name.is_empty()
        && !agent_is_interactive(node)
        && !node.active;

    if skip_wrapper {
        for child in &node.children {
            if *truncated {
                return;
            }
            agent_render_child(child, opts, depth, max_chars, out, refs, truncated);
        }
        return;
    }

    if node.name.is_empty() {
        let mut non_space = node.children.iter().filter(|c| !matches!(c, Child::Space));
        if let (Some(Child::Text(text)), None) = (non_space.next(), non_space.next()) {
            let t = text.trim();
            if !t.is_empty() {
                if !out.is_empty() {
                    out.push('\n');
                }
                agent_write_node_line(out, node, depth, false);
                out.push_str(": ");
                agent_push_quoted(out, t);
                return;
            }
        }
    }

    if !out.is_empty() {
        out.push('\n');
    }
    agent_write_node_line(out, node, depth, false);
    if out.len() > max_chars {
        *truncated = true;
        return;
    }
    for child in &node.children {
        if *truncated {
            return;
        }
        agent_render_child(child, opts, depth + 1, max_chars, out, refs, truncated);
    }
}

fn agent_render_child(
    child: &Child,
    opts: &AgentSnapshotOptions,
    depth: usize,
    max_chars: usize,
    out: &mut String,
    refs: &mut std::collections::HashMap<String, AgentRefInfo>,
    truncated: &mut bool,
) {
    match child {
        Child::Space => {}
        Child::Text(s) => {
            if out.len() > max_chars {
                *truncated = true;
                return;
            }
            if let Some(limit) = opts.depth {
                if depth > limit {
                    return;
                }
            }
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                if !out.is_empty() {
                    out.push('\n');
                }
                agent_push_indent(out, depth);
                out.push_str("- text: ");
                agent_push_quoted(out, trimmed);
            }
        }
        Child::Node(n) => agent_render_node(n, opts, depth, max_chars, out, refs, truncated),
    }
}

fn agent_write_node_line(out: &mut String, node: &AriaNode, depth: usize, ref_first: bool) {
    use std::fmt::Write as _;

    if ref_first {
        if let Some(ref r) = node.aria_ref {
            out.push('@');
            out.push_str(r);
            out.push(' ');
        }
        out.push('[');
        out.push_str(node.role);
        out.push(']');
    } else {
        agent_push_indent(out, depth);
        out.push_str("- ");
        out.push_str(node.role);
    }

    if !node.name.is_empty() {
        out.push(' ');
        agent_push_quoted(out, &node.name);
    }

    if !ref_first {
        if let Some(ref r) = node.aria_ref {
            out.push_str(" [ref=@");
            out.push_str(r);
            out.push(']');
        }
    }

    let mut has_attr = false;
    let open_attr = |out: &mut String, has_attr: &mut bool| {
        if *has_attr {
            out.push(' ');
        } else {
            out.push_str(" [");
            *has_attr = true;
        }
    };

    if let Some(level) = node.level {
        open_attr(out, &mut has_attr);
        let _ = write!(out, "level={level}");
    }
    if let Some(checked) = node.checked {
        match checked {
            TriState::True => {
                open_attr(out, &mut has_attr);
                out.push_str("checked");
            }
            TriState::Mixed => {
                open_attr(out, &mut has_attr);
                out.push_str("checked=mixed");
            }
            TriState::False => {}
        }
    }
    if node.disabled == Some(true) {
        open_attr(out, &mut has_attr);
        out.push_str("disabled");
    }
    if let Some(expanded) = node.expanded {
        open_attr(out, &mut has_attr);
        out.push_str(if expanded { "expanded" } else { "collapsed" });
    }
    if node.selected == Some(true) {
        open_attr(out, &mut has_attr);
        out.push_str("selected");
    }
    if matches!(node.pressed, Some(TriState::True)) {
        open_attr(out, &mut has_attr);
        out.push_str("pressed");
    }
    if node.active {
        open_attr(out, &mut has_attr);
        out.push_str("focused");
    }
    if ref_first {
        if let Some(val) = agent_extract_interactive_value(node) {
            open_attr(out, &mut has_attr);
            out.push_str("value=");
            agent_push_quoted(out, &val);
        }
    }
    if let Some(ref ph) = node.placeholder {
        if !ph.is_empty() {
            open_attr(out, &mut has_attr);
            out.push_str("placeholder=");
            agent_push_quoted(out, ph);
        }
    }
    if let Some(ref url) = node.url {
        if !url.is_empty() {
            open_attr(out, &mut has_attr);
            out.push_str("url=");
            out.push_str(url);
        }
    }
    if has_attr {
        out.push(']');
    }
}

fn agent_push_quoted(out: &mut String, s: &str) {
    out.push('"');
    if !s.bytes().any(|b| matches!(b, b'\n' | b'\r' | b'\\' | b'"')) {
        out.push_str(s);
    } else {
        for ch in s.chars() {
            match ch {
                '\n' => out.push(' '),
                '\r' => {}
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                _ => out.push(ch),
            }
        }
    }
    out.push('"');
}

fn agent_extract_interactive_value(node: &AriaNode) -> Option<String> {
        if !matches!(
            node.role,
            "textbox" | "searchbox" | "spinbutton" | "slider" | "combobox"
        ) {
            return None;
        }
        if node.role == "combobox" {
            let mut selected_names = Vec::new();
            for child in &node.children {
                match child {
                    Child::Text(s) => {
                        let t = s.trim();
                        if !t.is_empty() {
                            return Some(t.to_string());
                        }
                    }
                    Child::Node(cnode) => {
                        if cnode.role == "option" && cnode.selected == Some(true) {
                            if !cnode.name.is_empty() {
                                selected_names.push(cnode.name.as_str());
                            }
                        } else if cnode.role == "listbox" {
                            for lc in &cnode.children {
                                if let Child::Node(lopt) = lc {
                                    if lopt.role == "option"
                                        && lopt.selected == Some(true)
                                        && !lopt.name.is_empty()
                                    {
                                        selected_names.push(lopt.name.as_str());
                                    }
                                }
                            }
                        }
                    }
                    Child::Space => {}
                }
            }
            if !selected_names.is_empty() {
                return Some(selected_names.join(", "));
            }
            return None;
        }
        let mut parts = Vec::new();
        for child in &node.children {
            if let Child::Text(s) = child {
                if !s.is_empty() {
                    parts.push(s.as_str());
                }
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.concat())
        }
    }

    #[cfg(test)]
    mod interactive_value_tests {
        use super::*;

        fn leaf_node(role: &'static str, name: &str, r: &str, children: Vec<Child>) -> AriaNode {
            let mut node = AriaNode::new(role, name.to_string());
            node.aria_ref = Some(r.to_string());
            node.children = children;
            node
        }

        fn option_node(name: &str, selected: bool) -> AriaNode {
            let mut node = AriaNode::new("option", name.to_string());
            node.selected = Some(selected);
            node
        }

        #[test]
        fn agent_collect_interactive_renders_live_values() {
            let mut root = AriaNode::new("fragment", String::new());
            root.children = vec![
                Child::Node(leaf_node(
                    "spinbutton",
                    "Quantity",
                    "e1",
                    vec![Child::Text("3".to_string())],
                )),
                Child::Node(leaf_node(
                    "textbox",
                    "Name",
                    "e2",
                    vec![Child::Text("Alice".to_string())],
                )),
                Child::Node(leaf_node(
                    "combobox",
                    "Color",
                    "e3",
                    vec![
                        Child::Node(option_node("Red", false)),
                        Child::Node(option_node("Blue", true)),
                    ],
                )),
            ];
            let mut out = String::new();
            let mut refs = std::collections::HashMap::new();
            let mut truncated = false;
            agent_collect_interactive(&root, None, 0, 8000, &mut out, &mut refs, &mut truncated);
            assert!(out.contains(r#"@e1 [spinbutton] "Quantity" [value="3"]"#), "{out}");
            assert!(out.contains(r#"@e2 [textbox] "Name" [value="Alice"]"#), "{out}");
            assert!(out.contains(r#"@e3 [combobox] "Color" [value="Blue"]"#), "{out}");
        }
    }
