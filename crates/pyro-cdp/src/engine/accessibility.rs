//! `Accessibility.getFullAXTree`, `getPartialAXTree` and `queryAXTree`.
//!
//! Each command walks the document once and builds a Chrome-shaped tree from
//! the driver's ARIA role and accessible-name computation (the same code
//! `getByRole` uses). Nothing is cached or tracked between commands, so DOM
//! mutations and tasks pay nothing for this domain.
//!
//! The tree follows Chromium's structure where that is cheap to derive: a
//! `RootWebArea` for the document, `<html>`/`<body>` and layout-only blocks as
//! ignored nodes, unsemantic inline elements flattened into their parent,
//! `StaticText` for text, `display:none` content left out and `aria-hidden`
//! subtrees kept as ignored nodes. Node ids are the DOM domain's backend node
//! ids. Not produced: `InlineTextBox` nodes, Chromium's synthesized nodes
//! (list markers, the `<select>` popup, text-field inner editors), name
//! `sources`, and shadow/child-frame contents (an `<iframe>` is an `Iframe`
//! leaf; its tree is fetched with `frameId`).
use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;

use pyro_dom::forms::InputType;
use pyro_dom::layout::Layout;
use pyro_dom::style::{BoxKind, ComputedStyle};
use pyro_dom::{Dom, NodeId, NodeKind};
use pyro_webapi::PageDom;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{json, Value};

use super::dom::NodeParams;
use super::driver::{
    ax_name_with_owns, aria_attr, aria_true, attr, has_aria_labelledby, has_explicit_name, has_minimum_group_attr,
    id_refs, implicit_role, labels, local, normalize, role_of, role_of_str, text_of, AriaOwnsCache, NameVisited,
};
use super::{EngineHost, Queued};
use crate::msg::{self, CdpError, CdpResult};
use crate::target::PageCommand;

/// Most nodes one command builds; past it the command fails explicitly
/// instead of serializing an unbounded reply.
const MAX_AX_NODES: usize = 16384;

/// Why a node is in the tree but ignored (Chromium's `ignoredReasons`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ignored {
    Uninteresting,
    Presentational,
    AriaHiddenElement,
    /// Inside the `aria-hidden`/`inert` element given.
    AriaHiddenSubtree(NodeId),
    /// A `<label>` wrapping the control given.
    LabelFor(NodeId),
    NotRendered,
}

/// Typed CDP `AXValue` without intermediate `serde_json::Value` map allocations.
enum AxVal {
    Bool(bool),
    BoolOrUndef(bool),
    Token(Cow<'static, str>),
    Tristate(&'static str),
    Int(i64),
    Num(f64),
    Str(String),
    TokenList(String),
}

impl Serialize for AxVal {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = s.serialize_map(Some(2))?;
        match self {
            AxVal::Bool(v) => {
                map.serialize_entry("type", "boolean")?;
                map.serialize_entry("value", v)?;
            }
            AxVal::BoolOrUndef(v) => {
                map.serialize_entry("type", "booleanOrUndefined")?;
                map.serialize_entry("value", v)?;
            }
            AxVal::Token(v) => {
                map.serialize_entry("type", "token")?;
                map.serialize_entry("value", v.as_ref())?;
            }
            AxVal::Tristate(v) => {
                map.serialize_entry("type", "tristate")?;
                map.serialize_entry("value", v)?;
            }
            AxVal::Int(v) => {
                map.serialize_entry("type", "integer")?;
                map.serialize_entry("value", v)?;
            }
            AxVal::Num(n) => {
                map.serialize_entry("type", "number")?;
                if n.fract() == 0.0 && n.abs() < 1e15 {
                    map.serialize_entry("value", &(*n as i64))?;
                } else {
                    map.serialize_entry("value", n)?;
                }
            }
            AxVal::Str(v) => {
                map.serialize_entry("type", "string")?;
                map.serialize_entry("value", v.as_str())?;
            }
            AxVal::TokenList(v) => {
                map.serialize_entry("type", "tokenList")?;
                map.serialize_entry("value", v.as_str())?;
            }
        }
        map.end()
    }
}

/// A property value that names other DOM nodes, resolved to backend ids when
/// serialized.
enum Prop {
    Plain(AxVal),
    /// `nodeList`: related nodes with their text.
    Nodes(Vec<(NodeId, String)>),
    /// `idrefList`: the attribute value and the nodes its IDREFs name.
    IdRefs(String, Vec<(NodeId, String)>),
}

struct AxNode {
    node: NodeId,
    parent: Option<usize>,
    children: Vec<usize>,
    ignored: Option<Ignored>,
    internal: bool,
    role: &'static str,
    /// An explicit `role` token that is not one of the static names.
    custom_role: Option<String>,
    name: String,
    description: Option<String>,
    value: Option<AxVal>,
    props: Vec<(&'static str, Prop)>,
    pending_ctx: Option<Ctx>,
}

impl AxNode {
    fn role(&self) -> &str {
        self.custom_role.as_deref().unwrap_or(self.role)
    }
}

/// Outside the topmost modal dialog: neither it, inside it, nor one of its
/// shadow-including ancestors (Chromium leaves what a modal dialog blocks
/// out of the tree). One empty-set check without a modal dialog.
fn blocked_by_modal(dom: &Dom, el: NodeId) -> bool {
    dom.blocked_by_modal(el)
}

/// Inherited walk state.
#[derive(Clone, Copy, Default)]
struct Ctx {
    /// The `aria-hidden`/`inert` element this node is inside.
    hidden: Option<NodeId>,
    /// `editable` of the enclosing contenteditable host.
    editable: Option<&'static str>,
    /// Text of a `<label>` wrapping its control (Chromium ignores it).
    label_text: bool,
    /// Parent has `visibility: hidden`.
    invisible: bool,
    /// Inside sectioning content or an element with a sectioning role (`<header>`/`<footer>`).
    in_sectioning: bool,
    /// Inside an `<article>`, `<aside>`, `<nav>` or `<section>` element.
    in_sectioning_element: bool,
    /// Immediate parent element is a presentational `<ul>`/`<ol>`/`<menu>`.
    parent_presentational_list: bool,
    /// Nearest enclosing `<table>` is presentational.
    presentational_table: bool,
    /// Inside a `<map>` element.
    in_map: bool,
    /// Number of enclosing lists.
    lists: u32,
}

/// What an element contributes.
enum Class {
    /// Not in the tree; its children attach to the parent.
    Flatten,
    Node {
        role: &'static str,
        custom: Option<String>,
        internal: bool,
        ignored: Option<Ignored>,
    },
}

fn node(role: &'static str) -> Class {
    Class::Node { role, custom: None, internal: false, ignored: None }
}
fn internal(role: &'static str) -> Class {
    Class::Node { role, custom: None, internal: true, ignored: None }
}
fn ignored(reason: Ignored) -> Class {
    Class::Node { role: "none", custom: None, internal: false, ignored: Some(reason) }
}

/// Interns the ARIA roles the driver computes (all static names) so nodes
/// carry `&'static str`; anything else is kept as an owned custom role.
fn static_role(role: &str) -> Option<&'static str> {
    const ROLES: &[&str] = &[
        "alert",
        "alertdialog",
        "application",
        "article",
        "banner",
        "blockquote",
        "button",
        "caption",
        "cell",
        "checkbox",
        "code",
        "columnheader",
        "combobox",
        "complementary",
        "contentinfo",
        "definition",
        "deletion",
        "dialog",
        "directory",
        "document",
        "emphasis",
        "feed",
        "figure",
        "form",
        "generic",
        "grid",
        "gridcell",
        "group",
        "heading",
        "image",
        "insertion",
        "link",
        "list",
        "listbox",
        "listitem",
        "log",
        "main",
        "mark",
        "marquee",
        "math",
        "menu",
        "menubar",
        "menuitem",
        "menuitemcheckbox",
        "menuitemradio",
        "meter",
        "navigation",
        "none",
        "note",
        "option",
        "paragraph",
        "presentation",
        "progressbar",
        "radio",
        "radiogroup",
        "region",
        "row",
        "rowgroup",
        "rowheader",
        "scrollbar",
        "search",
        "searchbox",
        "separator",
        "slider",
        "spinbutton",
        "status",
        "strong",
        "subscript",
        "superscript",
        "switch",
        "tab",
        "table",
        "tablist",
        "tabpanel",
        "term",
        "textbox",
        "time",
        "timer",
        "toolbar",
        "tooltip",
        "tree",
        "treegrid",
        "treeitem",
    ];
    ROLES.binary_search(&role).ok().map(|i| ROLES[i])
}

fn from_role(role: &str) -> Class {
    match static_role(role) {
        Some(r) => node(r),
        None => Class::Node { role: "generic", custom: Some(role.to_owned()), internal: false, ignored: None },
    }
}

/// The ARIA roles Chromium accepts in a `role` token besides the static AX names above: the Digital
/// Publishing and Graphics modules, the landmark-like `sectionheader`/`sectionfooter` and the ARIA 1.3
/// `comment`/`suggestion`. Abstract roles and anything else are not roles: the token is skipped.
fn known_role(token: &str) -> bool {
    const EXTRA: &[&str] = &[
        "comment",
        "doc-abstract",
        "doc-acknowledgments",
        "doc-afterword",
        "doc-appendix",
        "doc-backlink",
        "doc-biblioentry",
        "doc-bibliography",
        "doc-biblioref",
        "doc-chapter",
        "doc-colophon",
        "doc-conclusion",
        "doc-cover",
        "doc-credit",
        "doc-credits",
        "doc-dedication",
        "doc-endnote",
        "doc-endnotes",
        "doc-epigraph",
        "doc-epilogue",
        "doc-errata",
        "doc-example",
        "doc-footnote",
        "doc-foreword",
        "doc-glossary",
        "doc-glossref",
        "doc-index",
        "doc-introduction",
        "doc-noteref",
        "doc-notice",
        "doc-pagebreak",
        "doc-pagefooter",
        "doc-pageheader",
        "doc-pagelist",
        "doc-part",
        "doc-preface",
        "doc-prologue",
        "doc-pullquote",
        "doc-qna",
        "doc-subtitle",
        "doc-tip",
        "doc-toc",
        "graphics-document",
        "graphics-object",
        "graphics-symbol",
        "sectionfooter",
        "sectionheader",
        "suggestion",
    ];
    token == "img" || static_role(token).is_some() || EXTRA.binary_search(&token).is_ok()
}

/// `aria-label` with text or an `aria-labelledby`: what makes a `region` or `form` a landmark.
fn has_aria_name(dom: &Dom, el: NodeId) -> bool {
    has_explicit_name(dom, el)
}

/// A global ARIA attribute, which keeps `role=none`/`presentation` from removing the element's native role
/// (ARIA "presentational roles conflict resolution"): label and the other naming attributes count even where
/// the native role prohibits a name.
fn has_global_aria_attr(dom: &Dom, el: NodeId) -> bool {
    const GLOBAL: &[&str] = &[
        "aria-atomic",
        "aria-busy",
        "aria-controls",
        "aria-current",
        "aria-describedby",
        "aria-description",
        "aria-details",
        "aria-disabled",
        "aria-dropeffect",
        "aria-errormessage",
        "aria-flowto",
        "aria-grabbed",
        "aria-haspopup",
        "aria-invalid",
        "aria-keyshortcuts",
        "aria-label",
        "aria-labelledby",
        "aria-live",
        "aria-owns",
        "aria-relevant",
        "aria-roledescription",
    ];
    GLOBAL.iter().any(|a| aria_attr(dom, el, a).is_some())
}

fn boolean(v: bool) -> Prop {
    Prop::Plain(AxVal::Bool(v))
}
fn boolean_or_undefined(v: bool) -> Prop {
    Prop::Plain(AxVal::BoolOrUndef(v))
}
fn token(v: &str) -> Prop {
    Prop::Plain(AxVal::Token(Cow::Owned(v.to_owned())))
}
fn token_static(v: &'static str) -> Prop {
    Prop::Plain(AxVal::Token(Cow::Borrowed(v)))
}
fn tristate(v: &'static str) -> Prop {
    Prop::Plain(AxVal::Tristate(v))
}
fn number(n: f64) -> Prop {
    Prop::Plain(AxVal::Num(n))
}

fn num_attr(dom: &Dom, id: NodeId, name: &str) -> Option<f64> {
    attr(dom, id, name).and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite())
}

/// `href`/`src` resolved against the document base, or `None` when it does
/// not resolve (Chromium then reports no `url`).
fn resolve(dom: &Dom, id: NodeId, value: &str) -> Option<String> {
    let doc = dom.node_document(id).ok()?;
    let base = pyro_net::Url::parse(dom.document_base_url(doc).ok()?).ok()?;
    base.join(value.trim()).ok().map(|u| u.to_string())
}

fn blank(node: NodeId, role: &'static str) -> AxNode {
    AxNode {
        node,
        parent: None,
        children: Vec::new(),
        ignored: None,
        internal: false,
        role,
        custom_role: None,
        name: String::new(),
        description: None,
        value: None,
        props: Vec::new(),
        pending_ctx: None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DescribeMode {
    All,
    Only(NodeId),
    Deferred,
}

struct Builder<'a> {
    dom: &'a Dom,
    layout: &'a Layout,
    doc: NodeId,
    focused: Option<NodeId>,
    nodes: Vec<AxNode>,
    /// Flattened (and skipped) elements and the tree node their content
    /// attaches to, for `getPartialAXTree` on them.
    flattened: Option<HashMap<NodeId, usize>>,
    stack: Vec<Work>,
    over_budget: bool,
    /// Shared by every name the tree computes.
    pseudo_content: super::driver::PseudoContent,
    aria_owns: AriaOwnsCache,
    name_visited: NameVisited,
    option_selected: std::cell::RefCell<pyro_dom::OptionSelectedCache>,
    describe_mode: DescribeMode,
    /// When set, only walk DOM nodes along this ancestor path (non-relative partial AX queries).
    only_path: Option<Vec<NodeId>>,
    /// Reused child buffer for [`Builder::children`] to avoid per-element `Vec` allocations.
    kids_scratch: Vec<NodeId>,
}

/// A DOM node waiting to be added under tree node `parent`.
enum Work {
    Element { parent: usize, id: NodeId, ctx: Ctx },
    Text { parent: usize, id: NodeId, prev: Option<NodeId>, next: Option<NodeId>, ctx: Ctx },
}

impl<'a> Builder<'a> {
    fn new(
        dom: &'a Dom,
        layout: &'a Layout,
        doc: NodeId,
        track: bool,
        describe_mode: DescribeMode,
        only_path: Option<Vec<NodeId>>,
    ) -> Self {
        let focused = dom.focused(doc).ok().flatten();
        Builder {
            dom,
            layout,
            doc,
            focused,
            nodes: Vec::new(),
            flattened: track.then(HashMap::new),
            stack: Vec::new(),
            over_budget: false,
            pseudo_content: Default::default(),
            aria_owns: Default::default(),
            name_visited: Default::default(),
            option_selected: Default::default(),
            describe_mode,
            only_path,
            kids_scratch: Vec::new(),
        }
    }

    fn push(&mut self, parent: Option<usize>, n: AxNode) -> usize {
        let idx = self.nodes.len();
        self.nodes.push(AxNode { parent, ..n });
        if let Some(p) = parent {
            self.nodes[p].children.push(idx);
        }
        idx
    }

    fn build(&mut self, title: String, url: Option<String>) {
        let mut root = blank(self.doc, "RootWebArea");
        root.internal = true;
        root.name = title;
        root.props.push(("focusable", boolean_or_undefined(true)));
        if self.focused.is_none() {
            root.props.push(("focused", boolean_or_undefined(true)));
        }
        if let Some(url) = url {
            root.props.push(("url", Prop::Plain(AxVal::Str(url))));
        }
        let idx = self.push(None, root);
        self.children(idx, self.doc, Ctx::default());
        // An explicit stack, so arbitrarily deep documents do not recurse.
        while let Some(work) = self.stack.pop() {
            if self.nodes.len() > MAX_AX_NODES {
                self.over_budget = true;
                return;
            }
            match work {
                Work::Element { parent, id, ctx } => self.element(parent, id, ctx),
                Work::Text { parent, id, prev, next, ctx } => {
                    let dom = self.dom;
                    if let Ok(NodeKind::Text(t) | NodeKind::CData(t)) = dom.node(id).map(|n| &n.kind) {
                        self.text(parent, id, t, prev, next, ctx);
                    }
                }
            }
        }
    }

    /// Queues the children of `of` under tree node `parent`, in order.
    fn children(&mut self, parent: usize, of: NodeId, ctx: Ctx) {
        let dom = self.dom;
        if let Some(path) = &self.only_path {
            if Some(&of) == path.last() {
                return;
            }
            for c in dom.children(of).into_iter().flatten() {
                if path.contains(&c) && matches!(dom.node(c).map(|n| &n.kind), Ok(NodeKind::Element(_))) {
                    self.stack.push(Work::Element { parent, id: c, ctx });
                }
            }
            return;
        }
        self.kids_scratch.clear();
        if let Ok(Some(sr)) = dom.shadow_root(of) {
            if let Ok(iter) = dom.children(sr) {
                self.kids_scratch.extend(iter);
            }
        } else if local(dom, of) == Some("slot") {
            let assigned = dom.assigned_nodes(of, false).unwrap_or_default();
            if !assigned.is_empty() {
                self.kids_scratch.extend(assigned);
            } else if let Ok(iter) = dom.children(of) {
                self.kids_scratch.extend(iter);
            }
        } else if let Ok(iter) = dom.children(of) {
            self.kids_scratch.extend(iter);
        }
        let kids = &self.kids_scratch;
        let start = self.stack.len();
        for (i, &c) in kids.iter().enumerate() {
            match dom.node(c).map(|n| &n.kind) {
                Ok(NodeKind::Text(_) | NodeKind::CData(_)) => {
                    let prev = kids[..i].iter().rev().copied().find(|k| !self.is_comment(*k));
                    let next = kids[i + 1..].iter().copied().find(|k| !self.is_comment(*k));
                    self.stack.push(Work::Text { parent, id: c, prev, next, ctx });
                }
                Ok(NodeKind::Element(_)) => self.stack.push(Work::Element { parent, id: c, ctx }),
                _ => {}
            }
        }
        self.stack[start..].reverse();
    }

    fn is_comment(&self, id: NodeId) -> bool {
        matches!(self.dom.node(id).map(|n| &n.kind), Ok(NodeKind::Comment(_)))
    }

    /// Whether a sibling keeps adjacent whitespace on the same line: text or
    /// a plain inline element.
    fn inline_sibling(&self, id: Option<NodeId>) -> bool {
        let Some(id) = id else { return false };
        match self.dom.node(id).map(|n| &n.kind) {
            Ok(NodeKind::Text(t) | NodeKind::CData(t)) => !t.trim().is_empty(),
            Ok(NodeKind::Element(_)) => {
                local(self.dom, id) != Some("br")
                    && self
                        .layout
                        .style()
                        .computed(self.dom, id)
                        .is_some_and(|c| c.box_kind == pyro_dom::style::BoxKind::Inline && !c.atomic_inline)
            }
            _ => false,
        }
    }

    fn text(&mut self, parent: usize, id: NodeId, raw: &str, prev: Option<NodeId>, next: Option<NodeId>, ctx: Ctx) {
        if ctx.invisible {
            return;
        }
        // Collapsed whitespace, trimmed at block edges.
        let mut text = String::with_capacity(raw.len());
        let mut space = false;
        for ch in raw.chars() {
            if ch.is_ascii_whitespace() {
                space = true;
            } else {
                if space {
                    text.push(' ');
                }
                space = false;
                text.push(ch);
            }
        }
        if space {
            text.push(' ');
        }
        // A lone space between replaced elements (images, frames, controls)
        // is not a text run in Chromium.
        let replaced = |n: Option<NodeId>| {
            n.is_some_and(|n| {
                self.is_svg_root(n)
                    || matches!(
                        local(self.dom, n),
                        Some(
                            "img"
                                | "iframe"
                                | "canvas"
                                | "input"
                                | "button"
                                | "select"
                                | "textarea"
                                | "video"
                                | "audio"
                                | "object"
                                | "embed"
                        )
                    )
            })
        };
        if text == " " && (replaced(prev) || replaced(next)) {
            return;
        }
        if text.starts_with(' ') && !self.inline_sibling(prev) {
            text.remove(0);
        }
        if text.ends_with(' ') && !self.inline_sibling(next) {
            text.pop();
        }
        if text.is_empty() {
            return;
        }
        let mut n = blank(id, "StaticText");
        n.internal = true;
        n.name = text;
        if let Some(root) = ctx.hidden {
            n.ignored = Some(Ignored::AriaHiddenSubtree(root));
        } else if ctx.label_text {
            n.ignored = Some(Ignored::Presentational);
        } else if let Some(e) = ctx.editable {
            n.props.push(("editable", token(e)));
        }
        self.push(Some(parent), n);
    }

    fn flatten(&mut self, el: NodeId, parent: usize) {
        if let Some(map) = &mut self.flattened {
            map.insert(el, parent);
        }
    }

    fn element(&mut self, parent: usize, el: NodeId, mut ctx: Ctx) {
        let dom = self.dom;
        let style = self.layout.style();
        let tag = local(dom, el);
        let in_select = matches!(tag, Some("option" | "optgroup"))
            && dom
                .parent_element(el)
                .ok()
                .flatten()
                .is_some_and(|p| matches!(local(dom, p), Some("select" | "optgroup")));
        // An `<area>` of an image map is `display: none` and still an AX node (a link), as in Chromium.
        let area_in_map = tag == Some("area") && ctx.in_map;
        // SVG elements that are never rendered: their text (a `<title>`) is not content of the tree.
        let svg_unrendered = self.is_svg_element(el)
            && dom.element(el).is_ok_and(|e| {
                matches!(
                    &*e.name.local,
                    "title"
                        | "desc"
                        | "metadata"
                        | "defs"
                        | "style"
                        | "script"
                        | "clipPath"
                        | "mask"
                        | "marker"
                        | "pattern"
                        | "linearGradient"
                        | "radialGradient"
                        | "filter"
                        | "symbol"
                )
            });
        let skipped = svg_unrendered || matches!(
            tag,
            Some(
                "script"
                    | "style"
                    | "noscript"
                    | "template"
                    | "head"
                    | "title"
                    | "meta"
                    | "link"
                    | "base"
                    | "canvas"
                    | "datalist"
                    | "param"
                    | "source"
                    | "track"
            )
        ) || tag == Some("input") && dom.input_type(el).is_ok_and(|t| t == InputType::Hidden)
            || if in_select {
                attr(dom, el, "hidden").is_some()
            } else {
                !area_in_map && style.is_hidden(dom, el, Default::default())
            };
        if skipped {
            self.flatten(el, parent);
            return;
        }
        let computed = if !in_select { style.computed(dom, el) } else { None };
        // Compute ancestor flags propagated to children of `el`.
        let mut child_ctx = ctx;
        if tag == Some("map") {
            child_ctx.in_map = true;
        }
        if matches!(tag, Some("article" | "aside" | "nav" | "section")) {
            child_ctx.in_sectioning_element = true;
        }
        if !child_ctx.in_sectioning {
            let role_attr = attr(dom, el, "role");
            let is_sec = (matches!(tag, Some("article" | "aside" | "main" | "nav" | "section"))
                && role_attr.is_none())
                || role_attr.is_some_and(|r| {
                    r.eq_ignore_ascii_case("article")
                        || r.eq_ignore_ascii_case("complementary")
                        || r.eq_ignore_ascii_case("main")
                        || r.eq_ignore_ascii_case("navigation")
                        || r.eq_ignore_ascii_case("region")
                });
            if is_sec {
                child_ctx.in_sectioning = true;
            }
        }
        child_ctx.parent_presentational_list = matches!(tag, Some("ul" | "ol" | "menu"))
            && self.is_presentational_container(el, tag);
        if tag == Some("table") {
            child_ctx.presentational_table = self.is_presentational_container(el, tag);
        }
        if !in_select && computed.is_some_and(|c| c.visibility_hidden) {
            // Not rendered itself; a `visibility: visible` descendant is.
            self.flatten(el, parent);
            self.children(parent, el, Ctx { invisible: true, ..child_ctx });
            return;
        }
        ctx.invisible = false;
        child_ctx.invisible = false;
        let hidden_root = ctx.hidden.is_none()
            && (aria_true(dom, el, "aria-hidden") || attr(dom, el, "inert").is_some() || blocked_by_modal(dom, el));
        if hidden_root {
            ctx.hidden = Some(el);
            child_ctx.hidden = Some(el);
        }
        let (role, custom, internal_role, mut why) = match self.classify(el, tag, ctx, computed) {
            Class::Flatten => {
                self.flatten(el, parent);
                self.children(parent, el, child_ctx);
                return;
            }
            Class::Node { role, custom, internal, ignored } => (role, custom, internal, ignored),
        };
        if let Some(Ignored::LabelFor(_)) = why {
            child_ctx.label_text = true;
        }
        if hidden_root {
            why = Some(Ignored::AriaHiddenElement);
        } else if let Some(root) = ctx.hidden {
            why = Some(Ignored::AriaHiddenSubtree(root));
        }
        let mut n = blank(el, role);
        n.internal = internal_role;
        n.custom_role = custom;
        n.ignored = why;
        if why.is_none() {
            match self.describe_mode {
                DescribeMode::All => self.describe(&mut n, tag, ctx),
                DescribeMode::Only(t) if t == el => self.describe(&mut n, tag, ctx),
                DescribeMode::Only(_) => {}
                DescribeMode::Deferred => n.pending_ctx = Some(ctx),
            }
        }
        let idx = self.push(Some(parent), n);
        let editable = attr(dom, el, "contenteditable").map(|v| v.trim().to_ascii_lowercase());
        match editable.as_deref() {
            Some("false") => child_ctx.editable = None,
            Some("plaintext-only") => child_ctx.editable = Some("plaintext"),
            Some(_) => child_ctx.editable = Some("richtext"),
            None => {}
        }
        if self.nodes[idx].role() == "list" {
            child_ctx.lists += 1;
        }
        // Leaves: replaced elements and controls whose DOM children are not
        // rendered content.
        let leaf = matches!(
            tag,
            Some(
                "input"
                    | "textarea"
                    | "img"
                    | "iframe"
                    | "frame"
                    | "hr"
                    | "br"
                    | "option"
                    | "meter"
                    | "progress"
                    | "video"
                    | "audio"
                    | "object"
                    | "embed"
            )
        );
        if leaf {
            return;
        }
        if tag == Some("details") && attr(dom, el, "open").is_none() {
            // Closed: only the summary is rendered.
            let summary = dom.children(el).into_iter().flatten().find(|c| local(dom, *c) == Some("summary"));
            if let Some(s) = summary {
                self.stack.push(Work::Element { parent: idx, id: s, ctx: child_ctx });
            }
            return;
        }
        self.children(idx, el, child_ctx);
    }

    fn is_svg_root(&self, el: NodeId) -> bool {
        self.dom
            .element(el)
            .ok()
            .is_some_and(|e| &*e.name.local == "svg" && e.namespace() == "http://www.w3.org/2000/svg")
    }

    fn focusable(&self, el: NodeId, tag: Option<&str>) -> bool {
        let dom = self.dom;
        dom.is_focusable(el).unwrap_or(false)
            || tag == Some("dialog")
            || tag == Some("option")
                && !dom.is_disabled(el).unwrap_or(false)
                && dom
                    .parent_element(el)
                    .ok()
                    .flatten()
                    .is_some_and(|p| matches!(local(dom, p), Some("select" | "optgroup")))
    }

    /// Chromium's role for an element (or that it is flattened / ignored).
    fn classify(&self, el: NodeId, tag: Option<&str>, ctx: Ctx, computed: Option<ComputedStyle>) -> Class {
        let dom = self.dom;
        // The first token naming a role Chromium knows, whatever its case (the rest are fallbacks); `region` and
        // `form` only count with a name. An element whose tokens are all unknown has its native role.
        let role_attr = aria_attr(dom, el, "role");
        let explicit = role_attr.and_then(|r| {
            r.split_ascii_whitespace().find_map(|tok| {
                let lower = if tok.bytes().any(|b| b.is_ascii_uppercase()) {
                    Cow::Owned(tok.to_ascii_lowercase())
                } else {
                    Cow::Borrowed(tok)
                };
                if known_role(&lower) && (!matches!(lower.as_ref(), "region" | "form") || has_aria_name(dom, el)) {
                    Some(lower.into_owned())
                } else {
                    None
                }
            })
        });
        // Whether the native role is read without the `role` attribute (`implicit_role`): every token unknown, or
        // `none`/`presentation` that a focusable element or a global ARIA attribute overrules.
        let mut native_only = role_attr.is_some_and(|r| r.split_ascii_whitespace().next().is_some()) && explicit.is_none();
        if let Some(explicit) = &explicit {
            match explicit.as_str() {
                "presentation" | "none" => {
                    if self.focusable(el, tag) || has_global_aria_attr(dom, el) {
                        native_only = true;
                    } else if has_minimum_group_attr(dom, el) && tag != Some("cite") {
                        return node("group");
                    } else {
                        return Class::Flatten;
                    }
                }
                "img" => return node("image"),
                "generic" => {
                    if has_minimum_group_attr(dom, el) && tag != Some("cite") {
                        return node("group");
                    }
                    return node("generic");
                }
                // Deprecated in ARIA 1.2: a list.
                "directory" => return node("list"),
                other => return from_role(other),
            }
        } else if (tag == Some("li") && ctx.parent_presentational_list)
            || (matches!(tag, Some("tr" | "td" | "th" | "thead" | "tbody" | "tfoot")) && ctx.presentational_table)
        {
            // A list item or table part of a presentational list or table has no role of its own.
            return Class::Flatten;
        }
        // SVG content below the root: Chromium exposes links, images, and named groups and shapes.
        if !self.is_svg_root(el) && self.is_svg_element(el) {
            return self.svg_class(el);
        }
        match tag {
            Some("html" | "body") => return ignored(Ignored::Uninteresting),
            Some("label") => {
                return match self.labelled_control(el) {
                    Some(control) => ignored(Ignored::LabelFor(control)),
                    None => internal("LabelText"),
                };
            }
            Some("abbr") => return internal("Abbr"),
            Some("dl") => return internal("DescriptionList"),
            Some("figcaption") => return internal("Figcaption"),
            Some("legend") => return internal("Legend"),
            Some("iframe" | "frame") => return internal("Iframe"),
            Some("br") => return internal("LineBreak"),
            Some("summary")
                if dom.parent_element(el).ok().flatten().is_some_and(|p| local(dom, p) == Some("details")) =>
            {
                return internal("DisclosureTriangle")
            }
            Some("cite") => return internal("html-cite"),
            Some("s") => return node("deletion"),
            Some("form") => return node("form"),
            Some("dir") => return node("list"),
            // `<header>`/`<footer>` of sectioning content are not landmarks: Chromium's own roles.
            Some("header") if ctx.in_sectioning => return node("sectionheader"),
            Some("footer") if ctx.in_sectioning => return node("sectionfooter"),
            // An `<aside>` in `<article>`, `<aside>`, `<nav>` or `<section>` is generic unless named (HTML-AAM).
            Some("aside") if !has_aria_name(dom, el) && ctx.in_sectioning_element => return node("generic"),
            Some("tbody") => return node("rowgroup"),
            _ => {}
        }
        if self.is_svg_root(el) {
            return node("image");
        }
        // HTML-AAM: an element with `autofocus`/`draggable`/`popover` and no other role is a `group`.
        let native = if native_only {
            implicit_role(dom, el).or_else(|| (has_minimum_group_attr(dom, el) && tag != Some("cite")).then(|| "group".to_owned()))
        } else {
            role_of(dom, el)
        };
        // Scoped focusgroup implied roles (Open UI focusgroup v2): an element with no role of its own, or
        // a button (not a feed item), takes the role its focusgroup gives its items, and an owner with no role
        // the role of its behaviour.
        if matches!(native.as_deref(), None | Some("button")) {
            if let Some(role) = self.focusgroup_role(el, native.is_some()) {
                return node(role);
            }
        }
        match native.as_deref() {
            Some("presentation" | "none") => Class::Flatten,
            Some("img") => node("image"),
            // The document role is the RootWebArea.
            Some("document") => ignored(Ignored::Uninteresting),
            Some(role) => from_role(role),
            None => self.generic(el, computed),
        }
    }

    /// The role a `focusgroup` implies for `el`, which has no explicit or native role (`button`: its native role
    /// is a button, which an item role replaces except in a feed). The owner's own role comes first; an item
    /// (a focusable element of an owner outside any top-layer or opted-out subtree) takes its owner's item role
    /// when the owner's role is the one its behaviour implies (an explicit or native role of another kind
    /// on the owner, `role=list` on a feed, means a mismatch and no inference).
    fn focusgroup_role(&self, el: NodeId, button: bool) -> Option<&'static str> {
        use pyro_dom::focus_group::{Focusgroup, FocusgroupBehavior as B};
        let dom = self.dom;
        let owner_role = |behavior: B| match behavior {
            B::Toolbar => Some("toolbar"),
            B::Tablist => Some("tablist"),
            B::Radiogroup => Some("radiogroup"),
            B::Listbox => Some("listbox"),
            B::Menu => Some("menu"),
            B::Menubar => Some("menubar"),
            B::Feed => Some("feed"),
            B::Grid => None,
        };
        if !button {
            if let Some(Focusgroup::Owner(flags)) = dom.focusgroup(el) {
                if let Some(role) = owner_role(flags.behavior) {
                    return Some(role);
                }
            }
        }
        if !dom.is_focusable(el).unwrap_or(false) {
            return None;
        }
        let (owner, flags) = dom.focusgroup_owner_of(el)?;
        let item = match flags.behavior {
            B::Tablist => "tab",
            B::Radiogroup => "radio",
            B::Listbox => "option",
            B::Menu | B::Menubar => "menuitem",
            B::Feed if !button => "article",
            B::Feed | B::Toolbar | B::Grid => return None,
        };
        match role_of(dom, owner) {
            Some(r) if Some(r.as_str()) != owner_role(flags.behavior) => None,
            _ => Some(item),
        }
    }

    fn is_svg_element(&self, el: NodeId) -> bool {
        self.dom.element(el).ok().is_some_and(|e| e.namespace() == "http://www.w3.org/2000/svg")
    }

    /// What an SVG element below the `<svg>` root contributes (SVG-AAM): `a` with `href` or `xlink:href` a link,
    /// `image` an image, and a `g` or shape that has a name (`aria-label`, `aria-labelledby` or a `<title>` child) a
    /// group or a graphics symbol; the rest is not in the tree and its children attach to the parent.
    fn svg_class(&self, el: NodeId) -> Class {
        let dom = self.dom;
        let Ok(e) = dom.element(el) else { return Class::Flatten };
        let name: &str = &e.name.local;
        let titled = dom.children(el).into_iter().flatten().any(|c| dom.element(c).is_ok_and(|c| &*c.name.local == "title"));
        let named = has_aria_name(dom, el) || titled;
        match name {
            "a" if e.attrs.iter().any(|a| &*a.name.local == "href") => node("link"),
            "image" => node("image"),
            "g" if named => node("group"),
            "circle" | "ellipse" | "line" | "path" | "polygon" | "polyline" | "rect" if named => node("graphics-symbol"),
            _ => Class::Flatten,
        }
    }

    /// Whether a list or table container has an un-overridden presentational role.
    fn is_presentational_container(&self, container: NodeId, tag: Option<&str>) -> bool {
        let dom = self.dom;
        let first = attr(dom, container, "role")
            .and_then(|r| r.split_ascii_whitespace().map(str::to_ascii_lowercase).find(|t| known_role(t)));
        matches!(first.as_deref(), Some("presentation" | "none"))
            && !self.focusable(container, tag)
            && !has_global_aria_attr(dom, container)
    }

    /// An element with no role: a `generic` node when it carries anything an
    /// author could reference or a block holding inline content, flattened
    /// when inline, ignored otherwise.
    fn generic(&self, el: NodeId, computed: Option<ComputedStyle>) -> Class {
        let dom = self.dom;
        let Ok(e) = dom.element(el) else { return Class::Flatten };
        let keep = (local(dom, el) == Some("input") && !dom.input_type(el).is_ok_and(|t| t == InputType::Hidden))
            || e.attrs.iter().any(|a| {
                let n = &*a.name.local;
                matches!(n, "id" | "title" | "tabindex")
                    || n == "contenteditable" && !a.value.eq_ignore_ascii_case("false")
                    || n.starts_with("aria-") && n != "aria-hidden"
            });
        if keep {
            return node("generic");
        }
        let style = self.layout.style();
        let cs = computed.or_else(|| style.computed(dom, el));
        if cs.is_some_and(|c| c.display_contents || (c.box_kind == BoxKind::Inline && !c.atomic_inline)) {
            return Class::Flatten;
        }
        let inline_content = dom.children(el).into_iter().flatten().any(|c| match dom.node(c).map(|n| &n.kind) {
            Ok(NodeKind::Text(t) | NodeKind::CData(t)) => !t.trim().is_empty(),
            Ok(NodeKind::Element(_)) => {
                local(dom, c) == Some("br")
                    || style.computed(dom, c).is_some_and(|cs| cs.box_kind == BoxKind::Inline)
            }
            _ => false,
        });
        if inline_content {
            node("generic")
        } else {
            ignored(Ignored::Uninteresting)
        }
    }

    /// The labelable control inside a `<label>` that it names.
    fn labelled_control(&self, label: NodeId) -> Option<NodeId> {
        let dom = self.dom;
        if attr(dom, label, "for").is_some() {
            return None;
        }
        dom.descendants(label).into_iter().flatten().skip(1).find(|d| match local(dom, *d) {
            Some("input") => !dom.input_type(*d).is_ok_and(|t| t == InputType::Hidden),
            Some("button" | "meter" | "output" | "progress" | "select" | "textarea") => true,
            _ => false,
        })
    }

    /// Name, description, value and properties of an unignored element.
    fn describe(&self, n: &mut AxNode, tag: Option<&str>, ctx: Ctx) {
        let dom = self.dom;
        let el = n.node;
        let role: &str = n.custom_role.as_deref().unwrap_or(n.role);
        n.name = match role {
            "LineBreak" => {
                if aria_attr(dom, el, "aria-label").is_some()
                    || aria_attr(dom, el, "aria-labelledby").is_some()
                    || attr(dom, el, "title").is_some()
                {
                    ax_name_with_owns(
                        dom,
                        self.layout,
                        self.doc,
                        el,
                        &self.pseudo_content,
                        &self.aria_owns,
                        &self.name_visited,
                        true,
                    )
                } else {
                    "\n".into()
                }
            }
            // Options of a `<select>` have no box; name them from their label
            // or text as Chromium does.
            "option" if self.focusable(el, tag) || dom.is_disabled(el).unwrap_or(false) => aria_attr(dom, el, "aria-label")
                .or_else(|| attr(dom, el, "label"))
                .map(normalize)
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| normalize(&text_of(dom, el))),
            "group" if tag == Some("optgroup") && aria_attr(dom, el, "aria-label").is_none() => {
                attr(dom, el, "label")
                    .or_else(|| attr(dom, el, "title"))
                    .map(normalize)
                    .unwrap_or_default()
            }
            // Chromium names rows from aria-label/labelledby or title (not cell text).
            "row"
                if aria_attr(dom, el, "aria-label").is_none()
                    && !has_aria_labelledby(dom, el) =>
            {
                attr(dom, el, "title").map(normalize).unwrap_or_default()
            }
            _ => ax_name_with_owns(
                dom,
                self.layout,
                self.doc,
                el,
                &self.pseudo_content,
                &self.aria_owns,
                &self.name_visited,
                true,
            ),
        };
        let input_type = (tag == Some("input")).then(|| dom.input_type(el).unwrap_or(InputType::Text));
        let text_field =
            tag == Some("textarea") || input_type.is_some_and(|t| t.is_textual() || matches!(t, InputType::Number));
        // Description: aria-describedby, aria-description, else an unused title.
        let described: Vec<NodeId> = id_refs(dom, self.doc, el, "aria-describedby").unwrap_or_default();
        let description = if !described.is_empty() {
            Some(normalize(&described.iter().map(|d| text_of(dom, *d)).collect::<Vec<_>>().join(" ")))
        } else if let Some(d) = attr(dom, el, "aria-description") {
            Some(normalize(d))
        } else {
            attr(dom, el, "title").map(normalize).filter(|t| *t != n.name)
        };
        n.description = description.filter(|d| !d.is_empty());

        // Value.
        n.value = if text_field {
            let v = dom.value(el).unwrap_or_default();
            let v = if input_type == Some(InputType::Password) { "•".repeat(v.chars().count()) } else { v };
            (!v.is_empty()).then_some(AxVal::Str(v))
        } else if tag == Some("select") && role == "combobox" {
            let selected = dom.selected_options(el).unwrap_or_default();
            let option = selected
                .first()
                .copied()
                .or_else(|| dom.descendants(el).into_iter().flatten().find(|o| local(dom, *o) == Some("option")));
            option.map(|o| AxVal::Str(normalize(&text_of(dom, o))))
        } else if matches!(role, "slider" | "progressbar" | "meter" | "spinbutton" | "scrollbar") {
            num_attr(dom, el, "aria-valuenow")
                .or_else(|| match tag {
                    Some("input") => dom.value(el).ok().and_then(|v| v.trim().parse::<f64>().ok()),
                    Some("progress" | "meter") => num_attr(dom, el, "value"),
                    _ => None,
                })
                .map(AxVal::Num)
        } else if attr(dom, el, "contenteditable").is_some_and(|v| !v.eq_ignore_ascii_case("false")) {
            let v = text_of(dom, el);
            (!v.is_empty()).then_some(AxVal::Str(v))
        } else {
            None
        };

        let props = &mut n.props;
        // Live regions.
        let live_default = match role {
            "status" | "log" => Some("polite"),
            "alert" => Some("assertive"),
            "marquee" | "timer" => Some("off"),
            _ => None,
        };
        if let Some(live) = attr(dom, el, "aria-live").or(live_default) {
            props.push(("live", token(live)));
            let atomic = attr(dom, el, "aria-atomic")
                .map(|v| v.trim().eq_ignore_ascii_case("true"))
                .unwrap_or(matches!(role, "status" | "alert"));
            props.push(("atomic", boolean(atomic)));
            let relevant = attr(dom, el, "aria-relevant").unwrap_or("additions text");
            props.push(("relevant", Prop::Plain(AxVal::TokenList(relevant.to_owned()))));
        }
        let disabled = dom.is_disabled(el).unwrap_or(false);
        if disabled || aria_true(dom, el, "aria-disabled") {
            props.push(("disabled", boolean(true)));
        }
        let form_control = matches!(tag, Some("input" | "button" | "select" | "textarea" | "output" | "fieldset"));
        if let Some(invalid) = attr(dom, el, "aria-invalid") {
            let trimmed = invalid.trim();
            let v = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("false") {
                "false"
            } else if trimmed.eq_ignore_ascii_case("grammar") {
                "grammar"
            } else if trimmed.eq_ignore_ascii_case("spelling") {
                "spelling"
            } else {
                "true"
            };
            props.push(("invalid", token_static(v)));
        } else if form_control {
            props.push(("invalid", token_static("false")));
        }
        if self.focusable(el, tag) && !matches!(tag, Some("iframe" | "frame")) {
            props.push(("focusable", boolean_or_undefined(true)));
        }
        if self.focused == Some(el) {
            props.push(("focused", boolean_or_undefined(true)));
        }
        let readonly = attr(dom, el, "readonly").is_some() || aria_true(dom, el, "aria-readonly");
        if text_field {
            props.push(("editable", token_static("plaintext")));
        } else if let Some(e) = ctx.editable {
            props.push(("editable", token_static(e)));
        } else if let Some(e) = attr(dom, el, "contenteditable").filter(|v| !v.eq_ignore_ascii_case("false")) {
            props.push((
                "editable",
                token_static(if e.eq_ignore_ascii_case("plaintext-only") { "plaintext" } else { "richtext" }),
            ));
        }
        if (text_field && !readonly || input_type == Some(InputType::Range)) && !disabled {
            props.push(("settable", boolean_or_undefined(true)));
        }
        let select_combobox = tag == Some("select") && role == "combobox";
        if let Some(raw) = attr(dom, el, "aria-haspopup") {
            let trimmed = raw.trim();
            if !trimmed.eq_ignore_ascii_case("false") {
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("true") || trimmed.eq_ignore_ascii_case("menu") {
                    props.push(("hasPopup", token_static("menu")));
                } else if trimmed.eq_ignore_ascii_case("listbox") {
                    props.push(("hasPopup", token_static("listbox")));
                } else if trimmed.eq_ignore_ascii_case("tree") {
                    props.push(("hasPopup", token_static("tree")));
                } else if trimmed.eq_ignore_ascii_case("grid") {
                    props.push(("hasPopup", token_static("grid")));
                } else if trimmed.eq_ignore_ascii_case("dialog") {
                    props.push(("hasPopup", token_static("dialog")));
                } else {
                    props.push(("hasPopup", token(&trimmed.to_ascii_lowercase())));
                }
            }
        } else if select_combobox {
            props.push(("hasPopup", token_static("menu")));
        } else if role == "combobox" {
            props.push(("hasPopup", token_static("listbox")));
        }
        let level = match (role, tag) {
            ("heading", _) => Some(num_attr(dom, el, "aria-level").map(|l| l as i64).unwrap_or_else(|| match tag {
                Some(h) if h.len() == 2 && h.starts_with('h') => h[1..].parse().unwrap_or(2),
                _ => 2,
            })),
            ("listitem", _) => {
                Some(num_attr(dom, el, "aria-level").map(|l| l as i64).unwrap_or(ctx.lists.max(1) as i64))
            }
            ("treeitem" | "row", _) => num_attr(dom, el, "aria-level").map(|l| l as i64),
            _ => None,
        };
        if let Some(level) = level {
            props.push(("level", Prop::Plain(AxVal::Int(level))));
        }
        if matches!(role, "listbox" | "tablist" | "grid" | "tree" | "treegrid") {
            let multi = aria_true(dom, el, "aria-multiselectable")
                || tag == Some("select") && attr(dom, el, "multiple").is_some();
            props.push(("multiselectable", boolean(multi)));
        }
        let orientation = if let Some(o) = attr(dom, el, "aria-orientation") {
            let trimmed = o.trim();
            if trimmed.eq_ignore_ascii_case("horizontal") {
                Some("horizontal")
            } else if trimmed.eq_ignore_ascii_case("vertical") {
                Some("vertical")
            } else {
                None
            }
        } else {
            match role {
                "tablist" | "menubar" | "toolbar" | "separator" | "slider" => Some("horizontal"),
                "menu" | "listbox" | "tree" | "scrollbar" => Some("vertical"),
                _ => None,
            }
        };
        if let Some(o) = orientation {
            props.push(("orientation", token_static(o)));
        }
        if role == "textbox" {
            let multiline = tag == Some("textarea") || tag != Some("input") && aria_true(dom, el, "aria-multiline");
            props.push(("multiline", boolean(multiline)));
            props.push(("readonly", boolean(readonly)));
        }
        if matches!(role, "columnheader" | "rowheader") {
            props.push(("readonly", boolean(readonly)));
        }
        if matches!(role, "textbox" | "spinbutton" | "listbox" | "columnheader" | "rowheader")
            || role == "combobox" && !select_combobox
        {
            let required = attr(dom, el, "required").is_some() || aria_true(dom, el, "aria-required");
            props.push(("required", boolean(required)));
        }
        if matches!(role, "slider" | "progressbar" | "meter" | "spinbutton" | "scrollbar") {
            let (min, max) = match (tag, input_type) {
                (Some("input"), Some(InputType::Range)) => {
                    (num_attr(dom, el, "min").unwrap_or(0.0), num_attr(dom, el, "max").unwrap_or(100.0))
                }
                (Some("progress"), _) => (0.0, num_attr(dom, el, "max").filter(|m| *m > 0.0).unwrap_or(1.0)),
                (Some("meter"), _) => {
                    (num_attr(dom, el, "min").unwrap_or(0.0), num_attr(dom, el, "max").unwrap_or(1.0))
                }
                (Some("input"), _) => {
                    (num_attr(dom, el, "min").unwrap_or(0.0), num_attr(dom, el, "max").unwrap_or(0.0))
                }
                _ => (
                    num_attr(dom, el, "aria-valuemin").unwrap_or(0.0),
                    num_attr(dom, el, "aria-valuemax").unwrap_or(if role == "spinbutton" { 0.0 } else { 100.0 }),
                ),
            };
            props.push(("valuemin", number(min)));
            props.push(("valuemax", number(max)));
            let text = attr(dom, el, "aria-valuetext").map(str::to_owned).unwrap_or_else(|| {
                if input_type == Some(InputType::Range) {
                    dom.value(el).unwrap_or_default()
                } else {
                    String::new()
                }
            });
            props.push(("valuetext", Prop::Plain(AxVal::Str(text))));
        }
        if matches!(role, "checkbox" | "radio" | "switch" | "menuitemcheckbox" | "menuitemradio") {
            let is_menu_checkable = matches!(
                dom.element(el).ok().filter(|e| e.is_html()).map(|e| &*e.name.local),
                Some("menuitemcheckbox" | "menuitemradio")
            );
            let checked = if matches!(input_type, Some(InputType::Checkbox | InputType::Radio)) || is_menu_checkable {
                if dom.checked(el).unwrap_or(false) {
                    "true"
                } else {
                    "false"
                }
            } else {
                match attr(dom, el, "aria-checked").map(str::trim) {
                    Some(v) if v.eq_ignore_ascii_case("true") => "true",
                    Some(v) if v.eq_ignore_ascii_case("mixed") => "mixed",
                    _ => "false",
                }
            };
            props.push(("checked", tristate(checked)));
        }
        let expanded = match attr(dom, el, "aria-expanded").map(str::trim) {
            Some(v) if v.eq_ignore_ascii_case("true") => Some(true),
            Some(v) if v.eq_ignore_ascii_case("false") => Some(false),
            _ if select_combobox => Some(false),
            _ if role == "DisclosureTriangle" => {
                Some(dom.parent_element(el).ok().flatten().is_some_and(|d| attr(dom, d, "open").is_some()))
            }
            _ => None,
        };
        if let Some(e) = expanded {
            props.push(("expanded", boolean_or_undefined(e)));
        }
        if matches!(role, "dialog" | "alertdialog") {
            props.push(("modal", boolean(aria_true(dom, el, "aria-modal"))));
        }
        if let Some(p) = attr(dom, el, "aria-pressed").map(str::trim) {
            let tri = if p.eq_ignore_ascii_case("true") {
                Some("true")
            } else if p.eq_ignore_ascii_case("false") {
                Some("false")
            } else if p.eq_ignore_ascii_case("mixed") {
                Some("mixed")
            } else {
                None
            };
            if let Some(tri) = tri {
                props.push(("pressed", tristate(tri)));
            }
        }
        if tag == Some("option") && role == "option" && self.focusable(el, tag) {
            props.push((
                "selected",
                boolean_or_undefined(dom.option_selected_cached_id(el, &mut self.option_selected.borrow_mut())),
            ));
        } else if let Some(s) = attr(dom, el, "aria-selected").map(str::trim) {
            if s.eq_ignore_ascii_case("true") {
                props.push(("selected", boolean_or_undefined(true)));
            } else if s.eq_ignore_ascii_case("false") {
                props.push(("selected", boolean_or_undefined(false)));
            }
        }
        if !described.is_empty() {
            let value = attr(dom, el, "aria-describedby").unwrap_or_default().to_owned();
            props.push(("describedby", Prop::IdRefs(value, described.iter().map(|d| (*d, String::new())).collect())));
        }
        if let Some(refs) = id_refs(dom, self.doc, el, "aria-labelledby").filter(|r| !r.is_empty()) {
            let value = attr(dom, el, "aria-labelledby").unwrap_or_default().to_owned();
            props.push(("labelledby", Prop::IdRefs(value, refs.iter().map(|r| (*r, String::new())).collect())));
        } else {
            let mut native = labels(dom, self.doc, el);
            let caption = match tag {
                Some("fieldset") => Some("legend"),
                Some("table") => Some("caption"),
                _ => None,
            };
            if let Some(caption) = caption {
                native.extend(dom.children(el).into_iter().flatten().find(|c| local(dom, *c) == Some(caption)));
            }
            if !native.is_empty() {
                let related = native.into_iter().map(|l| (l, normalize(&text_of(dom, l)))).collect();
                props.push(("labelledby", Prop::Nodes(related)));
            }
        }
        let url = match (role, tag) {
            ("link", Some("a" | "area")) => attr(dom, el, "href").and_then(|h| resolve(dom, el, h)),
            ("image", Some("img")) => attr(dom, el, "src").and_then(|s| resolve(dom, el, s)),
            _ => None,
        };
        if let Some(url) = url {
            props.push(("url", Prop::Plain(AxVal::Str(url))));
        }
    }
}

/// A document's nodes, its flattened elements (when tracked), its frame id,
/// and cached state for deferred `describe()` calls.
struct BuiltTree {
    nodes: Vec<AxNode>,
    flattened: Option<HashMap<NodeId, usize>>,
    frame: Option<String>,
    focused: Option<NodeId>,
    pseudo_content: super::driver::PseudoContent,
    aria_owns: AriaOwnsCache,
}

fn describe_pending(
    dom: &Dom,
    layout: &Layout,
    doc: NodeId,
    built: &mut BuiltTree,
    indices: &[usize],
) {
    let b = Builder {
        dom,
        layout,
        doc,
        focused: built.focused,
        nodes: Vec::new(),
        flattened: None,
        stack: Vec::new(),
        over_budget: false,
        pseudo_content: std::mem::take(&mut built.pseudo_content),
        aria_owns: std::mem::take(&mut built.aria_owns),
        name_visited: Default::default(),
        option_selected: Default::default(),
        describe_mode: DescribeMode::All,
        only_path: None,
        kids_scratch: Vec::new(),
    };
    for &i in indices {
        if let Some(ctx) = built.nodes[i].pending_ctx.take() {
            let tag = local(dom, built.nodes[i].node);
            b.describe(&mut built.nodes[i], tag, ctx);
        }
    }
    built.pseudo_content = b.pseudo_content;
    built.aria_owns = b.aria_owns;
}

/// Serialization of built nodes with backend ids.
struct Out<'h> {
    dom_nodes: &'h mut super::dom::BackendNodes,
    next_backend_node: &'h mut u64,
    page: Rc<PageDom>,
    /// The page's backend id table is full: stop asking (each failed
    /// `identify` sweeps the table).
    exhausted: bool,
}

/// The AX node id: the DOM node's slot and generation, stable while the
/// node lives and needing no table. Serializes directly as a JSON string
/// without per-node heap `String` allocation.
#[derive(Clone, Copy)]
struct AxId(u64);

impl Serialize for AxId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut buf = [0u8; 20];
        let mut n = self.0;
        let mut i = buf.len();
        if n == 0 {
            i -= 1;
            buf[i] = b'0';
        } else {
            while n > 0 {
                i -= 1;
                buf[i] = b'0' + (n % 10) as u8;
                n /= 10;
            }
        }
        // SAFETY: `buf[i..]` contains only ASCII digits `b'0'..=b'9'`.
        let text = unsafe { std::str::from_utf8_unchecked(&buf[i..]) };
        s.serialize_str(text)
    }
}

#[inline]
fn ax_id(node: NodeId) -> AxId {
    AxId((u64::from(node.generation()) << 32) | u64::from(node.index()))
}

#[derive(Serialize)]
struct AxRelatedNodeOut {
    #[serde(rename = "backendDOMNodeId", skip_serializing_if = "Option::is_none")]
    backend_dom_node_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AxTypedStr<'a> {
    #[serde(rename = "type")]
    ty: &'static str,
    value: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AxIgnoredReasonOut {
    name: &'static str,
    value: AxIgnoredValueOut,
}

#[derive(Serialize)]
#[serde(untagged)]
enum AxIgnoredValueOut {
    Bool {
        #[serde(rename = "type")]
        ty: &'static str,
        value: bool,
    },
    IdRef {
        #[serde(rename = "type")]
        ty: &'static str,
        #[serde(rename = "relatedNodes")]
        related_nodes: [AxRelatedNodeOut; 1],
    },
}

#[derive(Serialize)]
#[serde(untagged)]
enum AxPropValueOut<'a> {
    Plain(&'a AxVal),
    NodeList {
        #[serde(rename = "type")]
        ty: &'static str,
        #[serde(rename = "relatedNodes")]
        related_nodes: Vec<AxRelatedNodeOut>,
    },
    IdRefList {
        #[serde(rename = "type")]
        ty: &'static str,
        value: &'a str,
        #[serde(rename = "relatedNodes")]
        related_nodes: Vec<AxRelatedNodeOut>,
    },
}

#[derive(Serialize)]
struct AxPropOut<'a> {
    name: &'static str,
    value: AxPropValueOut<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AxNodeOut<'a> {
    node_id: AxId,
    ignored: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    ignored_reasons: Option<[AxIgnoredReasonOut; 1]>,
    role: AxTypedStr<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<AxTypedStr<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<AxTypedStr<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<&'a AxVal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    properties: Option<Vec<AxPropOut<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_id: Option<AxId>,
    child_ids: Vec<AxId>,
    #[serde(rename = "backendDOMNodeId", skip_serializing_if = "Option::is_none")]
    backend_dom_node_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frame_id: Option<&'a str>,
}

#[derive(Serialize)]
struct AxTreeResult<'a> {
    nodes: Vec<AxNodeOut<'a>>,
}

impl<'h> Out<'h> {
    fn new(host: &'h mut EngineHost, key: crate::target::PageKey, page: Rc<PageDom>) -> CdpResult<Self> {
        let state = host.pages.get_mut(&key).ok_or_else(|| CdpError::server("page is gone"))?;
        Ok(Out {
            dom_nodes: &mut state.dom_nodes,
            next_backend_node: &mut host.next_backend_node,
            page,
            exhausted: false,
        })
    }

    /// The DOM domain's backend node id, or `None` once the page's backend id
    /// budget is spent (the node is then reported without one).
    #[inline]
    fn backend(&mut self, node: NodeId) -> CdpResult<Option<u64>> {
        if self.exhausted {
            return Ok(None);
        }
        match self.dom_nodes.identify(&self.page, node, self.next_backend_node) {
            Ok(id) => Ok(Some(id)),
            Err(_) => {
                self.exhausted = true;
                Ok(None)
            }
        }
    }

    fn related_node(&mut self, node: NodeId) -> CdpResult<AxRelatedNodeOut> {
        Ok(AxRelatedNodeOut { backend_dom_node_id: self.backend(node)?, idref: None, text: None })
    }

    fn related(&mut self, nodes: &[(NodeId, String)], idrefs: bool) -> CdpResult<Vec<AxRelatedNodeOut>> {
        let dom = self.page.dom.clone();
        nodes
            .iter()
            .map(|(n, text)| {
                let backend_dom_node_id = self.backend(*n)?;
                let (idref, text) = if idrefs {
                    (Some(attr(&dom.borrow(), *n, "id").unwrap_or_default().to_owned()), None)
                } else {
                    (None, Some(text.clone()))
                };
                Ok(AxRelatedNodeOut { backend_dom_node_id, idref, text })
            })
            .collect()
    }

    /// One node. `query` reports ignored nodes with their role and name, as
    /// Chromium's `queryAXTree` does; the tree commands report them as `none`.
    fn node<'a>(&mut self, tree: &'a [AxNode], idx: usize, frame: Option<&'a str>, query: bool) -> CdpResult<AxNodeOut<'a>> {
        let n = &tree[idx];
        let backend_dom_node_id = self.backend(n.node)?;
        let ignored_reasons = match n.ignored {
            Some(why) => {
                let reason = match why {
                    Ignored::Uninteresting => AxIgnoredReasonOut {
                        name: "uninteresting",
                        value: AxIgnoredValueOut::Bool { ty: "boolean", value: true },
                    },
                    Ignored::Presentational => AxIgnoredReasonOut {
                        name: "presentationalRole",
                        value: AxIgnoredValueOut::Bool { ty: "boolean", value: true },
                    },
                    Ignored::AriaHiddenElement => AxIgnoredReasonOut {
                        name: "ariaHiddenElement",
                        value: AxIgnoredValueOut::Bool { ty: "boolean", value: true },
                    },
                    Ignored::NotRendered => AxIgnoredReasonOut {
                        name: "notRendered",
                        value: AxIgnoredValueOut::Bool { ty: "boolean", value: true },
                    },
                    Ignored::AriaHiddenSubtree(root) => AxIgnoredReasonOut {
                        name: "ariaHiddenSubtree",
                        value: AxIgnoredValueOut::IdRef { ty: "idref", related_nodes: [self.related_node(root)?] },
                    },
                    Ignored::LabelFor(control) => AxIgnoredReasonOut {
                        name: "labelFor",
                        value: AxIgnoredValueOut::IdRef { ty: "idref", related_nodes: [self.related_node(control)?] },
                    },
                };
                Some([reason])
            }
            None => None,
        };
        let show = n.ignored.is_none() || query;
        let (ty, role_val) =
            if show { (if n.internal { "internalRole" } else { "role" }, n.role()) } else { ("role", "none") };
        let properties = if n.ignored.is_none() {
            let mut props = Vec::with_capacity(n.props.len());
            for (name, prop) in &n.props {
                let value = match prop {
                    Prop::Plain(value) => AxPropValueOut::Plain(value),
                    Prop::Nodes(nodes) => AxPropValueOut::NodeList {
                        ty: "nodeList",
                        related_nodes: self.related(nodes, false)?,
                    },
                    Prop::IdRefs(attr, nodes) => AxPropValueOut::IdRefList {
                        ty: "idrefList",
                        value: attr,
                        related_nodes: self.related(nodes, true)?,
                    },
                };
                props.push(AxPropOut { name, value });
            }
            Some(props)
        } else {
            None
        };
        let mut child_ids = Vec::with_capacity(n.children.len());
        for c in &n.children {
            child_ids.push(ax_id(tree[*c].node));
        }
        Ok(AxNodeOut {
            node_id: ax_id(n.node),
            ignored: n.ignored.is_some(),
            ignored_reasons,
            role: AxTypedStr { ty, value: role_val },
            name: show.then(|| AxTypedStr { ty: "computedString", value: &n.name }),
            description: if n.ignored.is_none() {
                n.description.as_deref().map(|d| AxTypedStr { ty: "computedString", value: d })
            } else {
                None
            },
            value: if n.ignored.is_none() { n.value.as_ref() } else { None },
            properties,
            parent_id: n.parent.map(|p| ax_id(tree[p].node)),
            child_ids,
            backend_dom_node_id,
            frame_id: frame.filter(|_| n.parent.is_none()),
        })
    }
}

/// Chromium's `getFullAXTree` order and depth: breadth-first over unignored
/// nodes, each expanded node adding its children and, through ignored
/// children, theirs. The root is always expanded; another unignored node at
/// unignored depth `d` (root = 1) only while `d < depth`.
fn walk_to_depth(tree: &[AxNode], depth: Option<u32>) -> Vec<usize> {
    let mut out = vec![0];
    let mut queue = std::collections::VecDeque::from([(0usize, 1u32)]);
    while let Some((idx, d)) = queue.pop_front() {
        let mut stack: Vec<usize> = tree[idx].children.iter().rev().copied().collect();
        while let Some(c) = stack.pop() {
            out.push(c);
            if tree[c].ignored.is_some() {
                stack.extend(tree[c].children.iter().rev().copied());
            } else if depth.is_none_or(|max| d < max) {
                queue.push_back((c, d + 1));
            }
        }
    }
    out
}

impl EngineHost {
    pub(super) fn accessibility_domain(&mut self, action: &str, cmd: &PageCommand<'_, '_>) -> CdpResult<Option<Value>> {
        match action {
            "enable" | "disable" => Ok(Some(json!({}))),
            "getFullAXTree" => self.full_ax_tree(cmd).map(|()| None),
            "getPartialAXTree" => self.partial_ax_tree(cmd).map(|()| None),
            "queryAXTree" => self.query_ax_tree(cmd).map(|()| None),
            _ => Err(CdpError::unsupported(&cmd.command.method)),
        }
    }

    /// The tree of one document, plus its frame id.
    fn build_ax(
        &self,
        cmd: &PageCommand<'_, '_>,
        page: &Rc<PageDom>,
        track: bool,
        describe_mode: DescribeMode,
        only_target: Option<NodeId>,
    ) -> CdpResult<BuiltTree> {
        let (frame_id, frame_url) = self
            .with_frame_of_document(cmd.page, page, |f| (f.id.0.clone(), f.url.clone()))
            .ok_or_else(|| CdpError::server("Could not find node with given id"))?;
        let title = page.document_title();
        let dom = page.dom.borrow();
        let layout = page.layout();
        layout.sync_before_rect_query(&dom);
        let only_path = only_target.and_then(|t| {
            let mut path = Vec::new();
            let mut cur = Some(t);
            while let Some(c) = cur {
                path.push(c);
                if c == page.document() {
                    path.reverse();
                    return Some(path);
                }
                cur = dom.parent(c).ok().flatten();
            }
            None
        });
        let mut b = Builder::new(&dom, &layout, page.document(), track, describe_mode, only_path);
        b.build(title, Some(frame_url).filter(|u| !u.is_empty()));
        if b.over_budget {
            return Err(CdpError::server("Accessibility tree exceeds node budget"));
        }
        Ok(BuiltTree {
            nodes: b.nodes,
            flattened: b.flattened,
            frame: Some(frame_id),
            focused: b.focused,
            pseudo_content: b.pseudo_content,
            aria_owns: b.aria_owns,
        })
    }

    fn full_ax_tree(&mut self, cmd: &PageCommand<'_, '_>) -> CdpResult<()> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct P {
            depth: Option<i64>,
            frame_id: Option<String>,
        }
        let p: P = cmd.command.params()?;
        let pid = self.pages.get(&cmd.page).ok_or_else(|| CdpError::server("page is gone"))?.id;
        let frame = match &p.frame_id {
            Some(id) => self.thread.browser.frame(pid, &pyro_browser::FrameId(id.clone())),
            None => self.thread.browser.page(pid).map(|p| p.main_frame.clone()),
        }
        .ok_or_else(|| CdpError::invalid_params("Frame with the given frameId is not found."))?;
        let page = frame.page_dom.ok_or_else(|| CdpError::invalid_params("No document for given frame found"))?;
        let built = self.build_ax(cmd, &page, false, DescribeMode::All, None)?;
        let order = walk_to_depth(&built.nodes, p.depth.map(|d| d.clamp(0, u32::MAX as i64) as u32));
        let nodes = {
            let mut out = Out::new(self, cmd.page, page)?;
            order
                .into_iter()
                .map(|i| out.node(&built.nodes, i, built.frame.as_deref(), false))
                .collect::<CdpResult<Vec<_>>>()?
        };
        self.collector.push(Queued::Frame(msg::result_frame(
            cmd.command.id,
            &AxTreeResult { nodes },
            Some(cmd.session_id),
        )));
        Ok(())
    }

    /// The tree node for a DOM node: its own, or (for a node that is not in
    /// the tree) a synthesized ignored one under the nearest included
    /// ancestor.
    fn ax_target(
        &self,
        page: &Rc<PageDom>,
        tree: &mut Vec<AxNode>,
        flattened: &HashMap<NodeId, usize>,
        node: NodeId,
    ) -> usize {
        if let Some(i) = tree.iter().position(|n| n.node == node) {
            return i;
        }
        let dom = page.dom.borrow();
        let rendered =
            flattened.contains_key(&node) && !page.layout().style().is_hidden(&dom, node, Default::default());
        let mut cur = dom.parent(node).ok().flatten();
        let parent = loop {
            let Some(c) = cur else { break 0 };
            if let Some(i) = tree.iter().position(|n| n.node == c) {
                break i;
            }
            cur = dom.parent(c).ok().flatten();
        };
        let mut n = blank(node, "none");
        let tag = local(&dom, node);
        let allow_unrendered = matches!(tag, Some("dialog" | "audio" | "rp"))
            && attr(&dom, node, "hidden").is_none()
            && !aria_true(&dom, node, "aria-hidden")
            && attr(&dom, node, "inert").is_none();
        n.parent = Some(parent);
        if allow_unrendered {
            n.role = match role_of_str(&dom, node) {
                Some("img") => "image",
                Some(r) => r,
                None if tag == Some("dialog") => "dialog",
                None => "generic",
            };
            let doc = dom.root_node(node, true).unwrap_or(node);
            if let Some(refs) = id_refs(&dom, doc, node, "aria-labelledby").filter(|r| !r.is_empty()) {
                let parts: Vec<String> = refs.iter().map(|r| text_of(&dom, *r)).collect();
                let joined = normalize(&parts.join(" "));
                if !joined.is_empty() {
                    n.name = joined;
                }
            }
            if n.name.is_empty() {
                if let Some(l) = aria_attr(&dom, node, "aria-label").filter(|s| !s.trim().is_empty()) {
                    n.name = normalize(l);
                } else if let Some(t) = attr(&dom, node, "title").filter(|s| !s.trim().is_empty()) {
                    n.name = normalize(t);
                }
            }
            n.ignored = None;
        } else {
            n.ignored = Some(if rendered { Ignored::Uninteresting } else { Ignored::NotRendered });
        }
        // Its content attaches to the parent: list what came from it.
        if rendered {
            n.children = tree[parent]
                .children
                .iter()
                .copied()
                .filter(|c| dom.contains(node, tree[*c].node).unwrap_or(false))
                .collect();
        }
        tree.push(n);
        tree.len() - 1
    }

    fn partial_ax_tree(&mut self, cmd: &PageCommand<'_, '_>) -> CdpResult<()> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct P<'a> {
            fetch_relatives: Option<bool>,
            node_id: Option<u64>,
            backend_node_id: Option<u64>,
            #[serde(borrow)]
            object_id: Option<Cow<'a, str>>,
        }
        let p: P<'_> = cmd.command.params_borrowed()?;
        let (page, node) = self.resolve_dom_node(
            cmd,
            &NodeParams { node_id: p.node_id, backend_node_id: p.backend_node_id, object_id: p.object_id },
        )?;
        let fetch_relatives = p.fetch_relatives.unwrap_or(true);
        let (describe_mode, only_target) = if fetch_relatives {
            (DescribeMode::Deferred, None)
        } else {
            (DescribeMode::Only(node), Some(node))
        };
        let mut built = self.build_ax(cmd, &page, true, describe_mode, only_target)?;
        let flattened = built.flattened.take().unwrap_or_default();
        let idx = self.ax_target(&page, &mut built.nodes, &flattened, node);
        let mut order = vec![idx];
        if fetch_relatives {
            let mut stack: Vec<usize> = built.nodes[idx].children.iter().rev().copied().collect();
            while let Some(c) = stack.pop() {
                order.push(c);
                if built.nodes[c].ignored.is_some() {
                    stack.extend(built.nodes[c].children.iter().rev().copied());
                }
            }
            let mut cur = built.nodes[idx].parent;
            while let Some(a) = cur {
                order.push(a);
                cur = built.nodes[a].parent;
            }
            let dom = page.dom.borrow();
            let layout = page.layout();
            describe_pending(&dom, &layout, page.document(), &mut built, &order);
        }
        let nodes = {
            let mut out = Out::new(self, cmd.page, page)?;
            order
                .into_iter()
                .map(|i| out.node(&built.nodes, i, built.frame.as_deref(), false))
                .collect::<CdpResult<Vec<_>>>()?
        };
        self.collector.push(Queued::Frame(msg::result_frame(
            cmd.command.id,
            &AxTreeResult { nodes },
            Some(cmd.session_id),
        )));
        Ok(())
    }

    fn query_ax_tree(&mut self, cmd: &PageCommand<'_, '_>) -> CdpResult<()> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct P<'a> {
            #[serde(borrow)]
            accessible_name: Option<Cow<'a, str>>,
            #[serde(borrow)]
            role: Option<Cow<'a, str>>,
            node_id: Option<u64>,
            backend_node_id: Option<u64>,
            #[serde(borrow)]
            object_id: Option<Cow<'a, str>>,
        }
        let p: P<'_> = cmd.command.params_borrowed()?;
        if p.node_id.is_none() && p.backend_node_id.is_none() && p.object_id.is_none() {
            return Err(CdpError::invalid_params("Either nodeId, backendNodeId or objectId must be specified"));
        }
        let (page, root) = self.resolve_dom_node(
            cmd,
            &NodeParams { node_id: p.node_id, backend_node_id: p.backend_node_id, object_id: p.object_id },
        )?;
        let mut built = self.build_ax(cmd, &page, false, DescribeMode::Deferred, None)?;
        let want_name = p.accessible_name.as_deref().map(normalize);
        let matches: Vec<usize> = {
            let dom = page.dom.borrow();
            let layout = page.layout();
            // Tree order is document order: a pre-order walk from the root.
            let scope_root = dom.root_node(root, false).unwrap_or_else(|_| page.document());
            let walk = dom.euler_walk(scope_root).ok();
            let root_entry = walk.as_ref().and_then(|w| w.entry(root));
            let mut candidates = Vec::with_capacity(built.nodes.len());
            let mut stack = vec![0usize];
            while let Some(i) = stack.pop() {
                let n = &built.nodes[i];
                let in_subtree = n.node == root
                    || match (&walk, root_entry) {
                        (Some(w), Some(re)) => match w.entry(n.node) {
                            Some(ne) => ne.enter >= re.enter && ne.exit <= re.exit,
                            None => dom.contains(root, n.node).unwrap_or(false),
                        },
                        _ => dom.contains(root, n.node).unwrap_or(false),
                    };
                if in_subtree && p.role.as_deref().is_none_or(|r| r == n.role()) {
                    candidates.push(i);
                }
                stack.extend(n.children.iter().rev().copied());
            }
            describe_pending(&dom, &layout, page.document(), &mut built, &candidates);
            candidates
                .into_iter()
                .filter(|&i| want_name.as_deref().is_none_or(|name| *name == normalize(&built.nodes[i].name)))
                .collect()
        };
        let nodes = {
            let mut out = Out::new(self, cmd.page, page)?;
            matches
                .into_iter()
                .map(|i| out.node(&built.nodes, i, built.frame.as_deref(), true))
                .collect::<CdpResult<Vec<_>>>()?
        };
        self.collector.push(Queued::Frame(msg::result_frame(
            cmd.command.id,
            &AxTreeResult { nodes },
            Some(cmd.session_id),
        )));
        Ok(())
    }
}
