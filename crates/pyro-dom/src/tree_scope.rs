//! Where a node is, kept up to date when it moves (as Blink does): the
//! `tree_flags` in every node header (connected, in a shadow tree) and, per
//! tree scope (a document or a shadow root), its elements by id and its
//! `<label>` elements by `for` (`element.labels`).
//!
//! A parentless node other than a document or shadow root has no flags, so
//! linking a node under a parent gives its subtree the parent's flags and
//! unlinking clears them: one traversal of the subtree, only when they change
//! (never for a subtree built detached, as parsers and `cloneNode` build
//! them; the fragment parser's host document is not connected either). The same traversal moves the subtree's ids between scopes, and
//! notices `<base>` elements entering or leaving a document tree.

use std::borrow::Borrow;
use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};

use indexmap::IndexSet;
use markup5ever::{local_name, ns, LocalName};
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

use crate::dom::Dom;
use crate::error::DomResult;
use crate::node::{tree_flags, Atom, ElementData, NodeId, NodeKind, NIL};

// ============================================================================
// RoleId + Lazy, mutation-maintained SemanticIndex on ScopeIndex
// ============================================================================

/// Compact 1-byte identifier covering all standard WAI-ARIA roles and implicit
/// HTML-AAM roles recognized by Playwright's `getByRole`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum RoleId {
    Alert = 0,
    Alertdialog,
    Application,
    Article,
    Banner,
    Blockquote,
    Button,
    Caption,
    Cell,
    Checkbox,
    Code,
    Columnheader,
    Combobox,
    Complementary,
    Contentinfo,
    Definition,
    Deletion,
    Dialog,
    Directory,
    Document,
    Emphasis,
    Feed,
    Figure,
    Form,
    Generic,
    Grid,
    Gridcell,
    Group,
    Heading,
    Img,
    Insertion,
    Link,
    List,
    Listbox,
    Listitem,
    Log,
    Main,
    Mark,
    Marquee,
    Math,
    Meter,
    Menu,
    Menubar,
    Menuitem,
    Menuitemcheckbox,
    Menuitemradio,
    Navigation,
    None,
    Note,
    Option,
    Paragraph,
    Presentation,
    Progressbar,
    Radio,
    Radiogroup,
    Region,
    Row,
    Rowgroup,
    Rowheader,
    Scrollbar,
    Search,
    Searchbox,
    Separator,
    Slider,
    Spinbutton,
    Status,
    Strong,
    Subscript,
    Superscript,
    Switch,
    Tab,
    Table,
    Tablist,
    Tabpanel,
    Term,
    Textbox,
    Time,
    Timer,
    Toolbar,
    Tooltip,
    Tree,
    Treegrid,
    Treeitem,
}

impl RoleId {
    /// Total number of `RoleId` variants.
    pub const COUNT: usize = 83;

    /// Parses a case-sensitive WAI-ARIA role token (matching Playwright's `VALID_ROLES`).
    #[inline]
    pub fn parse(s: &str) -> Option<RoleId> {
        Some(match s {
            "alert" => RoleId::Alert,
            "alertdialog" => RoleId::Alertdialog,
            "application" => RoleId::Application,
            "article" => RoleId::Article,
            "banner" => RoleId::Banner,
            "blockquote" => RoleId::Blockquote,
            "button" => RoleId::Button,
            "caption" => RoleId::Caption,
            "cell" => RoleId::Cell,
            "checkbox" => RoleId::Checkbox,
            "code" => RoleId::Code,
            "columnheader" => RoleId::Columnheader,
            "combobox" => RoleId::Combobox,
            "complementary" => RoleId::Complementary,
            "contentinfo" => RoleId::Contentinfo,
            "definition" => RoleId::Definition,
            "deletion" => RoleId::Deletion,
            "dialog" => RoleId::Dialog,
            "directory" => RoleId::Directory,
            "document" => RoleId::Document,
            "emphasis" => RoleId::Emphasis,
            "feed" => RoleId::Feed,
            "figure" => RoleId::Figure,
            "form" => RoleId::Form,
            "generic" => RoleId::Generic,
            "grid" => RoleId::Grid,
            "gridcell" => RoleId::Gridcell,
            "group" => RoleId::Group,
            "heading" => RoleId::Heading,
            "img" => RoleId::Img,
            "insertion" => RoleId::Insertion,
            "link" => RoleId::Link,
            "list" => RoleId::List,
            "listbox" => RoleId::Listbox,
            "listitem" => RoleId::Listitem,
            "log" => RoleId::Log,
            "main" => RoleId::Main,
            "mark" => RoleId::Mark,
            "marquee" => RoleId::Marquee,
            "math" => RoleId::Math,
            "meter" => RoleId::Meter,
            "menu" => RoleId::Menu,
            "menubar" => RoleId::Menubar,
            "menuitem" => RoleId::Menuitem,
            "menuitemcheckbox" => RoleId::Menuitemcheckbox,
            "menuitemradio" => RoleId::Menuitemradio,
            "navigation" => RoleId::Navigation,
            "none" => RoleId::None,
            "note" => RoleId::Note,
            "option" => RoleId::Option,
            "paragraph" => RoleId::Paragraph,
            "presentation" => RoleId::Presentation,
            "progressbar" => RoleId::Progressbar,
            "radio" => RoleId::Radio,
            "radiogroup" => RoleId::Radiogroup,
            "region" => RoleId::Region,
            "row" => RoleId::Row,
            "rowgroup" => RoleId::Rowgroup,
            "rowheader" => RoleId::Rowheader,
            "scrollbar" => RoleId::Scrollbar,
            "search" => RoleId::Search,
            "searchbox" => RoleId::Searchbox,
            "separator" => RoleId::Separator,
            "slider" => RoleId::Slider,
            "spinbutton" => RoleId::Spinbutton,
            "status" => RoleId::Status,
            "strong" => RoleId::Strong,
            "subscript" => RoleId::Subscript,
            "superscript" => RoleId::Superscript,
            "switch" => RoleId::Switch,
            "tab" => RoleId::Tab,
            "table" => RoleId::Table,
            "tablist" => RoleId::Tablist,
            "tabpanel" => RoleId::Tabpanel,
            "term" => RoleId::Term,
            "textbox" => RoleId::Textbox,
            "time" => RoleId::Time,
            "timer" => RoleId::Timer,
            "toolbar" => RoleId::Toolbar,
            "tooltip" => RoleId::Tooltip,
            "tree" => RoleId::Tree,
            "treegrid" => RoleId::Treegrid,
            "treeitem" => RoleId::Treeitem,
            _ => return None,
        })
    }

    /// Canonical WAI-ARIA role name (zero allocation).
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            RoleId::Alert => "alert",
            RoleId::Alertdialog => "alertdialog",
            RoleId::Application => "application",
            RoleId::Article => "article",
            RoleId::Banner => "banner",
            RoleId::Blockquote => "blockquote",
            RoleId::Button => "button",
            RoleId::Caption => "caption",
            RoleId::Cell => "cell",
            RoleId::Checkbox => "checkbox",
            RoleId::Code => "code",
            RoleId::Columnheader => "columnheader",
            RoleId::Combobox => "combobox",
            RoleId::Complementary => "complementary",
            RoleId::Contentinfo => "contentinfo",
            RoleId::Definition => "definition",
            RoleId::Deletion => "deletion",
            RoleId::Dialog => "dialog",
            RoleId::Directory => "directory",
            RoleId::Document => "document",
            RoleId::Emphasis => "emphasis",
            RoleId::Feed => "feed",
            RoleId::Figure => "figure",
            RoleId::Form => "form",
            RoleId::Generic => "generic",
            RoleId::Grid => "grid",
            RoleId::Gridcell => "gridcell",
            RoleId::Group => "group",
            RoleId::Heading => "heading",
            RoleId::Img => "img",
            RoleId::Insertion => "insertion",
            RoleId::Link => "link",
            RoleId::List => "list",
            RoleId::Listbox => "listbox",
            RoleId::Listitem => "listitem",
            RoleId::Log => "log",
            RoleId::Main => "main",
            RoleId::Mark => "mark",
            RoleId::Marquee => "marquee",
            RoleId::Math => "math",
            RoleId::Meter => "meter",
            RoleId::Menu => "menu",
            RoleId::Menubar => "menubar",
            RoleId::Menuitem => "menuitem",
            RoleId::Menuitemcheckbox => "menuitemcheckbox",
            RoleId::Menuitemradio => "menuitemradio",
            RoleId::Navigation => "navigation",
            RoleId::None => "none",
            RoleId::Note => "note",
            RoleId::Option => "option",
            RoleId::Paragraph => "paragraph",
            RoleId::Presentation => "presentation",
            RoleId::Progressbar => "progressbar",
            RoleId::Radio => "radio",
            RoleId::Radiogroup => "radiogroup",
            RoleId::Region => "region",
            RoleId::Row => "row",
            RoleId::Rowgroup => "rowgroup",
            RoleId::Rowheader => "rowheader",
            RoleId::Scrollbar => "scrollbar",
            RoleId::Search => "search",
            RoleId::Searchbox => "searchbox",
            RoleId::Separator => "separator",
            RoleId::Slider => "slider",
            RoleId::Spinbutton => "spinbutton",
            RoleId::Status => "status",
            RoleId::Strong => "strong",
            RoleId::Subscript => "subscript",
            RoleId::Superscript => "superscript",
            RoleId::Switch => "switch",
            RoleId::Tab => "tab",
            RoleId::Table => "table",
            RoleId::Tablist => "tablist",
            RoleId::Tabpanel => "tabpanel",
            RoleId::Term => "term",
            RoleId::Textbox => "textbox",
            RoleId::Time => "time",
            RoleId::Timer => "timer",
            RoleId::Toolbar => "toolbar",
            RoleId::Tooltip => "tooltip",
            RoleId::Tree => "tree",
            RoleId::Treegrid => "treegrid",
            RoleId::Treeitem => "treeitem",
        }
    }

    #[inline(always)]
    const fn index(self) -> usize {
        self as u8 as usize
    }
}

/// Extracted role-index entry for one element, derived purely from its own tag + attributes
/// (so mutations only ever need to re-index the mutated element itself).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ElementRoles {
    /// First valid token of the element's explicit `role` attribute, if any.
    explicit: Option<RoleId>,
    /// Up to 3 role buckets this element belongs to (deduplicated).
    buckets: [Option<RoleId>; 3],
}

impl ElementRoles {
    #[inline]
    fn push_bucket(&mut self, r: RoleId) {
        for slot in &mut self.buckets {
            match *slot {
                Some(existing) if existing == r => return,
                None => {
                    *slot = Some(r);
                    return;
                }
                _ => {}
            }
        }
    }

    #[inline]
    fn iter_buckets(&self) -> impl Iterator<Item = RoleId> + '_ {
        self.buckets.iter().copied().flatten()
    }
}

/// Computes the explicit role and candidate role buckets for `e` purely from its tag + own attributes.
pub(crate) fn compute_element_roles(e: &ElementData) -> ElementRoles {
    let mut out = ElementRoles::default();
    let explicit = e
        .attr_local(&local_name!("role"))
        .and_then(|r| r.split(' ').map(str::trim).find_map(RoleId::parse));
    out.explicit = explicit;
    if let Some(r) = explicit {
        out.push_bucket(r);
        // `none` / `presentation` can fall back to the implicit role via conflict resolution
        // (focusable or global aria-*). Include implicit buckets so there are zero false negatives.
        if !matches!(r, RoleId::None | RoleId::Presentation) {
            return out;
        }
    }
    add_implicit_role_buckets(e, &mut out);
    out
}

fn add_implicit_role_buckets(e: &ElementData, out: &mut ElementRoles) {
    if !e.is_html() {
        if e.name.ns == ns!(svg) && e.name.local == local_name!("svg") {
            out.push_bucket(RoleId::Img);
        }
        return;
    }
    let mut matched = true;
    match &*e.name.local {
        "a" | "area" => {
            if e.attr_local(&local_name!("href")).is_some() {
                out.push_bucket(RoleId::Link);
            } else {
                matched = false;
            }
        }
        "address" | "hgroup" | "details" | "fieldset" | "optgroup" => out.push_bucket(RoleId::Group),
        "article" => out.push_bucket(RoleId::Article),
        "aside" => out.push_bucket(RoleId::Complementary),
        "blockquote" => out.push_bucket(RoleId::Blockquote),
        "button" | "geolocation" | "install" | "usermedia" | "camera" | "microphone" => {
            out.push_bucket(RoleId::Button)
        }
        "caption" => out.push_bucket(RoleId::Caption),
        "code" => out.push_bucket(RoleId::Code),
        "datalist" => out.push_bucket(RoleId::Listbox),
        "dd" => out.push_bucket(RoleId::Definition),
        "del" => out.push_bucket(RoleId::Deletion),
        "dfn" | "dt" => out.push_bucket(RoleId::Term),
        "dialog" => out.push_bucket(RoleId::Dialog),
        "em" => out.push_bucket(RoleId::Emphasis),
        "figure" => out.push_bucket(RoleId::Figure),
        "svg" => out.push_bucket(RoleId::Img),
        "footer" => out.push_bucket(RoleId::Contentinfo),
        "form" => out.push_bucket(RoleId::Form),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => out.push_bucket(RoleId::Heading),
        "header" => out.push_bucket(RoleId::Banner),
        "hr" => out.push_bucket(RoleId::Separator),
        "html" => out.push_bucket(RoleId::Document),
        "img" => {
            out.push_bucket(RoleId::Img);
            if e.attr_local(&local_name!("alt")) == Some("") {
                out.push_bucket(RoleId::Presentation);
            }
        }
        "input" => {
            let ty = e.attr_local(&local_name!("type")).unwrap_or("");
            if ty.eq_ignore_ascii_case("search") {
                out.push_bucket(RoleId::Searchbox);
                if e.attr_local(&local_name!("list")).is_some() {
                    out.push_bucket(RoleId::Combobox);
                }
            } else if ty.is_empty()
                || ty.eq_ignore_ascii_case("text")
                || ty.eq_ignore_ascii_case("email")
                || ty.eq_ignore_ascii_case("tel")
                || ty.eq_ignore_ascii_case("url")
            {
                out.push_bucket(RoleId::Textbox);
                if e.attr_local(&local_name!("list")).is_some() {
                    out.push_bucket(RoleId::Combobox);
                }
            } else if ty.eq_ignore_ascii_case("hidden")
                || ty.eq_ignore_ascii_case("color")
                || ty.eq_ignore_ascii_case("date")
                || ty.eq_ignore_ascii_case("datetime-local")
                || ty.eq_ignore_ascii_case("month")
                || ty.eq_ignore_ascii_case("time")
                || ty.eq_ignore_ascii_case("week")
            {
                matched = false;
            } else if ty.eq_ignore_ascii_case("button")
                || ty.eq_ignore_ascii_case("submit")
                || ty.eq_ignore_ascii_case("reset")
                || ty.eq_ignore_ascii_case("image")
                || ty.eq_ignore_ascii_case("file")
            {
                out.push_bucket(RoleId::Button);
            } else if ty.eq_ignore_ascii_case("checkbox") {
                out.push_bucket(RoleId::Checkbox);
            } else if ty.eq_ignore_ascii_case("radio") {
                out.push_bucket(RoleId::Radio);
            } else if ty.eq_ignore_ascii_case("range") {
                out.push_bucket(RoleId::Slider);
            } else if ty.eq_ignore_ascii_case("number") {
                out.push_bucket(RoleId::Spinbutton);
            } else {
                out.push_bucket(RoleId::Textbox);
            }
        }
        "ins" => out.push_bucket(RoleId::Insertion),
        "li" => out.push_bucket(RoleId::Listitem),
        "main" => out.push_bucket(RoleId::Main),
        "mark" => out.push_bucket(RoleId::Mark),
        "math" => out.push_bucket(RoleId::Math),
        "menu" | "ol" | "ul" => out.push_bucket(RoleId::List),
        "menubar" => {
            out.push_bucket(RoleId::Menubar);
            out.push_bucket(RoleId::List);
        }
        "menulist" => {
            out.push_bucket(RoleId::Menu);
            out.push_bucket(RoleId::List);
        }
        "menuitem" => {
            out.push_bucket(RoleId::Menuitem);
            out.push_bucket(RoleId::Listitem);
        }
        "menuitemcheckbox" => {
            out.push_bucket(RoleId::Menuitemcheckbox);
            out.push_bucket(RoleId::Checkbox);
        }
        "menuitemradio" => {
            out.push_bucket(RoleId::Menuitemradio);
            out.push_bucket(RoleId::Radio);
        }
        "meter" => out.push_bucket(RoleId::Meter),
        "nav" => out.push_bucket(RoleId::Navigation),
        "option" => out.push_bucket(RoleId::Option),
        "output" => out.push_bucket(RoleId::Status),
        "p" => out.push_bucket(RoleId::Paragraph),
        "progress" => out.push_bucket(RoleId::Progressbar),
        "section" => out.push_bucket(RoleId::Region),
        "search" => out.push_bucket(RoleId::Search),
        "select" => {
            let sized = e
                .attr_local(&local_name!("size"))
                .is_some_and(|s| s.trim().parse::<u32>().is_ok_and(|n| n > 1));
            if e.attr_local(&local_name!("multiple")).is_some() || sized {
                out.push_bucket(RoleId::Listbox);
            } else {
                out.push_bucket(RoleId::Combobox);
            }
        }
        "strong" => out.push_bucket(RoleId::Strong),
        "sub" => out.push_bucket(RoleId::Subscript),
        "sup" => out.push_bucket(RoleId::Superscript),
        "table" => out.push_bucket(RoleId::Table),
        "tbody" | "tfoot" | "thead" => out.push_bucket(RoleId::Rowgroup),
        "td" => out.push_bucket(RoleId::Cell),
        "textarea" => out.push_bucket(RoleId::Textbox),
        "th" => {
            if e.attr_local(&local_name!("scope"))
                .is_some_and(|s| s.eq_ignore_ascii_case("row") || s.eq_ignore_ascii_case("rowgroup"))
            {
                out.push_bucket(RoleId::Rowheader);
            } else {
                out.push_bucket(RoleId::Columnheader);
            }
        }
        "time" => out.push_bucket(RoleId::Time),
        "tr" => out.push_bucket(RoleId::Row),
        _ => matched = false,
    }
    if !matched && e.attr_local(&local_name!("popover")).is_some() {
        out.push_bucket(RoleId::Group);
    }
}

/// Whether a no-namespace attribute local name can affect an element's indexed role buckets.
#[inline]
pub(crate) fn is_role_affecting_attr(local: &LocalName) -> bool {
    matches!(
        &**local,
        "role" | "type" | "href" | "list" | "multiple" | "size" | "scope" | "alt" | "popover"
    )
}

/// Lazy, incrementally-maintained semantic index for one tree scope (Document or ShadowRoot).
///
/// Costs **0 bytes and 0 ns** until the first semantic query (`nodes_with_role`,
/// `nodes_with_testid`, `semantic_index_candidates`, etc.) is called on the scope.
type SlotSet = IndexSet<u32, FxBuildHasher>;

#[derive(Debug)]
pub(crate) struct SemanticIndex {
    /// Slot indices per [`RoleId`] (O(1) insert/swap_remove via `IndexSet`).
    by_role: [SlotSet; RoleId::COUNT],
    /// Whether `by_role[r]` is already sorted in DFS document order.
    role_sorted: [bool; RoleId::COUNT],
    /// Attribute local name indexed in `by_testid` (default: `data-testid`).
    testid_attr: LocalName,
    /// Exact attribute value -> slot indices for `testid_attr`.
    by_testid: FxHashMap<Box<str>, SlotSet>,
    /// Slots carrying a valid explicit `role` attribute.
    explicit_roles: FxHashSet<u32>,
    /// Number of elements in this scope with explicit `role="grid"` or `role="treegrid"`.
    grid_role_count: u32,
}

impl SemanticIndex {
    fn new(testid_attr: LocalName) -> Self {
        SemanticIndex {
            by_role: std::array::from_fn(|_| SlotSet::with_hasher(FxBuildHasher)),
            role_sorted: [false; RoleId::COUNT],
            testid_attr,
            by_testid: FxHashMap::default(),
            explicit_roles: FxHashSet::default(),
            grid_role_count: 0,
        }
    }

    #[inline]
    fn add_roles(&mut self, slot: u32, roles: ElementRoles) {
        if let Some(exp) = roles.explicit {
            self.explicit_roles.insert(slot);
            if matches!(exp, RoleId::Grid | RoleId::Treegrid) {
                self.grid_role_count += 1;
            }
        }
        for r in roles.iter_buckets() {
            let idx = r.index();
            self.by_role[idx].insert(slot);
            self.role_sorted[idx] = false;
        }
    }

    #[inline]
    fn remove_roles(&mut self, slot: u32, roles: ElementRoles) {
        if let Some(exp) = roles.explicit {
            self.explicit_roles.remove(&slot);
            if matches!(exp, RoleId::Grid | RoleId::Treegrid) {
                self.grid_role_count = self.grid_role_count.saturating_sub(1);
            }
        }
        for r in roles.iter_buckets() {
            let idx = r.index();
            if self.by_role[idx].swap_remove(&slot) {
                self.role_sorted[idx] = false;
            }
        }
    }

    #[inline]
    fn add_testid(&mut self, slot: u32, val: &str) {
        self.by_testid
            .entry(Box::<str>::from(val))
            .or_insert_with(|| SlotSet::with_hasher(FxBuildHasher))
            .insert(slot);
    }

    #[inline]
    fn remove_testid(&mut self, slot: u32, val: &str) {
        if let Some(set) = self.by_testid.get_mut(val) {
            set.swap_remove(&slot);
            if set.is_empty() {
                self.by_testid.remove(val);
            }
        }
    }

    #[inline]
    pub(crate) fn add_element(&mut self, slot: u32, e: &ElementData) {
        let roles = compute_element_roles(e);
        self.add_roles(slot, roles);
        if let Some(tid) = e.attr_local(&self.testid_attr) {
            self.add_testid(slot, tid);
        }
    }

    #[inline]
    pub(crate) fn update_roles(&mut self, slot: u32, old: ElementRoles, new: ElementRoles) {
        if old == new {
            return;
        }
        self.remove_roles(slot, old);
        self.add_roles(slot, new);
    }

    #[inline]
    pub(crate) fn update_testid(&mut self, slot: u32, old: Option<&str>, new: Option<&str>) {
        if old == new {
            return;
        }
        if let Some(o) = old {
            self.remove_testid(slot, o);
        }
        if let Some(n) = new {
            self.add_testid(slot, n);
        }
    }
}

/// Snapshot of an element's semantic state captured before an attribute edit.
pub(crate) struct SemanticAttrSnapshot {
    scope: u32,
    old_roles: Option<ElementRoles>,
    old_testid: Option<Option<Box<str>>>,
}

/// An id as a map key: the atom, hashed and compared as its text so the map
/// is searched by `&str` without interning it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct IdKey(Atom);

impl Hash for IdKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (*self.0).hash(state)
    }
}

impl Borrow<str> for IdKey {
    fn borrow(&self) -> &str {
        &self.0
    }
}

#[derive(Debug)]
struct IdEntry {
    /// The first element with the id in tree order; NIL once the first of
    /// several left (found again by the next lookup).
    first: Cell<u32>,
    /// Elements of the scope with the id. Compiled queries rely on it (one:
    /// the only candidate or the subtree to walk; none: no match), so every
    /// tree or `id` write must go through `id_added` / `id_removed`.
    count: u32,
}

/// Lazily-built tree-order class and tag index for a tree scope, validated against
/// `(Dom::topology_version(), Dom::class_version())`. Built only after repeated selector queries
/// at the same `(topology_version, class_version)` so unrelated attr/text edits preserve it.
#[derive(Debug)]
pub(crate) struct SelectorIndex {
    version: (u64, u64),
    by_class: FxHashMap<Box<str>, Vec<u32>>,
    by_tag: FxHashMap<Box<str>, Vec<u32>>,
}

impl SelectorIndex {
    fn build(dom: &Dom, scope: u32) -> Self {
        let mut by_class: FxHashMap<Box<str>, Vec<u32>> = FxHashMap::default();
        let mut by_tag: FxHashMap<Box<str>, Vec<u32>> = FxHashMap::default();
        let walk = dom.walk_slice();
        let mut cur = walk[scope as usize].first_child;
        while cur != NIL {
            let w = walk[cur as usize];
            if w.sum != 0 {
                if let NodeKind::Element(e) = &dom.n(cur).kind {
                    let local: &str = &e.name.local;
                    if !local.bytes().any(|b| b.is_ascii_uppercase()) {
                        if let Some(v) = by_tag.get_mut(local) {
                            v.push(cur);
                        } else {
                            by_tag.insert(local.into(), vec![cur]);
                        }
                    } else {
                        let lower = local.to_ascii_lowercase();
                        by_tag.entry(lower.into_boxed_str()).or_default().push(cur);
                    }
                    for cls in e.classes() {
                        let c: &str = cls;
                        if let Some(v) = by_class.get_mut(c) {
                            if v.last() != Some(&cur) {
                                v.push(cur);
                            }
                        } else {
                            by_class.insert(c.into(), vec![cur]);
                        }
                    }
                }
            }
            cur = crate::select_query::next_in_walk(walk, cur, w, scope);
        }
        SelectorIndex {
            version: (dom.topology_version(), dom.class_version()),
            by_class,
            by_tag,
        }
    }

    #[inline]
    pub(crate) fn by_class(&self, class: &str) -> &[u32] {
        self.by_class.get(class).map_or(&[], Vec::as_slice)
    }

    #[inline]
    pub(crate) fn by_tag_lower(&self, lower_tag: &str) -> &[u32] {
        self.by_tag.get(lower_tag).map_or(&[], Vec::as_slice)
    }
}

/// One tree scope's index: its elements by (non-empty) id, its HTML
/// `<label>` elements by (non-empty) `for`, and its lazily-built
/// [`SemanticIndex`] for O(1) role and test-id lookups.
#[derive(Debug, Default)]
pub(crate) struct ScopeIndex {
    ids: FxHashMap<IdKey, IdEntry>,
    /// The HTML `<label>` elements of the scope with a non-empty `for`, by
    /// its value, in the order they were indexed (few per value: sorted
    /// into tree order when read). Every tree or `for` write goes through
    /// `label_for_added` / `label_for_removed`.
    labels_for: FxHashMap<Box<str>, Vec<u32>>,
    /// Lazily built on first semantic query (`nodes_with_role`, `nodes_with_testid`,
    /// `semantic_index_candidates`); `None` until then so non-semantic pages pay 0 bytes / 0 ns.
    semantic: RefCell<Option<Box<SemanticIndex>>>,
    /// Lazily built class/tag index for repeated selector queries at the same `(topology_version, class_version)`.
    selector_index: RefCell<Option<Box<SelectorIndex>>>,
    /// `((topology_version, class_version), query_count)` tracking repeated queries at the current version.
    selector_queries: Cell<((u64, u64), u32)>,
    /// Declarative `shadowrootadoptedstylesheets` attribute value stored out-of-line from `Node`.
    pub(crate) adopted_stylesheets: Option<String>,
}

impl Dom {
    // ----- tree flags ---------------------------------------------------

    /// After `node` was linked under its parent: it and its shadow-including
    /// descendants take the parent's place.
    #[inline]
    pub(crate) fn tree_linked(&mut self, node: u32) {
        let parent = self.n(node).parent;
        let flags = self.n(parent).tree_flags();
        debug_assert_eq!(self.n(node).tree_flags(), 0, "a parentless node has no tree flags");
        if flags != 0 {
            if let Some(doc) = self.retag(node, flags) {
                self.html_base_changed(doc);
            }
        }
        if self.n(node).is_element() {
            self.document_roots_linked(node, parent);
        }
    }

    /// Before `node` is unlinked from its parent: it and its shadow-including
    /// descendants become a detached tree. The document whose `<base>` candidate
    /// the unlink changes is returned: the caller tells it ([`Dom::html_base_changed`])
    /// once the node is really unlinked, because the notification reads
    /// connectedness (`is_connected_idx`) and the candidate, and a node that is still
    /// linked under its parent has its connected bit cleared already.
    #[inline]
    #[must_use]
    pub(crate) fn tree_unlinking(&mut self, node: u32) -> Option<u32> {
        let base_doc = if self.n(node).tree_flags() != 0 { self.retag(node, 0) } else { None };
        if self.n(node).is_element() {
            self.document_roots_unlinking(node);
        }
        base_doc
    }

    /// Flags of a new shadow root of host `h`.
    pub(crate) fn shadow_root_flags_for(&self, h: u32) -> u32 {
        tree_flags::IN_SHADOW_TREE | (self.n(h).tree_flags() & tree_flags::CONNECTED)
    }

    /// Gives `node`'s light subtree `flags` (the shadow trees in it follow
    /// its connectedness), moving its ids out of or into its tree scope:
    /// out when `flags` is 0 (still linked), else in (just linked). Returns the
    /// document whose `<base>` candidates the subtree changed (it held an HTML
    /// `<base>` in a document tree), which the caller tells once the tree links
    /// are final: `html_base_changed` is not called from in here.
    fn retag(&mut self, node: u32, flags: u32) -> Option<u32> {
        let entering = flags != 0;
        let mut check_semantic = self.has_semantic_index.get();
        if check_semantic && self.n(node).child_count() > 32 {
            let sc = self.root_idx(node);
            if let Some(si) = self.scope_index(sc) {
                *si.semantic.borrow_mut() = None;
            }
            if self.shadow_root_count() == 0 {
                self.has_semantic_index.set(false);
            }
            check_semantic = false;
        }
        // Fast path: a single ordinary element with at most one non-element
        // (e.g. text) child, no id, no shadow root, and no semantic index.
        if !check_semantic {
            let n = self.n(node);
            if let NodeKind::Element(e) = &n.kind {
                let fc = n.first_child;
                let single_leaf_or_text = fc == NIL
                    || (self.n(fc).next == NIL && self.n(fc).first_child == NIL && !self.n(fc).is_element());
                if single_leaf_or_text
                    && e.shadow_root == NIL
                    && e.id_atom().is_none_or(|a| a.is_empty())
                    && !matches!(e.name.local, local_name!("base") | local_name!("style") | local_name!("label"))
                {
                    self.n_mut(node).set_tree_flags(flags);
                    if fc != NIL {
                        self.n_mut(fc).set_tree_flags(flags);
                    }
                    return None;
                }
            }
        }
        let old = self.n(node).tree_flags();
        // Light nodes of a document tree (not of a shadow tree).
        let doc_tree = if entering { flags } else { old } == tree_flags::CONNECTED;
        let mut scope = NIL;
        // Lazily resolved once `scope` is known: `Some(testid_attr)` when the
        // scope has an active `SemanticIndex`.
        let mut semantic_testid_attr: Option<Option<LocalName>> = None;
        let mut base_moved = false;
        let mut shadows: Vec<(u32, u32)> = Vec::new();
        let mut cur = node;
        while cur != NIL {
            let n = self.n_mut(cur);
            n.set_tree_flags(flags);
            if let NodeKind::Element(e) = &n.kind {
                let sr = e.shadow_root;
                let id = e.id_atom().filter(|a| !a.is_empty()).cloned();
                let label_for = label_for_of(e).map(Box::<str>::from);
                base_moved |= doc_tree && e.is_html() && e.name.local == local_name!("base");
                if entering && doc_tree && e.name.local == local_name!("style") {
                    self.note_preferred_style(cur);
                }
                if check_semantic {
                    if scope == NIL {
                        scope = self.root_idx(node);
                    }
                    let attr = semantic_testid_attr.get_or_insert_with(|| {
                        self.scope_index(scope)
                            .and_then(|si| si.semantic.borrow().as_ref().map(|s| s.testid_attr.clone()))
                    });
                    if let Some(tid_attr) = attr.as_ref() {
                        let (roles, tid) = {
                            let el = self.n(cur).element().unwrap();
                            (compute_element_roles(el), el.attr_local(tid_attr).map(Box::<str>::from))
                        };
                        if let Some(sem) = self.scope_index_mut(scope).semantic.get_mut().as_deref_mut() {
                            if entering {
                                sem.add_roles(cur, roles);
                                if let Some(tid) = tid {
                                    sem.add_testid(cur, &tid);
                                }
                            } else {
                                sem.remove_roles(cur, roles);
                                if let Some(tid) = tid {
                                    sem.remove_testid(cur, &tid);
                                }
                            }
                        }
                    }
                }
                if let Some(id) = id {
                    if scope == NIL {
                        scope = self.root_idx(node);
                    }
                    if entering {
                        self.id_added(scope, &id, cur, Some(node));
                    } else {
                        self.id_removed(scope, &id, cur);
                    }
                }
                if let Some(f) = label_for {
                    if scope == NIL {
                        scope = self.root_idx(node);
                    }
                    if entering {
                        self.label_for_added(scope, f, cur);
                    } else {
                        self.label_for_removed(scope, &f, cur);
                    }
                }
                if sr != NIL {
                    let sf = tree_flags::IN_SHADOW_TREE | (flags & tree_flags::CONNECTED);
                    if self.n(sr).tree_flags() != sf {
                        shadows.push((sr, sf));
                    }
                }
            }
            cur = self.following_in(cur, node);
        }
        let base_doc = base_moved.then(|| if scope != NIL { scope } else { self.root_idx(node) });
        // Shadow trees inside: only their connectedness changes (their ids
        // stay in their own scope).
        while let Some((root, f)) = shadows.pop() {
            let mut cur = root;
            while cur != NIL {
                let n = self.n_mut(cur);
                n.set_tree_flags(f);
                if let NodeKind::Element(e) = &n.kind {
                    let sr = e.shadow_root;
                    if sr != NIL {
                        let sf = tree_flags::IN_SHADOW_TREE | (f & tree_flags::CONNECTED);
                        if self.n(sr).tree_flags() != sf {
                            shadows.push((sr, sf));
                        }
                    }
                }
                cur = self.following_in(cur, root);
            }
        }
        base_doc
    }

    // ----- scope indexes -------------------------------------------------

    /// The index of tree scope `scope` (a document or shadow root).
    fn scope_index(&self, scope: u32) -> Option<&ScopeIndex> {
        match &self.n(scope).kind {
            NodeKind::Document(d) => Some(&d.ids),
            NodeKind::Fragment(f) if f.shadow.is_some() => f.ids.as_deref(),
            _ => None,
        }
    }

    fn scope_index_mut(&mut self, scope: u32) -> &mut ScopeIndex {
        match &mut self.n_mut(scope).kind {
            NodeKind::Document(d) => &mut d.ids,
            NodeKind::Fragment(f) if f.shadow.is_some() => f.ids.get_or_insert_with(Default::default),
            _ => unreachable!("tree scope root"),
        }
    }

    /// The index of the tree scope rooted at `root` for lookups: `None`
    /// when `root` is no tree scope, or a fragment parser's host document
    /// (callers walk).
    fn lookup_index(&self, root: u32) -> Option<Option<&ScopeIndex>> {
        match &self.n(root).kind {
            NodeKind::Document(d) if d.fragment_parse_host => None,
            NodeKind::Document(d) => Some(Some(&d.ids)),
            NodeKind::Fragment(f) if f.shadow.is_some() => Some(f.ids.as_deref()),
            _ => None,
        }
    }

    /// Runs `f` with the lazily-built [`SelectorIndex`] for tree scope `scope` if it is already
    /// warm at the current `tree_version` (or builds it on the 2nd query at the same `tree_version`).
    /// Returns `Some(r)` when answered from the index, `None` when the caller should fall back to
    /// a direct walk.
    pub(crate) fn with_selector_index<R>(&self, scope: u32, f: impl FnOnce(&SelectorIndex) -> R) -> Option<R> {
        let si = self.lookup_index(scope)??;
        let ver = (self.topology_version(), self.class_version());
        {
            let guard = si.selector_index.borrow();
            if let Some(idx) = guard.as_deref().filter(|idx| idx.version == ver) {
                return Some(f(idx));
            }
        }
        let (last_ver, count) = si.selector_queries.get();
        if last_ver != ver {
            si.selector_queries.set((ver, 1));
            return None;
        }
        si.selector_queries.set((ver, count.saturating_add(1)));
        let built = Box::new(SelectorIndex::build(self, scope));
        let mut guard = si.selector_index.borrow_mut();
        *guard = Some(built);
        Some(f(guard.as_deref().unwrap()))
    }

    /// Element `el` with id `id` joined `scope`: as part of the subtree
    /// `entering` (linked into the scope, its elements added in tree order),
    /// or alone (`None`: its `id` was set).
    fn id_added(&mut self, scope: u32, id: &Atom, el: u32, entering: Option<u32>) {
        let first = self.scope_index(scope).and_then(|m| m.ids.get(&**id)).map(|e| e.first.get());
        let first = match (first, entering) {
            (None, _) => el,
            (Some(NIL), _) => NIL,
            // Added earlier in this pass, so before `el`: one climb from the
            // first, not a walk of the siblings between them.
            (Some(f), Some(sub)) if self.is_inclusive_ancestor(sub, f) => f,
            // Outside the subtree: before or after all of it.
            (Some(f), Some(sub)) => {
                if self.tree_order_before(sub, f) {
                    el
                } else {
                    f
                }
            }
            (Some(f), None) if self.tree_order_before(el, f) => el,
            (Some(f), None) => f,
        };
        let entry =
            self.scope_index_mut(scope).ids.entry(IdKey(id.clone())).or_insert(IdEntry { first: Cell::new(el), count: 0 });
        entry.count += 1;
        entry.first.set(first);
    }

    fn id_removed(&mut self, scope: u32, id: &Atom, el: u32) {
        let map = &mut self.scope_index_mut(scope).ids;
        let Some(entry) = map.get_mut(&**id) else {
            debug_assert!(false, "indexed id missing");
            return;
        };
        entry.count -= 1;
        if entry.count == 0 {
            map.remove(&**id);
        } else if entry.first.get() == el {
            entry.first.set(NIL);
        }
    }

    /// Element `i`'s `id` changed from `old` (attribute write).
    pub(crate) fn id_attr_changed(&mut self, i: u32, old: Option<Atom>) {
        if self.n(i).tree_flags() == 0 {
            return;
        }
        let new = self.n(i).element().and_then(|e| e.id_atom()).cloned();
        if new == old {
            return;
        }
        let scope = self.root_idx(i);
        if let Some(old) = old.filter(|a| !a.is_empty()) {
            self.id_removed(scope, &old, i);
        }
        if let Some(new) = new.filter(|a| !a.is_empty()) {
            self.id_added(scope, &new, i, None);
        }
    }

    /// The first element with id `id` in the light tree under `root`:
    /// `Some(NIL)` for none, `None` when `root` is no tree scope (it has
    /// no index: callers walk).
    pub(crate) fn indexed_by_id(&self, root: u32, id: &str) -> Option<u32> {
        self.indexed_by_id_count(root, id).map(|(first, _)| first)
    }

    /// [`Dom::indexed_by_id`] and how many elements of the scope have the
    /// id: `Some((NIL, 0))` for none.
    pub(crate) fn indexed_by_id_count(&self, root: u32, id: &str) -> Option<(u32, u32)> {
        let Some(map) = self.lookup_index(root)? else { return Some((NIL, 0)) };
        let Some(entry) = map.ids.get(id) else { return Some((NIL, 0)) };
        let first = entry.first.get();
        if first != NIL {
            return Some((first, entry.count));
        }
        // The first of several left: find the new first once.
        let found = self.walk_by_id(root, id);
        debug_assert!(found != NIL, "an indexed id has an element");
        entry.first.set(found);
        Some((found, entry.count))
    }

    /// The first element with id `id` in the light tree under `root`
    /// (`root` excluded), by walking it.
    pub(crate) fn walk_by_id(&self, root: u32, id: &str) -> u32 {
        let mut cur = self.n(root).first_child;
        while cur != NIL {
            if self.n(cur).element().and_then(|e| e.id()) == Some(id) {
                return cur;
            }
            cur = self.following_in(cur, root);
        }
        NIL
    }

    /// The first element with id `id` (non-empty) in the light tree under
    /// `root`: the index of a tree scope, a walk of anything else.
    pub(crate) fn first_by_id(&self, root: u32, id: &str) -> u32 {
        if id.is_empty() {
            return NIL;
        }
        self.indexed_by_id(root, id).unwrap_or_else(|| self.walk_by_id(root, id))
    }

    // ----- labels by `for` -----------------------------------------------

    /// HTML `<label>` `el` with the non-empty `for` value `f` joined `scope`
    /// (linked into it, or its `for` was set).
    fn label_for_added(&mut self, scope: u32, f: Box<str>, el: u32) {
        self.scope_index_mut(scope).labels_for.entry(f).or_default().push(el);
    }

    fn label_for_removed(&mut self, scope: u32, f: &str, el: u32) {
        let map = &mut self.scope_index_mut(scope).labels_for;
        let Some(labels) = map.get_mut(f) else {
            debug_assert!(false, "indexed label missing");
            return;
        };
        match labels.iter().position(|&l| l == el) {
            Some(k) => {
                labels.swap_remove(k);
            }
            None => debug_assert!(false, "indexed label missing"),
        }
        if labels.is_empty() {
            map.remove(f);
        }
    }

    /// HTML `<label>` `i`'s `for` changed from `old` (attribute write).
    pub(crate) fn label_for_attr_changed(&mut self, i: u32, old: Option<Box<str>>) {
        if self.n(i).tree_flags() == 0 {
            return;
        }
        let new = self.n(i).element().and_then(label_for_of).map(Box::<str>::from);
        let old = old.filter(|f| !f.is_empty());
        if new == old {
            return;
        }
        let scope = self.root_idx(i);
        if let Some(old) = old {
            self.label_for_removed(scope, &old, i);
        }
        if let Some(new) = new {
            self.label_for_added(scope, new, i);
        }
    }

    /// The HTML `<label>` elements of the tree under `root` whose `for` is
    /// `id` (non-empty), in no particular order: `None` when `root` is no
    /// tree scope (callers walk).
    pub(crate) fn labels_for_indexed(&self, root: u32, id: &str) -> Option<&[u32]> {
        let Some(index) = self.lookup_index(root)? else { return Some(&[]) };
        Some(index.labels_for.get(id).map(Vec::as_slice).unwrap_or(&[]))
    }

    // ----- lazy SemanticIndex (by_role, by_testid, explicit_roles) -------

    /// Captures pre-edit semantic state for element `i` when `name` is written.
    /// Zero cost when no `SemanticIndex` is active in this DOM.
    #[inline]
    pub(crate) fn semantic_before_attr(&self, i: u32, local: &LocalName) -> Option<SemanticAttrSnapshot> {
        if !self.has_semantic_index.get() || self.n(i).tree_flags() == 0 {
            return None;
        }
        let scope = self.root_idx(i);
        let si = self.scope_index(scope)?;
        let guard = si.semantic.borrow();
        let sem = guard.as_deref()?;
        let role_changed = is_role_affecting_attr(local);
        let tid_changed = *local == sem.testid_attr;
        if !role_changed && !tid_changed {
            return None;
        }
        let el = self.n(i).element()?;
        let old_roles = role_changed.then(|| compute_element_roles(el));
        let old_testid = tid_changed.then(|| el.attr_local(&sem.testid_attr).map(Box::<str>::from));
        Some(SemanticAttrSnapshot { scope, old_roles, old_testid })
    }

    /// Applies post-edit semantic updates captured by [`Dom::semantic_before_attr`].
    #[inline]
    pub(crate) fn semantic_after_attr(&mut self, i: u32, snap: SemanticAttrSnapshot) {
        let new_roles = snap
            .old_roles
            .map(|_| self.n(i).element().map(compute_element_roles).unwrap_or_default());
        let new_testid = snap.old_testid.as_ref().map(|_| {
            let tid_attr = self
                .scope_index(snap.scope)
                .and_then(|si| si.semantic.borrow().as_ref().map(|s| s.testid_attr.clone()));
            tid_attr.and_then(|attr| self.n(i).element().and_then(|e| e.attr_local(&attr)).map(Box::<str>::from))
        });
        if let Some(sem) = self.scope_index_mut(snap.scope).semantic.get_mut().as_deref_mut() {
            if let (Some(old), Some(new)) = (snap.old_roles, new_roles) {
                sem.update_roles(i, old, new);
            }
            if let (Some(old), Some(new)) = (snap.old_testid, new_testid) {
                sem.update_testid(i, old.as_deref(), new.as_deref());
            }
        }
    }

    /// Lazily builds the [`SemanticIndex`] for tree scope `scope` (Document or ShadowRoot)
    /// if absent, and optionally re-indexes `by_testid` if `wanted_testid_attr` differs.
    /// Returns `true` if `scope` is an indexed tree scope, `false` for detached subtrees.
    fn ensure_semantic_index(&self, scope: u32, wanted_testid_attr: Option<&str>) -> bool {
        let Some(Some(si)) = self.lookup_index(scope) else {
            return false;
        };
        let needs_build = si.semantic.borrow().is_none();
        if needs_build {
            let attr = wanted_testid_attr.map(LocalName::from).unwrap_or_else(|| LocalName::from("data-testid"));
            let mut sem = Box::new(SemanticIndex::new(attr));
            let walk = self.walk_slice();
            let mut cur = walk[scope as usize].first_child;
            while cur != NIL {
                let w = walk[cur as usize];
                if w.sum != 0 {
                    if let Some(e) = self.n(cur).element() {
                        sem.add_element(cur, e);
                    }
                }
                cur = crate::select_query::next_in_walk(walk, cur, w, scope);
            }
            // Initial DFS pre-order walk inserts every slot in strict document order.
            sem.role_sorted = [true; RoleId::COUNT];
            *si.semantic.borrow_mut() = Some(sem);
            self.has_semantic_index.set(true);
            return true;
        }
        if let Some(wanted) = wanted_testid_attr {
            let needs_rekey = si
                .semantic
                .borrow()
                .as_deref()
                .is_some_and(|s| &*s.testid_attr != wanted);
            if needs_rekey {
                let new_attr = LocalName::from(wanted);
                let mut guard = si.semantic.borrow_mut();
                if let Some(sem) = guard.as_deref_mut() {
                    sem.testid_attr = new_attr.clone();
                    sem.by_testid.clear();
                    let mut cur = self.n(scope).first_child;
                    while cur != NIL {
                        if let Some(e) = self.n(cur).element() {
                            if let Some(val) = e.attr_local(&new_attr) {
                                sem.add_testid(cur, val);
                            }
                        }
                        cur = self.following_in(cur, scope);
                    }
                }
            }
        }
        true
    }

    /// Whether `scope`'s tree scope currently has a materialized [`SemanticIndex`].
    /// False until the first semantic query on that scope.
    pub fn has_semantic_index(&self, scope: NodeId) -> bool {
        let Ok(r) = self.check(scope) else { return false };
        let root = self.root_idx(r);
        self.scope_index(root).is_some_and(|si| si.semantic.borrow().is_some())
    }

    /// O(1) candidate count for `role` within `scope`'s tree scope (for cost-based
    /// locator query planning). Lazily builds the scope's [`SemanticIndex`] on first call.
    pub fn semantic_role_count(&self, scope: NodeId, role: RoleId) -> DomResult<usize> {
        let r = self.check(scope)?;
        let root = self.root_idx(r);
        if !self.ensure_semantic_index(root, None) {
            return Ok(self.walk_role_candidates(r, role).len());
        }
        let si = self.scope_index(root).unwrap();
        let guard = si.semantic.borrow();
        let sem = guard.as_deref().unwrap();
        let mut count = sem.by_role[role.index()].len();
        if role == RoleId::Gridcell && sem.grid_role_count > 0 {
            count += sem.by_role[RoleId::Cell.index()].len();
        }
        Ok(count)
    }

    /// Returns candidate descendant elements of `root` matching `role` (both explicit
    /// and implicit HTML-AAM candidates, zero false negatives), in DFS document order.
    ///
    /// Lazily builds `root`'s tree-scope [`SemanticIndex`] on first call and maintains
    /// it incrementally on subsequent DOM mutations.
    pub fn semantic_index_candidates(&self, root: NodeId, role: RoleId) -> DomResult<Vec<NodeId>> {
        let r = self.check(root)?;
        let scope = self.root_idx(r);
        if !self.ensure_semantic_index(scope, None) {
            return Ok(self.walk_role_candidates(r, role));
        }
        if r == scope {
            let si = self.scope_index(scope).unwrap();
            let need_sort = {
                let guard = si.semantic.borrow();
                let sem = guard.as_deref().unwrap();
                let idx = role.index();
                !(role == RoleId::Gridcell && sem.grid_role_count > 0)
                    && !sem.role_sorted[idx]
                    && sem.by_role[idx].len() > 1
            };
            if need_sort {
                let mut slots: Vec<u32> = {
                    let guard = si.semantic.borrow();
                    guard.as_deref().unwrap().by_role[role.index()].iter().copied().collect()
                };
                if slots.len() <= 8 {
                    slots.sort_by(|&a, &b| {
                        if a == b {
                            std::cmp::Ordering::Equal
                        } else if self.tree_order_before(a, b) {
                            std::cmp::Ordering::Less
                        } else {
                            std::cmp::Ordering::Greater
                        }
                    });
                } else if let Ok(walk) = self.euler_walk(self.id_of(scope)) {
                    slots.sort_unstable_by_key(|&s| walk.walk_order_idx(s));
                }
                let mut guard = si.semantic.borrow_mut();
                if let Some(sem) = guard.as_deref_mut() {
                    let bucket = &mut sem.by_role[role.index()];
                    bucket.clear();
                    bucket.extend(slots);
                    sem.role_sorted[role.index()] = true;
                }
            }
            let guard = si.semantic.borrow();
            let sem = guard.as_deref().unwrap();
            if !(role == RoleId::Gridcell && sem.grid_role_count > 0) && (sem.role_sorted[role.index()] || sem.by_role[role.index()].len() <= 1) {
                return Ok(sem.by_role[role.index()].iter().map(|&s| self.id_of(s)).collect());
            }
        }
        let raw_slots: Vec<u32> = {
            let si = self.scope_index(scope).unwrap();
            let guard = si.semantic.borrow();
            let sem = guard.as_deref().unwrap();
            let primary = &sem.by_role[role.index()];
            if role == RoleId::Gridcell && sem.grid_role_count > 0 {
                let cells = &sem.by_role[RoleId::Cell.index()];
                let mut v: Vec<u32> = Vec::with_capacity(primary.len() + cells.len());
                v.extend(primary.iter().copied());
                for &c in cells {
                    if !primary.contains(&c) {
                        v.push(c);
                    }
                }
                v
            } else {
                primary.iter().copied().collect()
            }
        };
        Ok(self.finalize_semantic_slots(scope, r, raw_slots))
    }

    /// Alias for [`Dom::semantic_index_candidates`]: returns all candidate descendant
    /// elements of `root` with ARIA/implicit `role` in DFS document order.
    #[inline]
    pub fn nodes_with_role(&self, root: NodeId, role: RoleId) -> DomResult<Vec<NodeId>> {
        self.semantic_index_candidates(root, role)
    }

    /// O(1) exact `data-testid` lookup among descendants of `root`, in DFS document order.
    #[inline]
    pub fn nodes_with_testid(&self, root: NodeId, value: &str) -> DomResult<Vec<NodeId>> {
        self.nodes_with_testid_attr(root, "data-testid", value)
    }

    /// O(1) exact lookup for a configurable test-id attribute (e.g. `data-testid`,
    /// `data-test-id`, `data-cy`) among descendants of `root`, in DFS document order.
    pub fn nodes_with_testid_attr(&self, root: NodeId, attr_name: &str, value: &str) -> DomResult<Vec<NodeId>> {
        let r = self.check(root)?;
        let scope = self.root_idx(r);
        if !self.ensure_semantic_index(scope, Some(attr_name)) {
            let mut out = Vec::new();
            let mut cur = self.n(r).first_child;
            while cur != NIL {
                if self.n(cur).element().and_then(|e| e.attr(attr_name)) == Some(value) {
                    out.push(self.id_of(cur));
                }
                cur = self.following_in(cur, r);
            }
            return Ok(out);
        }
        let raw_slots: Vec<u32> = {
            let si = self.scope_index(scope).unwrap();
            let guard = si.semantic.borrow();
            let sem = guard.as_deref().unwrap();
            sem.by_testid.get(value).map(|s| s.iter().copied().collect()).unwrap_or_default()
        };
        Ok(self.finalize_semantic_slots(scope, r, raw_slots))
    }

    /// Returns all descendant elements of `root` carrying `attr_name` (regardless of value),
    /// in DFS document order. Useful for regex `getByTestId(/.../)` without walking the full DOM.
    pub fn all_testid_nodes(&self, root: NodeId, attr_name: &str) -> DomResult<Vec<NodeId>> {
        let r = self.check(root)?;
        let scope = self.root_idx(r);
        if !self.ensure_semantic_index(scope, Some(attr_name)) {
            let mut out = Vec::new();
            let mut cur = self.n(r).first_child;
            while cur != NIL {
                if self.n(cur).element().and_then(|e| e.attr(attr_name)).is_some() {
                    out.push(self.id_of(cur));
                }
                cur = self.following_in(cur, r);
            }
            return Ok(out);
        }
        let raw_slots: Vec<u32> = {
            let si = self.scope_index(scope).unwrap();
            let guard = si.semantic.borrow();
            let sem = guard.as_deref().unwrap();
            sem.by_testid.values().flat_map(|v| v.iter().copied()).collect()
        };
        Ok(self.finalize_semantic_slots(scope, r, raw_slots))
    }

    /// Returns all descendant elements of `root` carrying a valid explicit `role` attribute,
    /// in DFS document order.
    pub fn explicit_role_nodes(&self, root: NodeId) -> DomResult<Vec<NodeId>> {
        let r = self.check(root)?;
        let scope = self.root_idx(r);
        if !self.ensure_semantic_index(scope, None) {
            let mut out = Vec::new();
            let mut cur = self.n(r).first_child;
            while cur != NIL {
                if self.n(cur).element().is_some_and(|e| compute_element_roles(e).explicit.is_some()) {
                    out.push(self.id_of(cur));
                }
                cur = self.following_in(cur, r);
            }
            return Ok(out);
        }
        let raw_slots: Vec<u32> = {
            let si = self.scope_index(scope).unwrap();
            let guard = si.semantic.borrow();
            let sem = guard.as_deref().unwrap();
            sem.explicit_roles.iter().copied().collect()
        };
        Ok(self.finalize_semantic_slots(scope, r, raw_slots))
    }

    /// Filters raw candidate slots from `scope` to strict descendants of `root` (when
    /// `root != scope`) and sorts them into DFS document order.
    fn finalize_semantic_slots(&self, scope: u32, root: u32, mut slots: Vec<u32>) -> Vec<NodeId> {
        if slots.is_empty() {
            return Vec::new();
        }
        if root != scope {
            // If EulerWalk is already warm for `scope` or there are many candidates, use O(1) Euler ancestry.
            let scope_id = self.id_of(scope);
            if slots.len() > 8 {
                if let Ok(walk) = self.euler_walk(scope_id) {
                    if let Some(root_entry) = walk.entry_by_idx(root) {
                        slots.retain(|&s| walk.entry_by_idx(s).is_some_and(|e| root_entry.is_ancestor_of(e)));
                        if slots.len() > 1 {
                            slots.sort_unstable_by_key(|&s| walk.walk_order_idx(s));
                        }
                        return slots.into_iter().map(|s| self.id_of(s)).collect();
                    }
                }
            }
            slots.retain(|&s| s != root && self.is_inclusive_ancestor(root, s));
        }
        if slots.len() > 1 {
            // For small result sets (<= 8), pairwise `tree_order_before` avoids building a full EulerWalk;
            // for larger sets, O(k log k) Euler-tour integer sort wins decisively.
            if slots.len() <= 8 {
                slots.sort_by(|&a, &b| {
                    if a == b {
                        std::cmp::Ordering::Equal
                    } else if self.tree_order_before(a, b) {
                        std::cmp::Ordering::Less
                    } else {
                        std::cmp::Ordering::Greater
                    }
                });
            } else if let Ok(walk) = self.euler_walk(self.id_of(scope)) {
                slots.sort_unstable_by_key(|&s| walk.walk_order_idx(s));
            }
        }
        slots.into_iter().map(|s| self.id_of(s)).collect()
    }

    /// Fallback linear walk for detached subtrees (not in any tree scope).
    fn walk_role_candidates(&self, root: u32, role: RoleId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut cur = self.n(root).first_child;
        while cur != NIL {
            if let Some(e) = self.n(cur).element() {
                let roles = compute_element_roles(e);
                if roles.iter_buckets().any(|r| r == role)
                    || (role == RoleId::Gridcell && roles.iter_buckets().any(|r| r == RoleId::Cell))
                {
                    out.push(self.id_of(cur));
                }
            }
            cur = self.following_in(cur, root);
        }
        out
    }

    // ----- verification (tests) ------------------------------------------

    /// Checks every live node's tree flags, attribute atoms and every tree
    /// scope's id map against recomputing them by walks. For tests.
    #[doc(hidden)]
    pub fn verify_tree_state(&self) -> Result<(), String> {
        let mut scopes = Vec::new();
        for i in 0..self.slot_count() {
            if !self.slot_live(i) {
                continue;
            }
            let n = self.n(i);
            let root = self.root_idx(i);
            let in_shadow = matches!(&self.n(root).kind, NodeKind::Fragment(f) if f.shadow.is_some());
            let connected = self.connected_by_walk(i);
            if n.is_connected() != connected || n.in_shadow_tree() != in_shadow {
                return Err(format!(
                    "node {i}: flags (connected {}, in shadow {}), walk ({connected}, {in_shadow})",
                    n.is_connected(),
                    n.in_shadow_tree()
                ));
            }
            if connected && !matches!(n.kind, NodeKind::Document(_)) {
                let top = self.shadow_including_root_of(i);
                if n.owner_doc != top {
                    return Err(format!("node {i}: connected to {top} but owned by {}", n.owner_doc));
                }
            }
            if let Some(e) = n.element() {
                if !e.derived_in_step() {
                    return Err(format!("element {i}: id/class atoms differ from its attributes"));
                }
            }
            if matches!(&n.kind, NodeKind::Document(d) if !d.fragment_parse_host) || in_shadow && root == i {
                scopes.push(i);
            }
        }
        for scope in scopes {
            let mut want: FxHashMap<Atom, (u32, u32)> = FxHashMap::default();
            let mut want_labels: FxHashMap<Box<str>, Vec<u32>> = FxHashMap::default();
            let mut cur = self.n(scope).first_child;
            while cur != NIL {
                if let Some(e) = self.n(cur).element() {
                    if let Some(id) = e.id_atom().filter(|a| !a.is_empty()) {
                        want.entry(id.clone()).or_insert((cur, 0)).1 += 1;
                    }
                    if let Some(f) = label_for_of(e) {
                        want_labels.entry(f.into()).or_default().push(cur);
                    }
                }
                cur = self.following_in(cur, scope);
            }
            let have = self.scope_index(scope);
            let have_len = have.map_or(0, |m| m.ids.len());
            if have_len != want.len() {
                return Err(format!("scope {scope}: {have_len} ids indexed, {} in the tree", want.len()));
            }
            let have_labels = have.map_or(0, |m| m.labels_for.len());
            if have_labels != want_labels.len() {
                return Err(format!(
                    "scope {scope}: {have_labels} label `for` values indexed, {} in the tree",
                    want_labels.len()
                ));
            }
            for (f, mut labels) in want_labels {
                let mut indexed = have.and_then(|m| m.labels_for.get(&*f)).cloned().unwrap_or_default();
                labels.sort_unstable();
                indexed.sort_unstable();
                if indexed != labels {
                    return Err(format!("scope {scope}: labels for {f:?} indexed {indexed:?}, tree {labels:?}"));
                }
            }
            for (id, (first, count)) in want {
                let Some(entry) = have.and_then(|m| m.ids.get(&*id)) else {
                    return Err(format!("scope {scope}: id {id:?} not indexed"));
                };
                let indexed_first = entry.first.get();
                if entry.count != count || (indexed_first != NIL && indexed_first != first) {
                    return Err(format!(
                        "scope {scope}: id {id:?} indexed ({indexed_first}, {}), tree ({first}, {count})",
                        entry.count
                    ));
                }
            }
        }
        // Each document's kept document element, head and body are what
        // walking its children finds.
        for i in 0..self.slot_count() {
            if !self.slot_live(i) {
                continue;
            }
            let NodeKind::Document(d) = &self.n(i).kind else { continue };
            let root = self.first_element_child_idx(i);
            let (head, body) = match root {
                r if r != NIL && self.is_html_root(r) => (self.head_child_idx(r, NIL), self.body_child_idx(r, NIL)),
                _ => (NIL, NIL),
            };
            if (d.document_element, d.head, d.body) != (root, head, body) {
                return Err(format!(
                    "document {i}: kept (root, head, body) ({}, {}, {}), tree ({root}, {head}, {body})",
                    d.document_element, d.head, d.body
                ));
            }
        }
        Ok(())
    }

    /// Connectedness by walking to the shadow-including root.
    pub(crate) fn connected_by_walk(&self, i: u32) -> bool {
        matches!(&self.n(self.shadow_including_root_of(i)).kind, NodeKind::Document(d) if !d.fragment_parse_host)
    }

    fn shadow_including_root_of(&self, mut i: u32) -> u32 {
        loop {
            i = self.root_idx(i);
            match &self.n(i).kind {
                NodeKind::Fragment(f) if f.shadow.is_some() => i = f.host,
                _ => return i,
            }
        }
    }
}

impl Dom {
    // ----- document element, head and body -----------------------------

    /// The document whose document element is `parent`, an HTML `html`
    /// element (the only one with a head and a body), if any.
    fn document_of_html_root(&self, parent: u32) -> u32 {
        let doc = self.n(parent).parent;
        match doc != NIL
            && matches!(&self.n(doc).kind, NodeKind::Document(d) if d.document_element == parent)
            && self.is_html_root(parent)
        {
            true => doc,
            false => NIL,
        }
    }

    /// Records `element` (NIL: none) as `doc`'s document element, with its
    /// `head` and `body` (none unless it is an HTML `html` element).
    fn set_document_element(&mut self, doc: u32, element: u32) {
        let (head, body) = match element {
            e if e != NIL && self.is_html_root(e) => (self.head_child_idx(e, NIL), self.body_child_idx(e, NIL)),
            _ => (NIL, NIL),
        };
        if let NodeKind::Document(d) = &mut self.n_mut(doc).kind {
            d.document_element = element;
            d.head = head;
            d.body = body;
        }
    }

    /// After element `node` was linked under `parent`: it may be a
    /// document's document element now, or that element's head or body.
    fn document_roots_linked(&mut self, node: u32, parent: u32) {
        if let NodeKind::Document(d) = &self.n(parent).kind {
            let current = d.document_element;
            // The first element child: a document has one, but the parsers'
            // raw links do not check.
            let first = self.first_element_child_idx(parent);
            if first != current {
                self.set_document_element(parent, first);
            }
            return;
        }
        let doc = self.document_of_html_root(parent);
        if doc == NIL {
            return;
        }
        let Some(e) = self.n(node).element().filter(|e| e.is_html()) else { return };
        if e.name.local == local_name!("head") {
            let head = self.head_child_idx(parent, NIL);
            if let NodeKind::Document(d) = &mut self.n_mut(doc).kind {
                d.head = head;
            }
        } else if crate::dom::is_body_name(&e.name.local) {
            let body = self.body_child_idx(parent, NIL);
            if let NodeKind::Document(d) = &mut self.n_mut(doc).kind {
                d.body = body;
            }
        }
    }

    /// Before element `node` is unlinked: the document element, head or
    /// body it is passes to the next such sibling (the first after it).
    fn document_roots_unlinking(&mut self, node: u32) {
        let parent = self.n(node).parent;
        if parent == NIL {
            return;
        }
        if let NodeKind::Document(d) = &self.n(parent).kind {
            if d.document_element == node {
                let mut next = self.n(node).next;
                while next != NIL && !self.n(next).is_element() {
                    next = self.n(next).next;
                }
                self.set_document_element(parent, next);
            }
            return;
        }
        let doc = self.document_of_html_root(parent);
        if doc == NIL {
            return;
        }
        let NodeKind::Document(d) = &self.n(doc).kind else { return };
        let (head, body) = (d.head, d.body);
        if head == node {
            let next = self.head_child_idx(parent, node);
            if let NodeKind::Document(d) = &mut self.n_mut(doc).kind {
                d.head = next;
            }
        } else if body == node {
            let next = self.body_child_idx(parent, node);
            if let NodeKind::Document(d) = &mut self.n_mut(doc).kind {
                d.body = next;
            }
        }
    }
}

/// The non-empty `for` of an HTML `<label>` element, which the scope index
/// keys it by.
#[inline]
pub(crate) fn label_for_of(e: &crate::node::ElementData) -> Option<&str> {
    if !(e.is_html() && e.name.local == local_name!("label")) {
        return None;
    }
    e.attr_local(&local_name!("for")).filter(|f| !f.is_empty())
}
