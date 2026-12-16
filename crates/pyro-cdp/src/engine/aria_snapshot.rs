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
use serde::{Serialize, Serializer};
use serde_json::Value;

use super::driver::{
    accessible_name_in_with_owns, attr, hidden_for_aria, js_number, local, natively_disabled, role_of_str,
    AriaOwnsCache, FxHashMap as HashMap, FxHashSet as HashSet, PseudoContent,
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
}

/// Forgets every snapshot's refs: the thread's pages are gone (a browser
/// thread between two clients).
pub(crate) fn forget_refs() {
    REFS.with(|refs| refs.borrow_mut().clear());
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
fn is_display_inline(style: &pyro_dom::style::StyleEngine, dom: &Dom, id: NodeId) -> bool {
    style.computed(dom, id).is_some_and(|c| c.box_kind == pyro_dom::style::BoxKind::Inline && !c.atomic_inline)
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

/// The tree under `root`, or an error past the node budget.
pub(super) fn aria_tree(dom: &Dom, layout: &Layout, doc: NodeId, root: NodeId) -> Result<Value, String> {
    aria_node(dom, layout, doc, root).map(|n| serde_json::to_value(&n).unwrap_or(Value::Null))
}

/// The AI-mode tree under `root` (`ariaSnapshot({ mode: "ai" })`), new refs
/// named `{prefix}e{n}`, and the `<iframe>`s it gave a ref. It becomes the
/// document's last snapshot for `ref_node`.
pub(super) fn aria_tree_ai(
    page: &Rc<PageDom>,
    root: NodeId,
    prefix: &str,
) -> Result<(Value, Vec<(String, NodeId)>), String> {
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
    REFS.with(|r| r.borrow_mut().push(ai.refs));
    let node = w.finish_node(top)?;
    let tree = serde_json::to_value(&node).unwrap_or(Value::Null);
    Ok((tree, ai.iframes))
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
        let (visible, aria_visible) = if self.ai.is_some() {
            let aria_visible = !hidden_for_aria(dom, self.layout, id, !self.parent_aria_visible);
            (aria_visible || self.box_visible(id), aria_visible)
        } else if hidden_for_aria(dom, self.layout, id, false) {
            return;
        } else {
            (true, true)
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
        match if visible { self.node_for(id) } else { None } {
            Some(mut node) => {
                self.content(&mut node, id, &owned);
                parent.children.push(Child::Node(node));
            }
            None => self.content(parent, id, &owned),
        }
        (self.parent_visible, self.parent_aria_visible, self.parent_aria_disabled) = saved;
    }

    fn box_visible(&self, id: NodeId) -> bool {
        box_visible(self.dom, self.layout, id)
    }

    /// Playwright's `computeAriaRef` (refs "interactable"), `active` and
    /// the cursor, for a node of the AI tree.
    fn ai_fields(&mut self, node: &mut AriaNode, id: NodeId, pointer_events: bool) {
        let Some(ai) = &self.ai else { return };
        node.active = ai.active == Some(id);
        if !pointer_events || !self.box_visible(id) {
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
    fn node_for(&mut self, id: NodeId) -> Option<AriaNode> {
        let dom = self.dom;
        let tag = local(dom, id);
        if tag == Some("iframe") {
            let mut n = AriaNode::new("iframe", String::new());
            if self.ai.is_some() {
                self.ai_fields(&mut n, id, true);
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
        let style = self.layout.style();
        // Playwright's `computeBox` calls only `display: inline` inline.
        if r == "generic" && only_text_child(dom, id) && is_display_inline(style, dom, id) {
            return None;
        }
        let name = squash(&accessible_name_in_with_owns(dom, self.layout, self.doc, id, &self.pseudo_content, &self.aria_owns));
        let mut n = AriaNode::new(r, name);
        if self.ai.is_some() {
            let pointer_events = !style.has_pointer_events_none(dom, id);
            self.ai_fields(&mut n, id, pointer_events);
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
    fn content(&mut self, node: &mut AriaNode, id: NodeId, owned: &[NodeId]) {
        let dom = self.dom;
        let style = self.layout.style();
        let tag = local(dom, id);
        let block = tag == Some("br") || !is_display_inline(style, dom, id);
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
    if layout.in_hidden_contents(dom, id) {
        return false;
    }
    if layout.style().computed(dom, id).is_some_and(|c| c.display_contents) {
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
    layout.is_visible(dom, id)
        && !layout.style().has_visibility_hidden_inherited(dom, id)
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
