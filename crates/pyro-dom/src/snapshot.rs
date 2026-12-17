//! Document serialization for rendering (screenshots): the current tree as
//! another engine can lay out and paint it without running script, either
//! as HTML ([`Dom::render_html`]) or as a keyed node list
//! ([`Dom::render_tree`]) that a renderer can diff against the previous one.
//!
//! Differences from `outerHTML`:
//! - form state is written into markup: an input's current value and
//!   checkedness, a textarea's value, each option's selectedness;
//! - `<style>` text and `<link rel=stylesheet>` URLs come from the caller
//!   (the style engine holds the live text, CSSOM edits included);
//! - a `<script>`, `<noscript>` (scripting is on) and `<template>` are written without their
//!   content (the elements stay, `display: none`, so they count for selectors and have a computed
//!   style); comments and processing instructions are left out, and so is an `<iframe>`'s `src`
//!   (a frame shows the document [`Dom::set_frame_documents`] gave it, which the
//!   renderer takes from the frame table, [`Dom::frame_table`], by the index the frame's
//!   [`FRAME_ATTRIBUTE`] names; else nothing); a page attribute that would collide with
//!   one the engine writes is left out ([`ENGINE_ATTRIBUTES`]); HTML markup leaves out event handler
//!   (`on*`) attributes, which keyed trees keep (`content: attr(onclick)`);
//! - the tree is the flat tree: a shadow host is serialized with its shadow
//!   tree in place of its children (marked with the [`STATE_NS`]
//!   `shadow-host` attribute), and each `<slot>` of a shadow tree with the
//!   light children assigned to it in place of its own (marked
//!   `assigned-slot`), else its fallback content. Its styles, `<style>`,
//!   `<link>` and adopted sheets, stay in the shadow tree, which the renderer
//!   scopes to it (CSS Scoping);
//! - an element whose directionality comes from its content (`dir=auto`, a
//!   `<bdi>`) carries it as a `dir=ltr` or `dir=rtl` token of the
//!   [`STATE_NS`] `state` attribute: the renderer derives the others' from
//!   their `dir` attribute and their parent in the DOM;
//! - one element can be marked with an attribute (the clip target).


/// pyro: the attributes the snapshot itself writes and the renderer reads (beyond the state
/// namespace and the [`ENGINE_ATTRIBUTE_PREFIX`] family). A page attribute whose serialised name
/// (`prefix:local`, ASCII case-insensitively, in any namespace) is one of these, or one this
/// element got from the engine, or starts with the prefix, is not written: page content can
/// never stand in for an engine attribute, in markup or a keyed tree (security review cycle 3).
pub const ENGINE_ATTRIBUTES: &[&str] = &["srcdoc", FRAME_ATTRIBUTE, SHEET_POLICY_ATTRIBUTE, SHEET_ATTRIBUTE];

/// pyro: the attribute a sheet link carries the key of its text in the snapshot's sheets in
/// ([`sheet_key`]): the renderer serves a sheet by its link, never by its URL.
pub const SHEET_ATTRIBUTE: &str = "data-pyro-sheet";



/// pyro: the attribute a sheet link carries its response's `Referrer-Policy` in
/// ([`Dom::set_sheet_policy`]): the renderer records it for that sheet object.
pub const SHEET_POLICY_ATTRIBUTE: &str = "data-pyro-sheet-referrer-policy";

/// pyro: the attributes a frame element (`iframe`, `frame`, `object`, `embed`) loads a document
/// from: never written from another namespace, where markup would make them its own.
pub const FRAME_SOURCE_ATTRIBUTES: &[&str] = &["src", "srcdoc", "data", "type"];

/// pyro: the prefix of the snapshot's own attribute family (`data-pyro-key`, scroll offsets,
/// frame URL and content height, the clip mark): page attributes with it are never written.
pub const ENGINE_ATTRIBUTE_PREFIX: &str = "data-pyro-";

/// pyro: raw text (a `<style>`'s sheet) as markup can hold it so that parsing it back gives the
/// same tree: an end tag of its element (`</style`, any case, which would end it early and let
/// the rest of the text become elements, frames included) is written `<\/style`, which CSS reads
/// the same inside strings and comments and as nothing valid elsewhere. Other raw-text and RCDATA
/// elements' text is written escaped (entities), which no markup can come out of.
pub fn raw_text_safe<'a>(text: &'a str, tag: &str) -> std::borrow::Cow<'a, str> {
    let lower = text.to_ascii_lowercase();
    let end = format!("</{tag}");
    if !lower.contains(&end) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    let mut at = 0;
    while let Some(found) = lower[at..].find(&end) {
        let i = at + found;
        out.push_str(&text[at..i]);
        out.push_str("<\\/");
        at = i + 2;
    }
    out.push_str(&text[at..]);
    std::borrow::Cow::Owned(out)
}

/// pyro: the attribute a frame element carries its frame document in: `"<nonce>:<index>:<version>"`,
/// the index naming the entry of the snapshot's frame table ([`Dom::frame_table`]: the
/// document's markup, URL, scroll position, client and its own frames), the version changing
/// with the entry's content. The document and its client never travel in markup.
pub const FRAME_ATTRIBUTE: &str = "data-pyro-frame";

/// pyro: whether a page attribute may be written next to `engine` (the names, lowercase, of the
/// attributes the engine gave the element). A page attribute keeps its namespace and name
/// (`xml:lang`, `xlink:href`, `xmlns:*`, any author namespace); one is left out only if the
/// renderer could read it as an engine attribute: its local name or its serialised qualified name
/// (`prefix:local`), ASCII case-insensitively, is in [`ENGINE_ATTRIBUTES`], starts with
/// [`ENGINE_ATTRIBUTE_PREFIX`], or is one the engine gave this element. (The renderer looks
/// attributes up by local name, whatever their namespace: a namespaced or prefixed `srcdoc` is
/// left out too.)
/// pyro (security review cycle 8): the page's own `data-pyro-*` attributes are written like any
/// other (CSS matches them in the renderer); the engine's travel under names carrying the
/// document's nonce ([`engine_name`]), which page content cannot know, so none collides.
#[inline]
fn ascii_ci_eq_pair(prefix: Option<&str>, local: &str, rhs: &str) -> bool {
    match prefix.filter(|p| !p.is_empty()) {
        Some(p) => {
            let need = p.len() + 1 + local.len();
            let bytes = rhs.as_bytes();
            bytes.len() == need
                && bytes[p.len()] == b':'
                && bytes[..p.len()].eq_ignore_ascii_case(p.as_bytes())
                && bytes[p.len() + 1..].eq_ignore_ascii_case(local.as_bytes())
        }
        None => local.eq_ignore_ascii_case(rhs),
    }
}

#[inline]
fn starts_with_nonce_prefix_ci(prefix: Option<&str>, local: &str, nonce: &str) -> bool {
    if nonce.is_empty() {
        return false;
    }
    let head = ENGINE_ATTRIBUTE_PREFIX.as_bytes();
    let nb = nonce.as_bytes();
    let need = head.len() + nb.len() + 1;
    let p = prefix.filter(|p| !p.is_empty());
    let mut matched = 0usize;
    let mut check_slice = |s: &[u8]| -> Option<bool> {
        for &b in s {
            let want = if matched < head.len() {
                head[matched]
            } else if matched < head.len() + nb.len() {
                nb[matched - head.len()]
            } else {
                b'-'
            };
            if !b.eq_ignore_ascii_case(&want) {
                return Some(false);
            }
            matched += 1;
            if matched == need {
                return Some(true);
            }
        }
        None
    };
    if let Some(p) = p {
        if let Some(done) = check_slice(p.as_bytes()) {
            return done;
        }
        if let Some(done) = check_slice(b":") {
            return done;
        }
    }
    check_slice(local.as_bytes()).unwrap_or(false)
}

#[inline]
fn qual_matches_engine_attr(page: &QualName, eng: &QualName) -> bool {
    let p_prefix = page.prefix.as_ref().map(|p| &**p).filter(|p| !p.is_empty());
    let e_prefix = eng.prefix.as_ref().map(|p| &**p).filter(|p| !p.is_empty());
    let same_serialised = match (p_prefix, e_prefix) {
        (Some(pp), Some(ep)) => pp.eq_ignore_ascii_case(ep) && page.local.eq_ignore_ascii_case(&eng.local),
        (None, None) => page.local.eq_ignore_ascii_case(&eng.local),
        _ => false,
    };
    if same_serialised {
        return true;
    }
    // Original `reserved(&local)` also rejects when `page.local` equals `eng`'s serialised name.
    p_prefix.is_some() && ascii_ci_eq_pair(e_prefix, &eng.local, &page.local)
}

fn page_attribute_allowed_slice(
    name: &QualName,
    engine_attrs: &[RAttr<'_>],
    own_state_atom: &markup5ever::Namespace,
    mark_name: Option<&str>,
    nonce: &str,
) -> bool {
    if engine_attrs.is_empty()
        && mark_name.is_none()
        && name.prefix.as_ref().is_none_or(|p| p.is_empty())
        && !str::eq_ignore_ascii_case(&name.local, "srcdoc")
        && (nonce.is_empty()
            || name.local.len() < ENGINE_ATTRIBUTE_PREFIX.len()
            || !name.local.as_bytes()[..ENGINE_ATTRIBUTE_PREFIX.len()]
                .eq_ignore_ascii_case(ENGINE_ATTRIBUTE_PREFIX.as_bytes()))
    {
        return true;
    }
    let p = name.prefix.as_ref().map(|p| &**p);
    if str::eq_ignore_ascii_case(&name.local, "srcdoc") || ascii_ci_eq_pair(p, &name.local, "srcdoc") {
        return false;
    }
    if starts_with_nonce_prefix_ci(None, &name.local, nonce)
        || (p.is_some_and(|s| !s.is_empty()) && starts_with_nonce_prefix_ci(p, &name.local, nonce))
    {
        return false;
    }
    if let Some(mark) = mark_name {
        if str::eq_ignore_ascii_case(&name.local, mark) || ascii_ci_eq_pair(p, &name.local, mark) {
            return false;
        }
    }
    !engine_attrs
        .iter()
        .any(|ea| *ea.name.ns != *own_state_atom && qual_matches_engine_attr(name, &ea.name))
}

/// pyro: the name an engine attribute (`canonical`, of the [`ENGINE_ATTRIBUTE_PREFIX`] family:
/// `data-pyro-sheet`, `data-pyro-frame`, ...) is written under in a document serialised with
/// `nonce`: `data-pyro-<nonce>-<field>`. Only the renderer, given the nonce, reads it as the
/// engine's (blitz-dom `engine_field`); page content can neither write nor match it (CSS has no
/// attribute-name wildcards), and the page's own `data-pyro-*` attributes stay its own. Without a
/// nonce (markup written by hand), the canonical name.
/// pyro: the namespace the engine's state attributes ([`STATE_NS`]: pseudo-class state, the top
/// layer, shadow and slot markers) travel in, in a keyed tree serialised with `nonce`:
/// `urn:x-pyro:state:<nonce>`. Only the renderer, given the nonce, takes them as state (blitz-dom
/// `engine_state`, into its engine store); a page attribute in any namespace, [`STATE_NS`] itself
/// included, is the page's own. Without a nonce, [`STATE_NS`].
pub fn state_ns(nonce: &str) -> String {
    if nonce.is_empty() {
        STATE_NS.to_owned()
    } else {
        format!("{STATE_NS}:{nonce}")
    }
}

/// pyro: [`engine_name`] for the attribute name of an engine attribute.
pub fn engine_name(nonce: &str, canonical: &str) -> String {
    match canonical.strip_prefix(ENGINE_ATTRIBUTE_PREFIX) {
        Some(field) if !nonce.is_empty() => format!("{ENGINE_ATTRIBUTE_PREFIX}{nonce}-{field}"),
        _ => canonical.to_owned(),
    }
}

use std::borrow::Cow;

use markup5ever::{ns, QualName};

use crate::dom::{Change, Dom};
use crate::error::DomResult;
use crate::forms::InputType;
use crate::node::{NodeId, NodeKind, NIL};
use crate::serialize::{escape, is_void};

/// Namespace of the `state` attribute render trees carry on form controls
/// (see `Dom::render_states`): page CSS cannot match it (`[state]` matches
/// the null namespace only), the renderer maps it to pseudo-classes.
pub const STATE_NS: &str = "urn:x-pyro:state";

/// Name ([`STATE_NS`]) of the attribute a shadow host carries in render
/// trees: its render children are its shadow tree's.
pub const SHADOW_HOST_ATTR: &str = "shadow-host";
/// Name ([`STATE_NS`]) of the attribute a slot of a shadow tree carries in
/// render trees when nodes are assigned to it: its render children are those
/// (light children of its host), not its own.
pub const ASSIGNED_SLOT_ATTR: &str = "assigned-slot";
/// Name ([`STATE_NS`]) of the attribute a light child element of a shadow host carries in render
/// trees: its zero-based DOM index and total element siblings, separated by '/'. Its render parent is its
/// slot, so this is how the renderer finds its light-tree siblings (sibling combinators match in
/// the node tree, not the flat tree).
pub const LIGHT_INDEX_ATTR: &str = "light-index";
/// Name ([`STATE_NS`]) of the attribute an `<svg>` panned or zoomed by script carries in render
/// trees (`currentTranslate`, `currentScale`): `tx ty scale`.
pub const SVG_PAN_ATTR: &str = "svg-pan";
/// pyro: name ([`STATE_NS`]) of the attribute an `<img>` carries in render trees when its load never
/// delays `load` (`Dom::image_lazy`); blitz-dom's `referenced_images_with` reads it.
pub const LAZY_IMAGE_ATTR: &str = "lazy-image";
/// pyro: name ([`STATE_NS`]) of the attribute that marks the slot a `<details>` element's content
/// renders in (the render tree gives a `<details>` the user-agent shadow tree Chromium gives it: a
/// slot for its first `<summary>`, then this one for the rest), which the renderer styles as its
/// `::details-content`.
pub const DETAILS_CONTENT_ATTR: &str = "details-content";
/// pyro: the bits a `<details>` element's render key carries for its summary slot, and with
/// [`DETAILS_CONTENT_SLOT_KEY`] for its content slot (which generations never reach).
pub const DETAILS_SUMMARY_SLOT_KEY: u64 = 1 << 61;
pub const DETAILS_CONTENT_SLOT_KEY: u64 = 1 << 60;
/// pyro: the render key flag of the synthetic assigned slot a shadow host's unassigned light
/// `<style>` children are rendered in (with the host's render key): their sheets apply in the
/// host's tree scope though no slot takes them (CSS Scoping; WPT css-cascade `scope-part`).
pub const UNASSIGNED_STYLE_SLOT_KEY: u64 = 1 << 59;

/// What the caller supplies.
pub struct RenderHtml<'a> {
    /// Sheet text replacing a `<style>` element's own text (CSSOM edits);
    /// `None`: its text content.
    pub style_text: &'a dyn Fn(NodeId) -> Option<String>,
    /// Absolute URL to keep on a `<link rel=stylesheet>`; `None` drops the
    /// link (sheet not loaded).
    pub stylesheet_href: &'a dyn Fn(NodeId) -> Option<String>,
    /// Element to mark with `mark.1` (a valueless attribute).
    pub mark: Option<(NodeId, &'a str)>,
    /// The constructed sheets (id and text) a document or shadow root adopts
    /// (`adoptedStyleSheets`), in order; `None` when nothing adopts any.
    /// They render as `<style>` elements after the document element's
    /// children and after a shadow tree's, each text once per tree (the
    /// renderer shares the parsed sheet between trees).
    pub adopted: Option<&'a dyn Fn(NodeId) -> Vec<(u64, std::rc::Rc<str>)>>,
}

/// Zero-copy borrowed DOM change for the direct fast path ([`Dom::fast_dom_changes`]):
/// avoids cloning `QualName`s, attribute `String`s, or text `String`s when every
/// mutation since the last sync is an in-place text edit or plain-element attribute edit.
#[derive(Clone, Copy, Debug)]
pub enum FastDomChange<'a> {
    Text { key: u64, text: &'a str },
    PlainElementAttrs { key: u64, name: &'a QualName, attrs: &'a [crate::node::Attr] },
    ReplaceSingleText { parent_key: u64, old_text_key: u64, new_text_key: u64, text: &'a str },
}

/// Changes to a [`RenderTree`] ([`Dom::render_delta`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RenderDelta {
    pub ops: Vec<DeltaOp>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DeltaOp {
    /// The node's own content (an element's name and attributes, a text's
    /// data) is now `kind`; its children are unchanged.
    Node { key: u64, kind: RenderNodeKind },
    /// The render children of `parent` (`None`: the top level) are now
    /// `kids`; `nodes` are the subtrees of the inserted ones (parents index
    /// into `nodes`, [`TOP`] for a child of `parent`).
    Children { parent: Option<u64>, kids: Vec<u64>, nodes: Vec<RenderNode> },
}

/// The document as [`Dom::render_html`] would serialize it, as nodes in
/// document order. Keys identify nodes across snapshots of the same `Dom`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RenderTree {
    pub nodes: Vec<RenderNode>,
    /// Key of the marked element (`RenderHtml::mark`; its attribute is not
    /// written into the tree).
    pub mark: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RenderNode {
    /// The node's [`render_key`]. Text a renderer gets in place of an
    /// element's children (a `<style>`'s sheet text, a textarea's value) has
    /// its element's key with [`SYNTHETIC_TEXT`] set.
    pub key: u64,
    /// Index of the parent in `RenderTree::nodes`, [`TOP`] at the top level.
    pub parent: u32,
    pub kind: RenderNodeKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RenderNodeKind {
    Element { name: QualName, attrs: Vec<(QualName, String)> },
    Text(String),
}

/// `RenderNode::parent` of a top-level node.
pub const TOP: u32 = u32::MAX;
/// Set in the key of text that stands for an element's children.
pub const SYNTHETIC_TEXT: u64 = 1 << 63;

/// A node's identity in render trees: stable while the node lives, never
/// reused for another node of the same `Dom`.
pub fn render_key(id: NodeId) -> u64 {
    ((id.generation() as u64) << 32) | id.index() as u64
}

/// Whether an HTML element's own DOM children are omitted from the render tree (`render_walk_from`, `render_delta`).
fn is_childless_html(local: &str) -> bool {
    matches!(local, "noscript" | "template" | "video" | "audio" | "geolocation" | "install" | "usermedia" | "camera" | "microphone")
}

impl Dom {
    /// Whether a void HTML element omits script-added children from the render tree.
    /// `<input type="checkbox|radio">` keeps children so `appearance: none` can generate boxes.
    fn is_omitted_void_html(&self, n: u32, local: &str) -> bool {
        matches!(local, "img" | "br" | "wbr" | "embed")
            || (local == "input"
                && !matches!(
                    self.input_type_idx(n),
                    crate::forms::InputType::Checkbox | crate::forms::InputType::Radio
                ))
    }
}

/// pyro: the render key of `id`'s `::before` (`pseudo` 1), `::after` (2), or `::scroll-button(...)`
/// (4..=7) box: the element's with the pseudo-element in its top bits (which generations never reach).
pub fn pseudo_render_key(id: NodeId, pseudo: u8) -> u64 {
    if pseudo >= 8 {
        render_key(id) | ((pseudo as u64 & 0x1f) << 54)
    } else if pseudo >= 4 {
        render_key(id) | ((pseudo as u64 & 7) << 59)
    } else {
        render_key(id) | ((pseudo as u64 & 3) << 62)
    }
}

/// Tree scope of a node being serialized: index into the shadow hosts
/// entered so far, `NONE` for the document.
type Scope = usize;
const NONE: Scope = usize::MAX;

enum Step {
    Enter(u32, Scope),
    /// An adopted sheet, as a `<style>` element of that key.
    Adopted(u64, std::rc::Rc<str>),
    /// pyro: the sheet of an `xml-stylesheet` processing instruction, as a `<style>` element of that
    /// key (the node's own) with the instruction's `media`.
    PiSheet(u64, std::rc::Rc<str>, String),
    /// pyro: the external sheet of an `xml-stylesheet` processing instruction, as a `<link rel=stylesheet>`
    /// carrying its response URL, sheet cache key, optional `Referrer-Policy`, and `media`.
    PiLink(u64, String, String, Option<String>, String),
    Close,
    /// Text standing for element `.0`'s children.
    Synthetic(u32, String, TextKind),
    /// pyro: a slot of a `<details>` element's user-agent shadow tree (render key, whether it is
    /// the content slot, its assigned nodes and their scope, and optional owner node for
    /// fallback "Details" text when the summary slot is empty).
    DetailsSlot(u64, bool, Vec<u32>, Scope, Option<u32>),
}

#[derive(Clone, Copy, PartialEq)]
enum TextKind {
    /// A text node: escaped in HTML.
    Node,
    /// A `<style>`'s sheet text: raw in HTML.
    Style,
    /// A textarea's value: escaped, after the newline a parser drops.
    Textarea,
}

/// An attribute as written: `valueless` ones are serialized as a bare name.
pub struct RAttr<'a> {
    pub name: Cow<'a, QualName>,
    pub value: Cow<'a, str>,
    pub valueless: bool,
}

/// Zero-copy node yielded by [`Dom::visit_render_tree`].
pub enum VisitNode<'a> {
    Element { key: u64, parent: u32, name: &'a QualName, attrs: &'a [RAttr<'a>] },
    Text { key: u64, parent: u32, text: &'a str },
}

/// What the walk produces.
trait Sink {
    fn doctype(&mut self, name: &str);
    /// `tag`: the serialized tag name. `void`: no children and no `close`.
    fn open(&mut self, key: u64, tag: &str, name: &QualName, attrs: &[RAttr<'_>], marked: bool, void: bool);
    fn close(&mut self, tag: &str);
    fn text(&mut self, key: u64, text: &str, kind: TextKind);
    /// Whether this sink builds a DOM tree directly (so JS-appended children of non-replaced HTML
    /// void elements like `<col>` can be preserved).
    fn preserves_void_children(&self) -> bool {
        false
    }
    /// Whether this sink reads the serialized `tag` string in `open()`/`close()`.
    fn needs_tag(&self) -> bool {
        false
    }
}

struct HtmlSink<'a> {
    out: String,
    mark: Option<&'a str>,
    scroll: &'a [(u64, (f64, f64))],
    sticky: &'a [(u64, (f64, f64))],
    /// pyro: elements written with their render key (`data-pyro-key`): a frame's animated
    /// elements, whose sampled animations the renderer applies to its document by key.
    keyed: &'a [u64],
    /// pyro: the elements open in the markup, as written ([`Written`]).
    open: Vec<Written>,
    /// pyro: the document's snapshot nonce, which every element given engine attributes carries
    /// ([`NONCE_ATTRIBUTE`]).
    nonce: String,
    /// Precomputed `state_ns(&nonce)` atom for O(1) namespace filtering per attribute.
    state_ns: markup5ever::Namespace,
}



/// pyro: how an open element was written, for its text and its end tag.
#[derive(Clone, Copy, PartialEq)]
enum Written {
    Plain,
    /// An HTML `<xmp>` or `<plaintext>`, written as `<pre>` with its name in [`TAG_ATTRIBUTE`]:
    /// a reparse would read its content as text up to `</xmp>` (`<plaintext>`: to the end of the
    /// markup, hiding every later element, frames and engine elements included), not as the DOM
    /// has it. `<pre>` parses as they do otherwise (it closes an open `<p>`); the renderer gives
    /// the element its name back (blitz-html `create_element`).
    AsPre,
    /// An HTML `<noembed>` or `<noframes>`: raw text in a reparse, so its text is written raw
    /// (an end tag of it neutralised, [`raw_text_safe`]), not as entities a reparse keeps as such.
    RawText(&'static str),
}

/// pyro: the attribute an element written as `<pre>` carries its own name in (see [`Written`]).
/// Page attributes with the [`ENGINE_ATTRIBUTE_PREFIX`] are never written, so only the engine
/// writes it.
pub const TAG_ATTRIBUTE: &str = "data-pyro-tag";

/// pyro: [`escape`], and a carriage return as a character reference: a reparse turns a raw CR
/// (and CR LF) into LF, a reference it keeps.
fn escape_render(out: &mut String, s: &str, attr: bool) {
    if !s.contains('\r') {
        return escape(out, s, attr);
    }
    let mut escaped = String::with_capacity(s.len() + 8);
    escape(&mut escaped, s, attr);
    out.push_str(&escaped.replace('\r', "&#13;"));
}

impl Sink for HtmlSink<'_> {
    fn needs_tag(&self) -> bool {
        true
    }
    fn doctype(&mut self, name: &str) {
        self.out.push_str("<!DOCTYPE ");
        self.out.push_str(name);
        self.out.push('>');
    }
    fn open(&mut self, key: u64, tag: &str, name: &QualName, attrs: &[RAttr<'_>], marked: bool, void: bool) {
        let written = match (name.ns == ns!(html), &*name.local) {
            (true, "xmp" | "plaintext") => Written::AsPre,
            (true, "noembed") => Written::RawText("noembed"),
            (true, "noframes") => Written::RawText("noframes"),
            _ => Written::Plain,
        };
        if !void {
            self.open.push(written);
        }
        // pyro: the engine's attributes under their nonce names ([`engine_name`]).
        let out = &mut self.out;
        out.push('<');
        if written == Written::AsPre {
            out.push_str("pre ");
            out.push_str(&engine_name(&self.nonce, TAG_ATTRIBUTE));
            out.push_str("=\"");
            out.push_str(&name.local);
            out.push('"');
        } else {
            out.push_str(tag);
        }
        // The state attribute is for keyed trees: markup would lose its namespace. Markup, which
        // another engine may load, carries no event handler (`on*`) attributes; keyed trees keep
        // them for `content: attr()`.
        let html = name.ns == ns!(html);
        for a in attrs.iter().filter(|a| {
            a.name.ns != self.state_ns && !(html && a.name.ns == ns!() && a.name.local.starts_with("on"))
        }) {
            out.push(' ');
            match &a.name.prefix {
                Some(p) if !p.is_empty() => {
                    out.push_str(p);
                    out.push(':');
                    out.push_str(&a.name.local);
                }
                _ => out.push_str(&a.name.local),
            }
            if !a.valueless {
                out.push_str("=\"");
                escape_render(out, &a.value, true);
                out.push('"');
            }
        }
        if let (true, Some(name)) = (marked, self.mark) {
            out.push(' ');
            out.push_str(&engine_name(&self.nonce, name));
        }
        if let Some((_, (x, y))) = self.scroll.iter().find(|(id, _)| *id == key) {
            use std::fmt::Write;
            let _ = write!(
                out,
                " {}=\"{x}\" {}=\"{y}\"",
                engine_name(&self.nonce, "data-pyro-scroll-left"),
                engine_name(&self.nonce, "data-pyro-scroll-top")
            );
        }
        if let Some((_, (x, y))) = self.sticky.iter().find(|(id, _)| *id == key) {
            use std::fmt::Write;
            let _ = write!(out, " {}=\"{x} {y}\"", engine_name(&self.nonce, "data-pyro-sticky"));
        }
        if self.keyed.contains(&key) {
            use std::fmt::Write;
            let _ = write!(out, " {}=\"{key}\"", engine_name(&self.nonce, "data-pyro-key"));
        }
        out.push('>');
        if written == Written::AsPre {
            // A leading newline right after <pre> is dropped by parsers.
            out.push('\n');
        }
    }
    fn close(&mut self, tag: &str) {
        let tag = if self.open.pop() == Some(Written::AsPre) { "pre" } else { tag };
        self.out.push_str("</");
        self.out.push_str(tag);
        self.out.push('>');
    }
    fn text(&mut self, _key: u64, text: &str, kind: TextKind) {
        match kind {
            TextKind::Node => match self.open.last() {
                Some(Written::RawText(tag)) => self.out.push_str(&raw_text_safe(text, tag)),
                _ => escape_render(&mut self.out, text, false),
            },
            TextKind::Style => self.out.push_str(&raw_text_safe(text, "style")),
            TextKind::Textarea => {
                // A leading newline right after <textarea> is dropped by parsers.
                self.out.push('\n');
                escape_render(&mut self.out, text, false);
            }
        }
    }
}

struct VisitSink<'f> {
    visit: &'f mut dyn FnMut(VisitNode<'_>),
    open: Vec<u32>,
    count: u32,
}

impl Sink for VisitSink<'_> {
    fn preserves_void_children(&self) -> bool {
        true
    }
    fn doctype(&mut self, _name: &str) {}
    fn open(&mut self, key: u64, _tag: &str, name: &QualName, attrs: &[RAttr<'_>], _marked: bool, void: bool) {
        let parent = self.open.last().copied().unwrap_or(TOP);
        let idx = self.count;
        self.count += 1;
        (self.visit)(VisitNode::Element { key, parent, name, attrs });
        if !void {
            self.open.push(idx);
        }
    }
    fn close(&mut self, _tag: &str) {
        self.open.pop();
    }
    fn text(&mut self, key: u64, text: &str, _kind: TextKind) {
        let parent = self.open.last().copied().unwrap_or(TOP);
        self.count += 1;
        (self.visit)(VisitNode::Text { key, parent, text });
    }
}

#[derive(Default)]
struct TreeSink {
    tree: RenderTree,
    /// Open elements (indices into `tree.nodes`).
    open: Vec<u32>,
}

impl TreeSink {
    fn parent(&self) -> u32 {
        self.open.last().copied().unwrap_or(TOP)
    }
}

impl Sink for TreeSink {
    fn preserves_void_children(&self) -> bool {
        true
    }
    fn doctype(&mut self, _name: &str) {}
    fn open(&mut self, key: u64, _tag: &str, name: &QualName, attrs: &[RAttr<'_>], marked: bool, void: bool) {
        // (The engine's attributes come under their nonce names from the walk.)
        let attrs: Vec<(QualName, String)> = attrs
            .iter()
            .map(|a| (a.name.clone().into_owned(), if a.valueless { String::new() } else { a.value.to_string() }))
            .collect();
        let parent = self.parent();
        self.tree.nodes.push(RenderNode { key, parent, kind: RenderNodeKind::Element { name: name.clone(), attrs } });
        if marked {
            self.tree.mark = Some(key);
        }
        if !void {
            self.open.push(self.tree.nodes.len() as u32 - 1);
        }
    }
    fn close(&mut self, _tag: &str) {
        self.open.pop();
    }
    fn text(&mut self, key: u64, text: &str, _kind: TextKind) {
        let parent = self.parent();
        self.tree.nodes.push(RenderNode { key, parent, kind: RenderNodeKind::Text(text.to_owned()) });
    }
}

/// Reusable scratch buffers for [`Dom::render_walk_from_with`], hoisted across
/// per-node walks in [`Dom::render_delta_inner`] to avoid repeated allocations.
struct RenderWalkScratch<'dom> {
    walk_doc: u32,
    walk_nonce: String,
    walk_state_ns_str: String,
    walk_state_ns: markup5ever::Namespace,
    has_global_state: bool,
    hosts: Vec<(u32, Scope)>,
    tags: Vec<Cow<'dom, str>>,
    stack: Vec<Step>,
    attrs: Vec<RAttr<'dom>>,
    light_indices: rustc_hash::FxHashMap<u32, usize>,
    light_counts: rustc_hash::FxHashMap<u32, usize>,
    selected_options: rustc_hash::FxHashMap<u32, rustc_hash::FxHashSet<u32>>,
    host_slots: rustc_hash::FxHashMap<u32, rustc_hash::FxHashMap<&'dom str, Vec<u32>>>,
}

impl<'dom> RenderWalkScratch<'dom> {
    fn new(dom: &Dom, walk_doc: u32, single: bool) -> Self {
        let walk_nonce = if walk_doc != NIL { dom.snapshot_nonce(walk_doc) } else { String::new() };
        let walk_state_ns_str = state_ns(&walk_nonce);
        let walk_state_ns = markup5ever::Namespace::from(walk_state_ns_str.as_str());
        let has_global_state = dom.has_any_global_render_state();
        Self {
            walk_doc,
            walk_nonce,
            walk_state_ns_str,
            walk_state_ns,
            has_global_state,
            hosts: Vec::new(),
            tags: Vec::new(),
            stack: Vec::with_capacity(if single { 4 } else { 64 }),
            attrs: Vec::with_capacity(16),
            light_indices: Default::default(),
            light_counts: Default::default(),
            selected_options: Default::default(),
            host_slots: Default::default(),
        }
    }
}

impl Dom {
    /// Serializes document `doc` for rendering (see the module docs).
    pub fn render_html(&self, doc: NodeId, opts: &RenderHtml<'_>) -> DomResult<String> {
        self.render_html_scrolled(doc, opts, &[])
    }

    /// Writes scroll offsets into the render copy without modifying the live DOM.
    pub fn render_html_scrolled(
        &self,
        doc: NodeId,
        opts: &RenderHtml<'_>,
        scroll: &[(u64, (f64, f64))],
    ) -> DomResult<String> {
        self.render_html_positioned(doc, opts, scroll, &[])
    }

    /// [`Dom::render_html_scrolled`] that also marks how far each `position: sticky` element is
    /// moved (CSS px, by render key) in a `data-pyro-sticky="x y"` attribute.
    pub fn render_html_positioned(
        &self,
        doc: NodeId,
        opts: &RenderHtml<'_>,
        scroll: &[(u64, (f64, f64))],
        sticky: &[(u64, (f64, f64))],
    ) -> DomResult<String> {
        self.render_html_keyed(doc, opts, scroll, sticky, &[])
    }

    /// pyro: [`Dom::render_html_positioned`] with the elements of `keyed` (render keys) written
    /// with a `data-pyro-key` attribute (a frame's animated elements).
    pub fn render_html_keyed(
        &self,
        doc: NodeId,
        opts: &RenderHtml<'_>,
        scroll: &[(u64, (f64, f64))],
        sticky: &[(u64, (f64, f64))],
        keyed: &[u64],
    ) -> DomResult<String> {
        let nonce = self.snapshot_nonce(self.check(doc)?);
        let state_ns_str = state_ns(&nonce);
        let state_ns = markup5ever::Namespace::from(state_ns_str.as_str());
        let mut sink = HtmlSink {
            out: String::with_capacity(64 * 1024),
            mark: opts.mark.map(|m| m.1),
            scroll,
            sticky,
            keyed,
            open: Vec::new(),
            nonce,
            state_ns,
        };
        self.render_walk(doc, opts, &mut sink)?;
        Ok(sink.out)
    }

    /// pyro: the `href` of an SVG `<image>`, `<feImage>` or `<use>` element `n` that names another
    /// resource (not an element of the document, not a `data:` URL), resolved against its
    /// document's base URL with the query in the document's encoding, as Chromium resolves it
    /// (HTML "encoding-parse a URL"; an unmappable character becomes an escaped `&#...;`). `None`
    /// when the document's output encoding is UTF-8: the renderer resolves the value as it is.
    fn svg_reference_in_encoding(&self, n: u32, value: &str) -> Option<String> {
        let value = value.trim();
        if value.is_empty() || value.starts_with('#') || value.get(..5).is_some_and(|s| s.eq_ignore_ascii_case("data:"))
        {
            return None;
        }
        let doc = self.id_of(self.n(n).owner_doc);
        let enc = encoding_rs::Encoding::for_label(self.document_data(doc).ok()?.charset.as_bytes())?.output_encoding();
        if enc == encoding_rs::UTF_8 {
            return None;
        }
        let base = url::Url::parse(self.document_base_url(doc).ok()?).ok()?;
        let encode: &dyn Fn(&str) -> Cow<'_, [u8]> = &|query| {
            let mut encoder = enc.new_encoder();
            let mut out = Vec::new();
            let mut rest = query;
            loop {
                let needed =
                    encoder.max_buffer_length_from_utf8_without_replacement(rest.len()).unwrap_or(rest.len() * 4 + 8);
                out.reserve(needed);
                let (result, read) = encoder.encode_from_utf8_to_vec_without_replacement(rest, &mut out, true);
                rest = &rest[read..];
                match result {
                    encoding_rs::EncoderResult::InputEmpty => return Cow::Owned(out),
                    encoding_rs::EncoderResult::OutputFull => {}
                    encoding_rs::EncoderResult::Unmappable(c) => {
                        out.extend_from_slice(format!("%26%23{}%3B", c as u32).as_bytes());
                    }
                }
            }
        };
        url::Url::options().base_url(Some(&base)).encoding_override(Some(encode)).parse(value).ok().map(String::from)
    }

    /// The nodes [`Dom::render_html`] would serialize, keyed (see
    /// [`RenderTree`]).
    pub fn render_tree(&self, doc: NodeId, opts: &RenderHtml<'_>) -> DomResult<RenderTree> {
        let mut sink = TreeSink::default();
        self.render_walk(doc, opts, &mut sink)?;
        Ok(sink.tree)
    }

    /// Zero-copy visitor over the same render tree as [`Dom::render_tree`],
    /// yielding borrowed element names, attributes, and text slices directly.
    pub fn visit_render_tree(
        &self,
        doc: NodeId,
        opts: &RenderHtml<'_>,
        visit: &mut dyn FnMut(VisitNode<'_>),
    ) -> DomResult<()> {
        let mut sink = VisitSink { visit, open: Vec::with_capacity(32), count: 0 };
        self.render_walk(doc, opts, &mut sink)
    }

    fn render_walk(&self, doc: NodeId, opts: &RenderHtml<'_>, sink: &mut dyn Sink) -> DomResult<()> {
        let d = self.check(doc)?;
        let root = self.child_idx_iter(d).find(|&c| self.n(c).is_element()).unwrap_or(NIL);
        let roots: Vec<u32> = self.child_idx_iter(d).collect();
        self.render_walk_from(&roots, opts, sink, root, false);
        Ok(())
    }

    /// Pushes the `<style>` steps of the sheets `scope` adopts (rendered
    /// after what `stack` holds above them), one per distinct sheet, at the
    /// position of its last occurrence (Chrome: a sheet adopted twice applies
    /// once, last; two sheets with the same text are still two sheets);
    /// `emitted` counts the adopted sheets rendered so far (their keys).
    fn push_adopted(&self, stack: &mut Vec<Step>, opts: &RenderHtml<'_>, scope: u32, emitted: &mut usize) {
        let Some(adopted) = opts.adopted else { return };
        let mut sheets = Vec::new();
        let list = adopted(self.id_of(scope));
        for (i, (id, text)) in list.iter().enumerate() {
            if !text.is_empty() && !list[i + 1..].iter().any(|(later, _)| later == id) {
                *emitted += 1;
                sheets.push((adopted_key(*emitted), text.clone()));
            }
        }
        for (key, text) in sheets.into_iter().rev() {
            stack.push(Step::Adopted(key, text));
        }
    }

    /// Pushes the `<style>` steps of the document's `xml-stylesheet` processing instructions that
    /// have a sheet (`style_text` gives its text), so they render in document order ahead of
    /// everything in the document element: a processing instruction is in the prolog, before the
    /// root, so its sheet comes first in the cascade, as in Chrome.
    fn push_pi_sheets(&self, stack: &mut Vec<Step>, opts: &RenderHtml<'_>, doc: u32) {
        if doc == NIL || !matches!(self.n(doc).kind, NodeKind::Document(_)) {
            return;
        }
        let mut sheets = Vec::new();
        for c in self.child_idx_iter(doc) {
            if !self.is_xml_stylesheet_pi(c) {
                continue;
            }
            let id = self.id_of(c);
            let Some(sheet) = self.pi_stylesheet(id) else { continue };
            if let Some(href) = (opts.stylesheet_href)(id) {
                sheets.push(Step::PiLink(
                    render_key(id),
                    href,
                    self.sheet_key(id),
                    self.sheet_policies.get(&c).cloned(),
                    sheet.media,
                ));
            } else if let Some(text) = (opts.style_text)(id).filter(|text| !text.is_empty()) {
                sheets.push(Step::PiSheet(render_key(id), std::rc::Rc::<str>::from(text), sheet.media));
            }
        }
        for step in sheets.into_iter().rev() {
            stack.push(step);
        }
    }

    /// The render walk over the subtrees of `roots` (in order), outside any
    /// shadow tree. `root` is the document element (whose rendered children
    /// end with the document's adopted sheets), `NIL` when not walked.
    /// `single`: stop after the first node written to `sink` (its own
    /// content, no subtree).
    fn render_walk_from(&self, roots: &[u32], opts: &RenderHtml<'_>, sink: &mut dyn Sink, root: u32, single: bool) {
        let walk_doc = roots.first().map(|&r| self.n(r).owner_doc).unwrap_or(NIL);
        let mut scratch = RenderWalkScratch::new(self, walk_doc, single);
        self.render_walk_from_with(roots, opts, sink, root, single, &mut scratch);
    }

    fn render_walk_from_with<'dom>(
        &'dom self,
        roots: &[u32],
        opts: &RenderHtml<'_>,
        sink: &mut dyn Sink,
        root: u32,
        single: bool,
        scratch: &mut RenderWalkScratch<'dom>,
    ) {
        let needs_tag = sink.needs_tag();
        let has_shadows = self.shadow_root_count() != 0;
        let has_smil_classes = !self.smil_classes.is_empty();
        let has_svg_pans = !self.svg_pans.is_empty();
        let has_frames = !self.frame_documents.is_empty();
        let has_csp = !self.nonces.csp_documents.is_empty();
        let has_custom_states = self.has_internals();
        let walk_doc = scratch.walk_doc;
        let has_global_state = scratch.has_global_state;
        let mark = opts.mark.and_then(|(id, _)| self.check(id).ok());
        scratch.hosts.clear();
        scratch.tags.clear();
        scratch.stack.clear();
        // Adopted sheets rendered so far.
        let mut emitted = 0usize;
        push_children(&mut scratch.stack, roots, NONE);
        while let Some(step) = scratch.stack.pop() {
            let (n, scope) = match step {
                Step::Synthetic(e, text, kind) => {
                    sink.text(render_key(self.id_of(e)) | SYNTHETIC_TEXT, &text, kind);
                    continue;
                }
                Step::Close => {
                    if needs_tag {
                        let tag = scratch.tags.pop().unwrap_or(Cow::Borrowed(""));
                        sink.close(&tag);
                    } else {
                        sink.close("");
                    }
                    continue;
                }
                Step::Adopted(key, text) => {
                    let name = QualName::new(None, ns!(html), markup5ever::local_name!("style"));
                    sink.open(key, "style", &name, &[], false, false);
                    sink.text(key | SYNTHETIC_TEXT, &text, TextKind::Style);
                    sink.close("style");
                    continue;
                }
                Step::PiSheet(key, text, media) => {
                    let name = QualName::new(None, ns!(html), markup5ever::local_name!("style"));
                    let media_attr = [RAttr {
                        name: Cow::Owned(QualName::new(None, ns!(), "media".into())),
                        value: Cow::Borrowed(media.as_str()),
                        valueless: false,
                    }];
                    let attrs: &[RAttr<'_>] = if media.is_empty() { &[] } else { &media_attr };
                    sink.open(key, "style", &name, attrs, false, false);
                    sink.text(key | SYNTHETIC_TEXT, &text, TextKind::Style);
                    sink.close("style");
                    continue;
                }
                Step::PiLink(key, href, sheet_key, policy, media) => {
                    let name = QualName::new(None, ns!(html), markup5ever::local_name!("link"));
                    let plain = |local: &str| Cow::Owned(QualName::new(None, ns!(), local.into()));
                    let sheet_attr = engine_name(&scratch.walk_nonce, SHEET_ATTRIBUTE);
                    let policy_attr = engine_name(&scratch.walk_nonce, SHEET_POLICY_ATTRIBUTE);
                    let mut attrs = Vec::with_capacity(5);
                    attrs.push(RAttr { name: plain("rel"), value: Cow::Borrowed("stylesheet"), valueless: false });
                    attrs.push(RAttr { name: plain("href"), value: Cow::Borrowed(href.as_str()), valueless: false });
                    attrs.push(RAttr { name: plain(&sheet_attr), value: Cow::Borrowed(sheet_key.as_str()), valueless: false });
                    if let Some(policy) = policy.as_deref() {
                        attrs.push(RAttr { name: plain(&policy_attr), value: Cow::Borrowed(policy), valueless: false });
                    }
                    if !media.is_empty() {
                        attrs.push(RAttr { name: plain("media"), value: Cow::Borrowed(media.as_str()), valueless: false });
                    }
                    sink.open(key, "link", &name, &attrs, false, false);
                    sink.close("link");
                    continue;
                }
                Step::DetailsSlot(key, content, kids, kids_scope, fallback_details) => {
                    let name = QualName::new(None, ns!(html), markup5ever::local_name!("slot"));
                    let marker = |name: &str| RAttr {
                        name: Cow::Owned(QualName::new(None, scratch.walk_state_ns.clone(), name.into())),
                        value: Cow::Borrowed(""),
                        valueless: true,
                    };
                    let mut attrs = vec![marker(ASSIGNED_SLOT_ATTR)];
                    if content {
                        attrs.push(marker(DETAILS_CONTENT_ATTR));
                    }
                    sink.open(key, "slot", &name, &attrs, false, false);
                    if needs_tag {
                        scratch.tags.push(Cow::Borrowed("slot"));
                    }
                    scratch.stack.push(Step::Close);
                    if kids.is_empty() {
                        if let Some(details_n) = fallback_details {
                            scratch.stack.push(Step::Synthetic(details_n, "Details".into(), TextKind::Node));
                        }
                    } else {
                        push_children(&mut scratch.stack, &kids, kids_scope);
                    }
                    continue;
                }
                Step::Enter(n, scope) => (n, scope),
            };
            match &self.n(n).kind {
                NodeKind::Doctype(dt) => sink.doctype(&dt.name),
                NodeKind::Text(s) | NodeKind::CData(s) => {
                    sink.text(render_key(self.id_of(n)), s, TextKind::Node);
                    if single {
                        return;
                    }
                }
                NodeKind::Comment(_) | NodeKind::ProcessingInstruction(_) | NodeKind::Attr(_) => {}
                NodeKind::Document(_) | NodeKind::Fragment(_) => {
                    self.push_dom_children(&mut scratch.stack, n, scope);
                }
                NodeKind::Element(e) => {
                    let html = e.is_html();
                    let local: &str = &e.name.local;
                    // pyro: `<noscript>` and `<template>` are in the tree without their content, as a
                    // script is: they have a computed style (`getComputedStyle`, WPT
                    // html/rendering/bidi-rendering/unicode-bidi-ua-rules) and count for sibling and
                    // structural selectors; the UA sheet gives them `display: none`.
                    // pyro: a permission element draws its own label, not its children
                    // (WPT html/semantics/permission-element).
                    let childless = html && is_childless_html(local);
                    // pyro: a script element is in the tree, without its text: it counts for
                    // sibling and structural selectors, and `script { display: block }` boxes
                    // render (WPT CSS2 `content-072`, `-090`, `-138`).
                    let is_script = local == "script" && (html || e.name.ns == ns!(svg));
                    // A slot in a shadow tree: its children are the host's light children
                    // assigned to it, else its fallback content.
                    let slot_kids = (html && local == "slot" && scope != NONE).then(|| {
                        let (host, host_scope) = scratch.hosts[scope];
                        let name = e.attr("name").unwrap_or("");
                        // Only the slot the root assigns that name to: a second slot of the
                        // name rendered the same children again (two nodes of one key, which
                        // the renderer refuses: no screenshot).
                        let assigned = if self.assigns_manually(n) {
                            self.slot_assigned(n)
                        } else if self.takes_assignment(n, name) {
                            let by_name = scratch.host_slots.entry(host).or_insert_with(|| {
                                let mut map: rustc_hash::FxHashMap<&str, Vec<u32>> = Default::default();
                                for c in self.child_idx_iter(host) {
                                    let slot_name = match &self.n(c).kind {
                                        NodeKind::Text(_) => Some(""),
                                        NodeKind::Element(ce) => Some(ce.attr("slot").unwrap_or("")),
                                        _ => None,
                                    };
                                    if let Some(sn) = slot_name {
                                        map.entry(sn).or_default().push(c);
                                    }
                                }
                                map
                            });
                            by_name.get(name).cloned().unwrap_or_default()
                        } else {
                            Vec::new()
                        };
                        if assigned.is_empty() {
                            (self.child_idx_iter(n).collect(), scope, false)
                        } else {
                            (assigned, host_scope, true)
                        }
                    });
                    let id = self.id_of(n);
                    let is_sheet_link = html
                        && local == "link"
                        && e.attr("rel")
                            .is_some_and(|r| r.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("stylesheet")));
                    let href = if is_sheet_link {
                        match (opts.stylesheet_href)(id) {
                            Some(href) => Some(href),
                            None => continue,
                        }
                    } else {
                        None
                    };
                    let input_type = (html && local == "input").then(|| self.input_type_idx(n));
                    // The source an `<img>` selected from `srcset` or `<picture>` is its `src`
                    // to the renderer, which reads no other.
                    // pyro: a lazy `<img>` whose fetch waits has no `src` there at all (the renderer
                    // would fetch it at its first layout).
                    let image_deferred = html && local == "img" && self.image_deferred(id);
                    let image_source = (html && local == "img" && !image_deferred).then(|| self.image_source(id)).flatten();
                    let smil_class = if has_smil_classes {
                        self.smil_classes
                            .get(&n)
                            .map(|atoms| atoms.as_slice().iter().map(|a| &**a).collect::<Vec<_>>().join(" "))
                    } else {
                        None
                    };
                    let attrs = &mut scratch.attrs;
                    attrs.clear();
                    for a in &e.attrs {
                        let name: &str = &a.name.local;
                        // pyro: a page attribute in the state namespace is the page's own: the
                        // engine's state travels in the nonce namespace ([`state_ns`]).
                        // pyro: a frame element's source attributes in any other namespace would
                        // reparse as its own `src`/`srcdoc`/`data`: never written (the renderer
                        // loads only frame table entries anyway).
                        if html
                            && a.name.ns != ns!()
                            && matches!(local, "iframe" | "frame" | "object" | "embed")
                            && FRAME_SOURCE_ATTRIBUTES.iter().any(|n| n.eq_ignore_ascii_case(&a.name.local))
                        {
                            continue;
                        }
                        if a.name.ns == ns!() {
                            let skip = match (local, name) {
                                (_, "class") => smil_class.is_some(),
                                ("input", "value" | "checked") => input_type.is_some(),
                                ("option", "selected") => html,
                                ("link", "href") => href.is_some(),
                                ("iframe" | "frame", "src") => html,
                                // An `<object>` showing a frame document: its `data` is not an image.
                                ("object", "data" | "srcdoc") | ("embed", "src" | "srcdoc") => {
                                    html && has_frames && self.frame_documents.contains_key(&n)
                                }
                                ("img", "src") => image_source.is_some() || image_deferred,
                                // pyro: a lazy `<video>` whose load waits has no `poster` there either: the
                                // renderer would fetch the poster at its first layout, far below the viewport.
                                ("video", "poster") => html && self.image_deferred(id),
                                // pyro: a script-made template's `shadowrootmode` would reparse as
                                // a declarative shadow root of its parent in the renderer.
                                ("template", "shadowrootmode") => html,
                                _ => false,
                            };
                            if skip {
                                continue;
                            }
                        }
                        // pyro: an SVG reference to another resource the renderer fetches, resolved
                        // with its query in the document's encoding (`svg_reference_in_encoding`).
                        let encoded = (e.name.ns == ns!(svg)
                            && matches!(local, "image" | "feImage" | "use")
                            && name == "href"
                            && (a.name.ns == ns!() || a.name.ns == ns!(xlink)))
                        .then(|| self.svg_reference_in_encoding(n, &a.value))
                        .flatten();
                        attrs.push(RAttr {
                            name: Cow::Borrowed(&a.name),
                            value: match encoded {
                                Some(url) => Cow::Owned(url),
                                None => Cow::Borrowed(&a.value),
                            },
                            valueless: false,
                        });
                    }
                    // pyro: what follows is the engine's; the page's attributes above are
                    // written after it, without any that would collide (`ENGINE_ATTRIBUTES`).
                    let page_end = attrs.len();
                    let plain = |local: &str| Cow::Owned(QualName::new(None, ns!(), local.into()));
                    // Keep the reflected attribute available to CSS attribute selectors.
                    // Only the declaration parser consumes this private snapshot value.
                    // pyro: a `style` attribute CSP blocked declares nothing in the renderer too.
                    let blocked_style = has_csp && self.style_attribute_blocked_idx(n);
                    let cascade_style: Option<Cow<'_, str>> = if blocked_style {
                        Some(Cow::Borrowed(""))
                    } else if let Some(cascade) = e.cascade_inline_style() {
                        let doc_base = self.document_base_url(self.id_of(self.n(n).owner_doc)).ok();
                        match (e.inline_style_base_url(), doc_base) {
                            (Some(b), Some(cur)) if b != cur => {
                                Some(Cow::Owned(crate::stylo::declarations::freeze_css_urls(cascade, b)))
                            }
                            _ => Some(Cow::Borrowed(cascade)),
                        }
                    } else if let Some(style) = e.semantic_inline_style() {
                        let doc_base = self.document_base_url(self.id_of(self.n(n).owner_doc)).ok();
                        match (e.inline_style_base_url(), doc_base) {
                            (Some(b), Some(cur)) if b != cur => {
                                Some(Cow::Owned(crate::stylo::declarations::freeze_css_urls(style, b)))
                            }
                            _ => Some(Cow::Borrowed(style)),
                        }
                    } else if let Some(b) = e.inline_style_base_url() {
                        let doc_base = self.document_base_url(self.id_of(self.n(n).owner_doc)).ok();
                        if doc_base.is_some_and(|cur| b != cur) {
                            e.attr_local(&markup5ever::local_name!("style"))
                                .map(|attr| Cow::Owned(crate::stylo::declarations::freeze_css_urls(attr, b)))
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some(style) = cascade_style {
                        attrs.push(RAttr {
                            name: Cow::Owned(QualName::new(None, STATE_NS.into(), "inline-declarations".into())),
                            value: style,
                            valueless: false,
                        });
                    }
                    // pyro: an `<img>` whose load never delays `load` (lazy, or let go from deferral by
                    // `loading` turning eager): the renderer does not wait for its request either.
                    if html && local == "img" && self.image_lazy(id) {
                        attrs.push(RAttr {
                            name: Cow::Owned(QualName::new(None, STATE_NS.into(), LAZY_IMAGE_ATTR.into())),
                            value: Cow::Borrowed(""),
                            valueless: true,
                        });
                    }
                    if let Some(href) = href {
                        attrs.push(RAttr { name: plain("href"), value: Cow::Owned(href), valueless: false });
                        attrs.push(RAttr { name: plain(SHEET_ATTRIBUTE), value: Cow::Owned(self.sheet_key(id)), valueless: false });
                        if let Some(policy) = self.sheet_policies.get(&n) {
                            attrs.push(RAttr {
                                name: plain(SHEET_POLICY_ATTRIBUTE),
                                value: Cow::Borrowed(policy),
                                valueless: false,
                            });
                        }
                    }
                    if let Some(source) = image_source {
                        attrs.push(RAttr { name: plain("src"), value: Cow::Borrowed(source), valueless: false });
                    }
                    if let Some(class) = smil_class {
                        attrs.push(RAttr { name: plain("class"), value: Cow::Owned(class), valueless: false });
                    }
                    if let Some(ty) = input_type {
                        if matches!(ty, InputType::Checkbox | InputType::Radio) {
                            if self.checked(id).unwrap_or(false) {
                                attrs.push(RAttr { name: plain("checked"), value: Cow::Borrowed(""), valueless: true });
                            }
                            // Their value is not displayed.
                            if let Some(v) = e.attr("value") {
                                attrs.push(RAttr { name: plain("value"), value: Cow::Borrowed(v), valueless: false });
                            }
                        } else if ty != InputType::File {
                            let v = self.value(id).unwrap_or_default();
                            let v = if ty == InputType::Password { "•".repeat(v.chars().count()) } else { v };
                            // pyro: and a button's empty label, which is still a line (blitz-dom's
                            // mutator), where the attribute says so.
                            let empty_label = matches!(ty, InputType::Button | InputType::Submit | InputType::Reset)
                                && e.attr("value").is_some();
                            if !v.is_empty() || empty_label {
                                attrs.push(RAttr { name: plain("value"), value: Cow::Owned(v), valueless: false });
                            }
                        }
                    }
                    if html && has_frames && matches!(local, "iframe" | "frame" | "object" | "embed") {
                        if let Some(frame) = self.frame_documents.get(&n) {
                            // pyro: only the index of its entry in the frame table (and the
                            // entry's version, so a new document loads again).
                            attrs.push(RAttr {
                                name: plain(FRAME_ATTRIBUTE),
                                value: Cow::Owned(format!(
                                    "{}:{}:{:016x}",
                                    self.snapshot_nonce(self.n(n).owner_doc),
                                    render_key(id),
                                    frame.version()
                                )),
                                valueless: false,
                            });
                        }
                    }
                    if html && local == "iframe" {
                        if let Some((width, height)) = self.frame_content_sizes.get(&n) {
                            attrs.push(RAttr {
                                name: plain("data-pyro-frame-content-size"),
                                value: Cow::Owned(format!("{width},{height}")),
                                valueless: false,
                            });
                        }
                    }
                    if html
                        && local == "select"
                        && scratch
                            .selected_options
                            .entry(n)
                            .or_insert_with(|| self.selected_options_idx(n).into_iter().collect())
                            .is_empty()
                    {
                        attrs.push(RAttr {
                            name: Cow::Owned(QualName::new(None, STATE_NS.into(), "no-selection".into())),
                            value: Cow::Borrowed(""),
                            valueless: true,
                        });
                    }
                    if html && local == "option" && self.option_selected_cached(n, &mut scratch.selected_options) {
                        attrs.push(RAttr { name: plain("selected"), value: Cow::Borrowed(""), valueless: true });
                    }
                    if let Some(states) = self.render_states_fast(n, has_global_state) {
                        attrs.push(RAttr {
                            name: Cow::Owned(QualName::new(None, STATE_NS.into(), "state".into())),
                            value: Cow::Owned(states),
                            valueless: false,
                        });
                    }
                    if has_custom_states {
                        if let Some(states) = self.render_custom_states(n) {
                            attrs.push(RAttr {
                                name: Cow::Owned(QualName::new(None, STATE_NS.into(), "custom-states".into())),
                                value: Cow::Owned(states),
                                valueless: false,
                            });
                        }
                    }
                    let marker = |name: &str| RAttr {
                        name: Cow::Owned(QualName::new(None, scratch.walk_state_ns.clone(), name.into())),
                        value: Cow::Borrowed(""),
                        valueless: true,
                    };
                    if slot_kids.as_ref().is_some_and(|(_, _, assigned)| *assigned) {
                        attrs.push(marker(ASSIGNED_SLOT_ATTR));
                    }
                    if has_svg_pans && e.name.ns == ns!(svg) && local == "svg" {
                        if let Some(&(tx, ty, scale)) = self.svg_pans.get(&n) {
                            attrs.push(RAttr {
                                name: Cow::Owned(QualName::new(None, STATE_NS.into(), SVG_PAN_ATTR.into())),
                                value: Cow::Owned(format!("{tx} {ty} {scale}")),
                                valueless: false,
                            });
                        }
                    }
                    // A light child of a shadow host (rendered under the slot it is assigned to).
                    // pyro: or of a `<details>` element (its user-agent shadow tree's slots).
                    let parent = self.n(n).parent;
                    if parent != NIL
                        && ((has_shadows
                            && self.n(parent).element().is_some_and(|p| p.shadow_root != NIL && !self.has_ua_shadow_idx(p.shadow_root)))
                            || self.renders_details_slots(parent))
                    {
                        let count = *scratch.light_counts.entry(parent).or_insert_with(|| {
                            let mut count = 0;
                            for child in self.child_idx_iter(parent).filter(|&c| self.n(c).is_element()) {
                                scratch.light_indices.insert(child, count);
                                count += 1;
                            }
                            count
                        });
                        let index = scratch.light_indices.get(&n).copied().unwrap_or(0);
                        attrs.push(RAttr {
                            name: Cow::Owned(QualName::new(None, STATE_NS.into(), LIGHT_INDEX_ATTR.into())),
                            value: Cow::Owned(format!("{index}/{count}")),
                            valueless: false,
                        });
                    }
                    // User-agent shadow roots render as if absent, except SVG `<use>` instances
                    // whose shadow tree provides SVG 2 selector isolation, style inheritance,
                    // `:hover`, and independent CSS animations/transitions.
                    let rendered_shadow = has_shadows
                        && e.shadow_root != NIL
                        && (!self.has_ua_shadow_idx(e.shadow_root) || (e.name.ns == ns!(svg) && local == "use"));
                    let details_slots = html && local == "details" && self.renders_details_slots(n);
                    if rendered_shadow || details_slots {
                        attrs.push(marker(SHADOW_HOST_ATTR));
                    }
                    // pyro: the engine's attributes first, then the page's that collide with none.
                    let doc = self.n(n).owner_doc;
                    let nonce_owned;
                    let nonce: &str = if doc == walk_doc {
                        &scratch.walk_nonce
                    } else {
                        nonce_owned = self.snapshot_nonce(doc);
                        &nonce_owned
                    };
                    if attrs.len() == page_end && opts.mark.is_none() {
                        let empty_ns = markup5ever::ns!();
                        attrs.retain(|a| page_attribute_allowed_slice(&a.name, &[], &empty_ns, None, nonce));
                    } else {
                        let state_ns_owned;
                        let own_state_ns: &str = if doc == walk_doc {
                            &scratch.walk_state_ns_str
                        } else {
                            state_ns_owned = state_ns(nonce);
                            &state_ns_owned
                        };
                        let own_state_atom = if doc == walk_doc {
                            scratch.walk_state_ns.clone()
                        } else {
                            markup5ever::Namespace::from(own_state_ns)
                        };
                        for a in attrs[page_end..].iter_mut() {
                            if a.name.ns == ns!() && a.name.local.starts_with(ENGINE_ATTRIBUTE_PREFIX) {
                                let renamed = engine_name(nonce, &a.name.local);
                                a.name = Cow::Owned(QualName::new(None, ns!(), renamed.into()));
                            } else if &*a.name.ns == STATE_NS {
                                // pyro: and its state in the nonce namespace ([`state_ns`]).
                                a.name = Cow::Owned(QualName::new(None, own_state_atom.clone(), a.name.local.clone()));
                            }
                        }
                        let mark_name = opts.mark.map(|(_, m)| m);
                        let mut write = 0usize;
                        for read in 0..page_end {
                            let allowed = {
                                let (page, engine_slice) = attrs.split_at(page_end);
                                page_attribute_allowed_slice(
                                    &page[read].name,
                                    engine_slice,
                                    &own_state_atom,
                                    mark_name,
                                    nonce,
                                )
                            };
                            if allowed {
                                if write != read {
                                    attrs.swap(write, read);
                                }
                                write += 1;
                            }
                        }
                        let engine_len = attrs.len() - page_end;
                        if write < page_end {
                            attrs.drain(write..page_end);
                        }
                        if engine_len > 0 {
                            attrs.rotate_right(engine_len);
                        }
                    }
                    let tag = if needs_tag { self.serialized_tag_cow(n) } else { Cow::Borrowed("") };
                    let void = html
                        && is_void(local)
                        && (!sink.preserves_void_children()
                            || self.n(n).first_child == NIL
                            || self.is_omitted_void_html(n, local));
                    sink.open(render_key(id), &tag, &e.name, attrs, mark == Some(n), void);
                    if single {
                        return;
                    }
                    if void {
                        continue;
                    }
                    if needs_tag {
                        scratch.tags.push(tag);
                    }
                    scratch.stack.push(Step::Close);
                    if is_script || childless {
                        continue;
                    }
                    if html && local == "style" {
                        let text = (opts.style_text)(id).unwrap_or_else(|| self.child_text_content(id).into_owned());
                        scratch.stack.push(Step::Synthetic(n, text, TextKind::Style));
                        continue;
                    }
                    // pyro: an SVG `<style>` whose type is not CSS has no sheet: the renderer gets it
                    // empty (an HTML one's text says so through `style_text`).
                    if local == "style" && e.name.ns == ns!(svg) && !Dom::style_type_is_css(e.attr("type")) {
                        continue;
                    }
                    if html && local == "textarea" {
                        scratch.stack.push(Step::Synthetic(n, self.value(id).unwrap_or_default(), TextKind::Textarea));
                        continue;
                    }
                    // pyro: a raw-text element's text is one stream to a parser: written whole (its
                    // text nodes joined), so an end tag split across nodes is seen and neutralised
                    // ([`raw_text_safe`]); element children would be text in a reparse anyway.
                    if html && matches!(local, "noembed" | "noframes") {
                        scratch.stack.push(Step::Synthetic(n, self.child_text_content(id).into_owned(), TextKind::Node));
                        continue;
                    }
                    if html && (matches!(local, "iframe" | "frame") || (local == "object" && has_frames && self.frame_documents.contains_key(&n))) {
                        continue;
                    }
                    if let Some((kids, kids_scope, _)) = slot_kids {
                        push_children(&mut scratch.stack, &kids, kids_scope);
                    } else if details_slots {
                        // pyro: its first `<summary>` in the summary slot, everything else in the
                        // content slot (Chromium's user-agent shadow tree for `<details>`).
                        let kids: Vec<u32> = self.child_idx_iter(n).collect();
                        let summary = kids.iter().copied().find(|&k| {
                            self.n(k).element().is_some_and(|c| c.is_html() && &*c.name.local == "summary")
                        });
                        let rest: Vec<u32> = kids.iter().copied().filter(|&k| Some(k) != summary).collect();
                        let key = render_key(id);
                        scratch.stack.push(Step::DetailsSlot(key | DETAILS_SUMMARY_SLOT_KEY | DETAILS_CONTENT_SLOT_KEY, true, rest, scope, None));
                        scratch.stack.push(Step::DetailsSlot(key | DETAILS_SUMMARY_SLOT_KEY, false, summary.into_iter().collect(), scope, summary.is_none().then_some(n)));
                    } else if rendered_shadow {
                        scratch.hosts.push((n, scope));
                        // pyro: its light `<style>` children no slot takes still style its tree scope:
                        // rendered after its shadow tree in a slot marked assigned (`<style>` boxes are
                        // `display: none`).
                        let styles: Vec<u32> = self
                            .child_idx_iter(n)
                            .filter(|&k| self.n(k).element().is_some_and(|c| c.is_html() && &*c.name.local == "style"))
                            .collect();
                        // (the shadow tree's slots looked up once for all of them)
                        let unassigned = if styles.is_empty() { styles } else { self.unassigned_children(n, styles) };
                        if !unassigned.is_empty() {
                            scratch.stack.push(Step::DetailsSlot(render_key(id) | UNASSIGNED_STYLE_SLOT_KEY, false, unassigned, scope, None));
                        }
                        self.push_adopted(&mut scratch.stack, opts, e.shadow_root, &mut emitted);
                        self.push_dom_children(&mut scratch.stack, e.shadow_root, scratch.hosts.len() - 1);
                    } else {
                        if n == root && self.n(n).parent != NIL {
                            self.push_adopted(&mut scratch.stack, opts, self.n(n).parent, &mut emitted);
                        }
                        self.push_dom_children(&mut scratch.stack, n, scope);
                        if n == root {
                            self.push_pi_sheets(&mut scratch.stack, opts, self.n(n).parent);
                        }
                    }
                }
            }
        }
    }

    /// Zero-copy fast path for in-place text and plain-element attribute changes since `since`.
    /// Returns `Some(changes)` when every change since `since` can be applied directly from `&Dom`
    /// without allocating `RenderDelta` / `DeltaOp` / cloned `String`s, or `None` to fall back
    /// to [`Dom::render_delta`] / [`Dom::render_tree`].
    fn is_plain_fast_element(&self, idx: u32) -> bool {
        let NodeKind::Element(ref e) = self.n(idx).kind else {
            return false;
        };
        let html = e.is_html();
        let svg = e.name.ns == ns!(svg);
        let mathml = e.name.ns == ns!(mathml);
        if !html && !svg && !mathml {
            return false;
        }
        let local: &str = &e.name.local;
        if html
            && matches!(
                local,
                "input"
                    | "textarea"
                    | "select"
                    | "option"
                    | "optgroup"
                    | "button"
                    | "fieldset"
                    | "form"
                    | "output"
                    | "progress"
                    | "link"
                    | "style"
                    | "iframe"
                    | "frame"
                    | "object"
                    | "embed"
                    | "img"
                    | "video"
                    | "template"
                    | "slot"
                    | "details"
                    | "dialog"
            )
        {
            return false;
        }
        if svg
            && (matches!(local, "script" | "style" | "image" | "feImage" | "use")
                || (local == "svg" && self.svg_pans.contains_key(&idx)))
        {
            return false;
        }
        if e.shadow_root != NIL {
            return false;
        }
        !(e.has_inline_style_backing()
            || self.style_attribute_blocked_idx(idx)
            || self.render_states(idx).is_some()
            || self.render_custom_states(idx).is_some()
            || e.attrs.iter().any(|a| {
                a.name.ns != ns!()
                    || &*a.name.local == "dir"
                    || &*a.name.local == "popover"
                    || str::eq_ignore_ascii_case(&a.name.local, "srcdoc")
                    || a.name.local.starts_with(ENGINE_ATTRIBUTE_PREFIX)
            }))
    }

    fn fast_ancestors_connected(&self, doc_idx: u32, mut cur: u32) -> Option<bool> {
        while cur != NIL {
            if cur == doc_idx {
                return Some(true);
            }
            if matches!(self.n(cur).kind, NodeKind::Fragment(ref f) if f.shadow.is_some()) {
                return None;
            }
            if self.has_auto_directionality(cur) {
                return None;
            }
            if let NodeKind::Element(e) = &self.n(cur).kind {
                if e.shadow_root != NIL {
                    return None;
                }
                let local: &str = &e.name.local;
                if e.is_html()
                    && matches!(
                        local,
                        "script"
                            | "noscript"
                            | "template"
                            | "iframe"
                            | "frame"
                            | "style"
                            | "textarea"
                            | "link"
                            | "slot"
                            | "details"
                            | "select"
                            | "option"
                            | "geolocation"
                            | "install"
                            | "usermedia"
                            | "camera"
                            | "microphone"
                    )
                {
                    return None;
                }
                if e.name.ns == ns!(svg) && matches!(local, "script" | "style") {
                    return None;
                }
            }
            cur = self.n(cur).parent;
        }
        Some(false)
    }

    pub fn fast_dom_changes(&self, doc: NodeId, since: u64) -> Option<Vec<FastDomChange<'_>>> {
        let d = self.check(doc).ok()?;
        if self.child_idx_iter(d).any(|c| self.is_xml_stylesheet_pi(c)) {
            return None;
        }
        let changes = self.changes_since(since)?;
        let cap = changes.size_hint().0;
        let mut out: Vec<FastDomChange<'_>> = Vec::with_capacity(cap);
        let mut seen = rustc_hash::FxHashSet::<u32>::default();
        let mut pending_removes = rustc_hash::FxHashMap::<u32, u32>::default();
        let mut replaced_parents = rustc_hash::FxHashMap::<u32, (usize, u32)>::default();
        let mut inserted_nodes = rustc_hash::FxHashSet::<u32>::default();
        for c in changes {
            match c {
                Change::Pseudo => {}
                Change::Text(idx) => {
                    if inserted_nodes.contains(&idx) {
                        return None;
                    }
                    if !seen.insert(idx) {
                        continue;
                    }
                    if !self.slot_live(idx) {
                        continue;
                    }
                    let NodeKind::Text(ref text) = self.n(idx).kind else {
                        return None;
                    };
                    if !self.fast_ancestors_connected(d, self.n(idx).parent)? {
                        continue;
                    }
                    out.push(FastDomChange::Text { key: render_key(self.id_of(idx)), text: text.as_str() });
                }
                Change::Attr(idx, _, _) => {
                    if !seen.insert(idx) {
                        continue;
                    }
                    if !self.slot_live(idx) {
                        continue;
                    }
                    let NodeKind::Element(ref e) = self.n(idx).kind else {
                        return None;
                    };
                    if !self.is_plain_fast_element(idx) {
                        return None;
                    }
                    if !self.fast_ancestors_connected(d, self.n(idx).parent)? {
                        continue;
                    }
                    out.push(FastDomChange::PlainElementAttrs {
                        key: render_key(self.id_of(idx)),
                        name: &e.name,
                        attrs: &e.attrs,
                    });
                }
                Change::Removed(p, old_t, sib) => {
                    if sib != NIL
                        || !self.slot_live(p)
                        || !self.slot_live(old_t)
                        || !matches!(self.n(old_t).kind, NodeKind::Text(_))
                        || !self.is_plain_fast_element(p)
                        || self.has_auto_directionality(p)
                        || !self.fast_ancestors_connected(d, self.n(p).parent)?
                        || pending_removes.insert(p, old_t).is_some()
                    {
                        return None;
                    }
                }
                Change::Inserted(p, new_t) => {
                    let Some(old_t) = pending_removes.remove(&p) else {
                        return None;
                    };
                    if old_t == new_t
                        || !self.slot_live(p)
                        || !self.slot_live(new_t)
                        || !self.is_plain_fast_element(p)
                        || self.has_auto_directionality(p)
                        || !self.fast_ancestors_connected(d, self.n(p).parent)?
                    {
                        return None;
                    }
                    let NodeKind::Text(ref text) = self.n(new_t).kind else {
                        return None;
                    };
                    inserted_nodes.insert(new_t);
                    let new_text_key = render_key(self.id_of(new_t));
                    if let Some((out_idx, expected_child)) = replaced_parents.get_mut(&p) {
                        *expected_child = new_t;
                        if let FastDomChange::ReplaceSingleText { new_text_key: k, text: t, .. } = &mut out[*out_idx] {
                            *k = new_text_key;
                            *t = text.as_str();
                        }
                    } else {
                        let out_idx = out.len();
                        out.push(FastDomChange::ReplaceSingleText {
                            parent_key: render_key(self.id_of(p)),
                            old_text_key: render_key(self.id_of(old_t)),
                            new_text_key,
                            text: text.as_str(),
                        });
                        replaced_parents.insert(p, (out_idx, new_t));
                    }
                }
                _ => return None,
            }
        }
        if !pending_removes.is_empty() {
            return None;
        }
        for (p, (_, expected_child)) in replaced_parents {
            let n = self.n(p);
            if n.first_child != expected_child || n.last_child != expected_child {
                return None;
            }
        }
        Some(out)
    }

    /// What changed in [`Dom::render_tree`] of `doc` since DOM version
    /// `since`, from the change journal: element attributes and text that
    /// changed in place, and the new render children of every node whose
    /// children changed, with the subtrees of those inserted. `None` when the
    /// journal does not cover `since` or a change needs the whole tree
    /// (unknown changes, shadow trees, `<textarea>`/`<link>`/frames, whose
    /// render content is not their DOM content). A change of a `<style>`'s
    /// content gives its sheet text.
    pub fn render_delta(&self, doc: NodeId, since: u64, opts: &RenderHtml<'_>) -> Option<RenderDelta> {
        self.render_delta_inner(doc, since, opts, false)
    }

    /// Like [`Dom::render_delta`], but when shadow roots exist elsewhere in the
    /// document, allows incremental light-DOM deltas as long as no mutated
    /// node, parent, or inserted subtree touches a shadow root or shadow host.
    pub fn render_delta_light(&self, doc: NodeId, since: u64, opts: &RenderHtml<'_>) -> Option<RenderDelta> {
        self.render_delta_inner(doc, since, opts, true)
    }

    fn render_delta_inner(&self, doc: NodeId, since: u64, opts: &RenderHtml<'_>, allow_shadow_light: bool) -> Option<RenderDelta> {
        let d = self.check(doc).ok()?;
        let has_shadows = self.shadow_root_count() != 0;
        // (User-agent shadow trees too: their nodes are not in the render tree.)
        if (!allow_shadow_light && has_shadows) || opts.mark.is_some() {
            return None;
        }
        // The sheets of `xml-stylesheet` instructions are rendered as `<style>`s in the document
        // element, which a delta of its children would not list (as adopted sheets): the whole tree.
        if self.child_idx_iter(d).any(|c| self.is_xml_stylesheet_pi(c)) {
            return None;
        }
        let changes = self.changes_since(since)?;
        let cap = changes.size_hint().0;
        let mut changed: Vec<u32> = Vec::with_capacity(cap);
        // Attribute-only textarea patches do not replace the synthetic value
        // child. A state change in the same interval must keep the fallback.
        let mut textarea_attributes = rustc_hash::FxHashMap::<u32, bool>::default();
        let is_textarea =
            |i| self.slot_live(i) && self.n(i).element().is_some_and(|e| e.is_html() && &*e.name.local == "textarea");
        let mut parents: Vec<u32> = Vec::with_capacity(cap.min(64));
        let mut inserted: rustc_hash::FxHashSet<u32> = rustc_hash::FxHashSet::default();
        let mut radio_removed_roots: rustc_hash::FxHashSet<u32> = rustc_hash::FxHashSet::default();
        for c in changes {
            match c {
                Change::Attr(i, hash, _) => {
                    // An SVG `<style>` whose `type` changed gains or loses its sheet, which is its
                    // text child in the render tree (the serializer leaves the text out of a
                    // non-CSS one, see `render_walk_from`): the element alone cannot say that.
                    if hash == crate::dom::attr_name_hash("type")
                        && self.slot_live(i)
                        && self.n(i).element().is_some_and(|e| e.name.ns == ns!(svg) && &*e.name.local == "style")
                    {
                        return None;
                    }
                    if is_textarea(i) {
                        textarea_attributes.entry(i).or_insert(true);
                    }
                    changed.push(i);
                }
                Change::State(i) | Change::Text(i) => {
                    if is_textarea(i) {
                        textarea_attributes.insert(i, false);
                    }
                    changed.push(i);
                }
                Change::Inserted(p, c) => {
                    parents.push(p);
                    inserted.insert(c);
                }
                Change::Removed(p, n, _) => {
                    parents.push(p);
                    // A removed radio leaves its group (the radios still in
                    // the document revalidate). Deduplicate per root so batch
                    // removal of R radios walks the root at most once.
                    if self.slot_live(n) && self.slot_live(p) {
                        let root = self.root_idx(p);
                        if !radio_removed_roots.contains(&root) {
                            let is_radio = |k: u32| {
                                self.n(k).element().is_some_and(|e| {
                                    e.is_html()
                                        && &*e.name.local == "input"
                                        && e.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("radio"))
                                })
                            };
                            let mut radio = false;
                            let mut k = n;
                            while k != NIL && !radio {
                                radio = is_radio(k);
                                k = self.following_in(k, n);
                            }
                            if radio {
                                radio_removed_roots.insert(root);
                            }
                        }
                    }
                }
                Change::Pseudo => {}
                Change::Unknown(_) => return None,
            }
        }
        for root in radio_removed_roots {
            let mut k = root;
            while k != NIL {
                if self.n(k).element().is_some_and(|e| {
                    e.is_html()
                        && &*e.name.local == "input"
                        && e.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("radio"))
                }) {
                    changed.push(k);
                }
                k = self.following_in(k, root);
            }
        }
        // Where a node is rendered: connected to `doc`, outside elements whose
        // children are not rendered. `Err`: in an element rendered specially.
        // Memoized per node so sibling batches don't walk to the root repeatedly.
        let mut rendered_cache: rustc_hash::FxHashMap<u32, Result<Option<bool>, ()>> = Default::default();
        let mut rendered_trail: Vec<u32> = Vec::with_capacity(16);
        let mut rendered = |start: u32| -> Result<Option<bool>, ()> {
            if let Some(&cached) = rendered_cache.get(&start) {
                return cached;
            }
            if !self.slot_live(start) {
                return Ok(Some(false));
            }
            rendered_trail.clear();
            let mut i = start;
            let res = loop {
                if let Some(&cached) = rendered_cache.get(&i) {
                    break cached;
                }
                if i == d {
                    break Ok(Some(true));
                }
                if has_shadows && matches!(self.n(i).kind, NodeKind::Fragment(ref f) if f.shadow.is_some()) {
                    break Ok(None);
                }
                if let NodeKind::Element(e) = &self.n(i).kind {
                    if has_shadows && e.shadow_root != NIL {
                        break Ok(None);
                    }
                    let local: &str = &e.name.local;
                    if e.is_html() && (is_childless_html(local) || self.is_omitted_void_html(i, local) || matches!(local, "script" | "iframe" | "frame")) {
                        break Ok(Some(false));
                    }
                    if e.is_html() && matches!(local, "style" | "textarea" | "link" | "slot") {
                        break Err(());
                    }
                    if e.name.ns == ns!(svg) && local == "script" {
                        break Ok(Some(false));
                    }
                }
                rendered_trail.push(i);
                let parent = self.n(i).parent;
                if parent == NIL {
                    break Ok(Some(false));
                }
                i = parent;
            };
            for &node in &rendered_trail {
                rendered_cache.insert(node, res);
            }
            res
        };
        // The `<style>` element `i` is or is in: its render content is its
        // sheet's text, its child text content, which only a change of its
        // own children replaces (nothing deeper in it is rendered).
        let style_owner = |mut i: u32| -> Option<u32> {
            while i != NIL && i != d {
                if let NodeKind::Element(e) = &self.n(i).kind {
                    if e.is_html() && &*e.name.local == "style" {
                        return Some(i);
                    }
                }
                i = self.n(i).parent;
            }
            None
        };
        let mut styles: Vec<u32> = Vec::new();
        // Nodes inside a subtree that is serialized whole (an inserted one).
        let has_inserted = !inserted.is_empty();
        let covered = |mut i: u32| {
            if !has_inserted {
                return false;
            }
            i = self.n(i).parent;
            while i != NIL && i != d {
                if inserted.contains(&i) {
                    return true;
                }
                i = self.n(i).parent;
            }
            false
        };
        if has_shadows {
            for &n in &inserted {
                if !self.slot_live(n) {
                    continue;
                }
                let mut k = n;
                while k != NIL {
                    if let NodeKind::Element(e) = &self.n(k).kind {
                        if e.shadow_root != NIL {
                            return None;
                        }
                    }
                    k = self.following_in(k, n);
                }
            }
        }
        parents.sort_unstable();
        parents.dedup();
        if opts.adopted.is_some()
            && parents.iter().any(|&p| p == d || self.n(p).parent == d)
        {
            return None;
        }
        let mut ops = Vec::with_capacity(parents.len() + changed.len());
        let mut seen = rustc_hash::FxHashSet::default();
        // Hoist walk scratch + TreeSink across all parents and changed nodes in this delta.
        let mut walk_scratch = RenderWalkScratch::new(self, d, false);
        let mut sink = TreeSink::default();
        for &p in &parents {
            // pyro: a `<details>` element whose children came or went renders them in its slots
            // again (its first `<summary>` may be another one): the whole tree. A change deeper in
            // it, or of its attributes (`open`), is a change of the nodes alone, which keep their
            // keys in the slots.
            let p_rendered = rendered(p);
            if p_rendered == Ok(Some(true)) && self.renders_details_slots(p) {
                return None;
            }
            match p_rendered {
                Ok(None) => return None,
                Err(()) => {
                    // A child of the `<style>` came or went; deeper in it,
                    // nothing rendered changed.
                    let owner = style_owner(p)?;
                    if owner == p {
                        styles.push(owner);
                    }
                    continue;
                }
                Ok(Some(false)) => continue,
                Ok(Some(true)) => {}
            }
            // An inserted node's children are in its own serialized subtree.
            if covered(p) || inserted.contains(&p) || !seen.insert(p) {
                continue;
            }
            let kids: Vec<u32> = self.child_idx_iter(p).filter(|&k| self.render_child(k)).collect();
            let fresh: Vec<u32> = kids.iter().copied().filter(|k| inserted.contains(k)).collect();
            sink.tree.nodes.clear();
            sink.tree.mark = None;
            sink.open.clear();
            if !fresh.is_empty() {
                self.render_walk_from_with(&fresh, opts, &mut sink, NIL, false, &mut walk_scratch);
            }
            ops.push(DeltaOp::Children {
                parent: (p != d).then(|| render_key(self.id_of(p))),
                kids: kids.iter().map(|&k| render_key(self.id_of(k))).collect(),
                nodes: std::mem::take(&mut sink.tree.nodes),
            });
        }
        // Validity is not local: a form or fieldset follows its controls,
        // and a required radio group spans its radios. The directionality of a
        // `dir=auto` element (or a `<bdi>`) follows its content.
        // Deduplicate ancestor climbs so 100 changed siblings walk to the root once.
        let mut dependents = Vec::new();
        let mut visited_state_anc: rustc_hash::FxHashSet<u32> = Default::default();
        let mut visited_dir_anc: rustc_hash::FxHashSet<u32> = Default::default();
        let is_radio = |e: &crate::node::ElementData| {
            e.is_html() && &*e.name.local == "input" && e.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("radio"))
        };
        for &i in changed.iter().chain(parents.iter()) {
            if !self.slot_live(i) {
                continue;
            }
            let mut cur = self.n(i).parent;
            while cur != NIL && visited_state_anc.insert(cur) {
                if let Some(e) = self.n(cur).element() {
                    if e.is_html() && matches!(&*e.name.local, "form" | "fieldset" | "select") {
                        dependents.push(cur);
                    }
                }
                cur = self.n(cur).parent;
            }
            if self.n(i).element().is_some_and(is_radio) {
                let root = self.root_idx(i);
                let mut n = root;
                while n != NIL {
                    if n != i && self.n(n).element().is_some_and(is_radio) {
                        dependents.push(n);
                    }
                    n = self.following_in(n, root);
                }
            }
            let mut k = i;
            while k != NIL && visited_dir_anc.insert(k) {
                if self.has_auto_directionality(k) {
                    dependents.push(k);
                }
                k = match &self.n(k).kind {
                    NodeKind::Fragment(f) if f.shadow.is_some() => f.host,
                    _ => self.n(k).parent,
                };
            }
        }
        // `state_dependents` starts above the node: a form, fieldset or select that gained or lost
        // a child follows it too (WPT pseudo-classes/valid-invalid: an invalid control appended to
        // an empty form).
        for &p in parents.iter() {
            let follows_children = self.slot_live(p)
                && self
                    .n(p)
                    .element()
                    .is_some_and(|e| e.is_html() && matches!(&*e.name.local, "form" | "fieldset" | "select"));
            if follows_children {
                dependents.push(p);
            }
        }
        // A fieldset, optgroup or select whose own attributes changed (`disabled`) can disable or
        // enable the controls and options inside it.
        for &i in changed.iter() {
            self.disabled_dependents(i, &mut dependents);
        }
        changed.extend(dependents);
        changed.sort_unstable();
        changed.dedup();
        for i in changed {
            // Removed since: nothing to render.
            if !self.slot_live(i) {
                continue;
            }
            // A `<style>`'s own attributes: the element (its text stays its
            // sheet's).
            let is_style = style_owner(i) == Some(i);
            // A frame's own attributes (its children are not rendered, it is).
            let is_frame = matches!(&self.n(i).kind, NodeKind::Element(e)
                if e.is_html() && (matches!(&*e.name.local, "iframe" | "frame")
                    || (matches!(&*e.name.local, "object" | "embed") && self.frame_documents.contains_key(&i))));
            // A script's, noscript's, template's or childless replaced/void element's own attributes
            // (`dir`, `class`): the element, which is rendered though its content is not.
            let is_childless = matches!(&self.n(i).kind, NodeKind::Element(e)
                if (e.is_html() && (is_childless_html(&e.name.local) || self.is_omitted_void_html(i, &e.name.local) || &*e.name.local == "script"))
                    || (e.name.ns == ns!(svg) && &*e.name.local == "script"));
            let own_attributes = is_style || is_frame || is_childless || textarea_attributes.get(&i) == Some(&true);
            let place =
                if own_attributes && self.n(i).parent != NIL { rendered(self.n(i).parent) } else { rendered(i) };
            match place {
                Ok(None) => return None,
                // Inside a `<style>`: its sheet text.
                Err(()) => match style_owner(i).filter(|&owner| owner != i) {
                    Some(owner) => {
                        // A child's data: the sheet text. Deeper: nothing
                        // rendered.
                        if self.n(i).parent == owner {
                            styles.push(owner);
                        }
                        continue;
                    }
                    None if covered(i) || inserted.contains(&i) => continue,
                    None => return None,
                },
                Ok(Some(false)) => continue,
                Ok(Some(true)) => {}
            }
            if covered(i) || inserted.contains(&i) {
                continue;
            }
            // The node alone: the walk stops at the first node it writes
            // (the node's own content, not its subtree).
            sink.tree.nodes.clear();
            sink.tree.mark = None;
            sink.open.clear();
            self.render_walk_from_with(&[i], opts, &mut sink, NIL, true, &mut walk_scratch);
            let Some(first) = sink.tree.nodes.pop() else { continue };
            if first.key != render_key(self.id_of(i)) {
                return None;
            }
            ops.push(DeltaOp::Node { key: first.key, kind: first.kind });
            if is_style {
                styles.push(i);
            }
        }
        // A `<style>` whose content changed: its sheet text (unless the
        // element itself is new, and serialized whole above).
        styles.sort_unstable();
        styles.dedup();
        for owner in styles {
            if covered(owner) || inserted.contains(&owner) {
                continue;
            }
            let parent = self.n(owner).parent;
            if parent == NIL {
                continue;
            }
            match rendered(parent) {
                Ok(Some(true)) => {}
                Ok(Some(false)) => continue,
                Ok(None) | Err(()) => return None,
            }
            let id = self.id_of(owner);
            let text = (opts.style_text)(id).unwrap_or_else(|| self.child_text_content(id).into_owned());
            ops.push(DeltaOp::Node { key: render_key(id) | SYNTHETIC_TEXT, kind: RenderNodeKind::Text(text) });
        }
        Some(RenderDelta { ops })
    }

    /// The `<style>` sheet text the render tree gives `owner` (see
    /// [`Dom::render_delta`]), as a delta op.
    pub fn render_style_text(&self, owner: NodeId, opts: &RenderHtml<'_>) -> Option<DeltaOp> {
        let e = self.node(owner).ok()?.element()?;
        if !(e.is_html() && &*e.name.local == "style") {
            return None;
        }
        let text = (opts.style_text)(owner).unwrap_or_else(|| self.child_text_content(owner).into_owned());
        Some(DeltaOp::Node { key: render_key(owner) | SYNTHETIC_TEXT, kind: RenderNodeKind::Text(text) })
    }

    /// The pseudo-class states of element `n` a renderer cannot derive from
    /// its markup (validity, placeholder shown, read-write, ...), as the
    /// space-separated value of the [`STATE_NS`] `state` attribute; `None`
    /// for elements without any.
    fn render_states(&self, n: u32) -> Option<String> {
        self.render_states_fast(n, self.has_any_global_render_state())
    }

    fn render_states_fast(&self, n: u32, has_global_state: bool) -> Option<String> {
        use crate::select::PseudoClass::*;
        let e = self.n(n).element()?;
        let local: &str = &e.name.local;
        let is_html = e.is_html();
        // Fast path for common non-control HTML elements when no rare global render state is active.
        if !has_global_state
            && is_html
            && e.flags == 0
            && matches!(
                local,
                "div" | "span" | "p" | "td" | "tr" | "th" | "li" | "ul" | "ol" | "a" | "table" | "tbody" | "thead"
                    | "tfoot" | "section" | "article" | "header" | "footer" | "nav" | "main" | "aside" | "h1" | "h2"
                    | "h3" | "h4" | "h5" | "h6" | "strong" | "em" | "b" | "i" | "small" | "code" | "pre" | "br" | "hr"
                    | "label" | "dt" | "dd" | "dl" | "figure" | "figcaption" | "blockquote" | "html" | "body" | "head"
                    | "meta" | "link" | "style" | "script" | "title" | "slot"
            )
        {
            let mut has_special_attr = false;
            for a in &e.attrs {
                if a.name.ns == ns!()
                    && matches!(&*a.name.local, "popover" | "contenteditable" | "dir")
                {
                    has_special_attr = true;
                    break;
                }
            }
            if !has_special_attr {
                return None;
            }
        }
        let control = matches!(local, "input" | "textarea" | "select" | "button" | "output");
        let kind = is_html
            && (control
                || matches!(
                    local,
                    "form"
                        | "fieldset"
                        | "option"
                        | "optgroup"
                        | "details"
                        | "dialog"
                        | "datalist"
                        | "progress"
                        | "menulist"
                        | "menuitem"
                        | "menuitemcheckbox"
                        | "menuitemradio"
                )
                || e.attr("popover").is_some()
                || (has_global_state
                    && (self.is_popover_showing_idx(n)
                        // An interest invoker and its target (any element) carry their state.
                        || self.is_interest_source_idx(n)
                        || self.is_interest_target_idx(n)
                        || self.is_granted_idx(n)
                        || self.is_xr_overlay_idx(n)
                        || self.is_animated_image_idx(n)
                        || self.is_tool_form_active_idx(n)
                        || self.is_tool_submit_active_idx(n)
                        || self.is_navigation_source_idx(n)))
                || e.flags & crate::node::element_flags::FORM_ASSOCIATED != 0);
        let editable = e.attr("contenteditable").is_some();
        // An image button (`<input type=image>`) is laid out like `<img>`:
        // its natural size travels the same way.
        // A `<video>` with known metadata reports its video size the same way.
        let is_image = local == "img"
            || local == "video"
            || local == "object"
            || (local == "input" && e.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("image")));
        let natural = (is_html && is_image).then(|| self.natural_size(self.id_of(n))).flatten();
        // The directionality of an element whose content decides it (`dir=auto`, `<bdi>`).
        let auto_dir = self.has_auto_directionality(n).then(|| self.directionality_idx(n));
        // A custom element not defined yet is not `:defined`.
        let undefined = !e.is_defined();
        // pyro: the scope of an active element-scoped view transition (`Dom::set_view_transition_scope`).
        let scope = if has_global_state { self.view_transition_scope_idx(n) } else { None };
        // pyro: a root whose view transition is active, and its types (`Dom::set_view_transition_active`).
        let vt_active = if has_global_state { self.view_transition_active_idx(n) } else { None };
        let fullscreen = has_global_state && self.is_fullscreen_idx(n);
        let picture_in_picture = has_global_state && self.is_picture_in_picture_idx(n);
        let is_media = is_html && matches!(local, "audio" | "video");
        if !kind && !editable && natural.is_none() && auto_dir.is_none() && !undefined && scope.is_none() && vt_active.is_none() && !fullscreen && !picture_in_picture && !is_media {
            return None;
        }
        let mut out = String::new();
        let push_state = |out: &mut String, s: &str| {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(s);
        };
        if undefined {
            out.push_str("undefined");
        }
        if let Some((w, h)) = natural {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&format!("natural={w},{h}"));
        }
        if let Some(dir) = auto_dir {
            push_state(
                &mut out,
                match dir {
                    crate::direction::Direction::Ltr => "dir=ltr",
                    crate::direction::Direction::Rtl => "dir=rtl",
                },
            );
        }
        // Mutually exclusive & tag-gated pseudo-class checks to avoid redundant constraint
        // validation / descendant walks and global-table probes on every form control.
        let form_or_ctrl = is_html
            && (control
                || matches!(local, "form" | "fieldset")
                || e.flags & crate::node::element_flags::FORM_ASSOCIATED != 0);
        if form_or_ctrl {
            let mut is_valid = false;
            let mut is_invalid = false;
            if self.matches_state(n, &Valid) {
                is_valid = true;
                push_state(&mut out, "valid");
            } else if self.matches_state(n, &Invalid) {
                is_invalid = true;
                push_state(&mut out, "invalid");
            }
            if local == "input" || local == "progress" {
                if self.matches_state(n, &Indeterminate) {
                    push_state(&mut out, "indeterminate");
                }
            }
            if matches!(local, "input" | "textarea" | "select") {
                if self.matches_state(n, &Required) {
                    push_state(&mut out, "required");
                } else if self.matches_state(n, &Optional) {
                    push_state(&mut out, "optional");
                }
            }
            if matches!(local, "input" | "textarea") {
                if self.matches_state(n, &PlaceholderShown) {
                    push_state(&mut out, "placeholder-shown");
                }
            }
            if local == "input" {
                if self.matches_state(n, &InRange) {
                    push_state(&mut out, "in-range");
                } else if self.matches_state(n, &OutOfRange) {
                    push_state(&mut out, "out-of-range");
                }
            }
            if e.control().is_some_and(|c| c.user_validity) {
                if is_valid {
                    push_state(&mut out, "user-valid");
                } else if is_invalid {
                    push_state(&mut out, "user-invalid");
                }
            }
        } else if is_html && local == "progress" && self.matches_state(n, &Indeterminate) {
            push_state(&mut out, "indeterminate");
        }
        if editable || (is_html && matches!(local, "input" | "textarea")) {
            if self.matches_state(n, &ReadWrite) {
                push_state(&mut out, "read-write");
            }
        }
        if is_html
            && (matches!(local, "input" | "button" | "option" | "menuitemcheckbox" | "menuitemradio")
                || e.flags & crate::node::element_flags::FORM_ASSOCIATED != 0)
            && self.matches_state(n, &Default)
        {
            push_state(&mut out, "default");
        }
        if is_html && matches!(local, "details" | "dialog" | "select" | "input" | "menuitem") {
            if self.matches_state(n, &Open) {
                push_state(&mut out, "open");
            }
        }
        if has_global_state {
            for (pc, name) in [
                (Modal, "modal"),
                (PopoverOpen, "popover-open"),
                (InterestSource, "interest-source"),
                (InterestTarget, "interest-target"),
                (Granted, "granted"),
                (XrOverlay, "xr-overlay"),
                (AnimatedImage, "animated-image"),
                (ToolFormActive, "tool-form-active"),
                (ToolSubmitActive, "tool-submit-active"),
                (Filtered, "filtered"),
                (ActiveOption, "active-option"),
                (NavigationSource, "navigation-source"),
            ] {
                if self.matches_state(n, &pc) {
                    push_state(&mut out, name);
                }
            }
        }
        // `:enabled`/`:disabled` with what Blitz cannot derive from the element alone: options
        // and optgroups, fieldsets, and controls a disabled fieldset or optgroup disables.
        if is_html
            && (control
                || matches!(local, "fieldset" | "option" | "optgroup")
                || e.flags & crate::node::element_flags::FORM_ASSOCIATED != 0)
        {
            if self.matches_state(n, &Enabled) {
                push_state(&mut out, "enabled");
            } else if self.matches_state(n, &Disabled) {
                push_state(&mut out, "disabled");
            }
        }
        // pyro: a dialog in the top layer, modal or kept there for its `overlay` transition: the
        // UA sheet lays it out as a modal dialog (`:-moz-topmost-modal`).
        if has_global_state && self.is_dialog_in_top_layer_idx(n) {
            push_state(&mut out, "dialog-in-top-layer");
        }
        if fullscreen {
            if !out.is_empty() {
                out.push(' ');
            }
            // `:modal` matches an element in fullscreen too.
            out.push_str("fullscreen modal");
        }
        if picture_in_picture {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str("picture-in-picture");
        }
        if is_media {
            let ms = self.media_css_state(self.id_of(n));
            for (on, name) in [
                (ms.paused, "media-paused"),
                (ms.seeking, "media-seeking"),
                (ms.buffering, "media-buffering"),
                (ms.stalled, "media-stalled"),
                (self.matches_media_muted_idx(n), "media-muted"),
            ] {
                if on {
                    if !out.is_empty() {
                        out.push(' ');
                    }
                    out.push_str(name);
                }
            }
        }
        if let Some(contained) = scope {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(if contained { "view-transition-scope view-transition-contain" } else { "view-transition-scope" });
        }
        fn push_percent_encoded(out: &mut String, s: &str) {
            for b in s.bytes() {
                if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
                    out.push(b as char);
                } else {
                    let _ = std::fmt::Write::write_fmt(out, format_args!("%{b:02X}"));
                }
            }
        }
        if let Some(types) = vt_active {
            if !out.is_empty() {
                out.push(' ');
            }
            // `vt-types=` lists the types percent-encoded (a type may hold whitespace or a comma),
            // comma-separated; blitz-dom's `:active-view-transition-type()` compares the encoded form.
            out.push_str("view-transition-active vt-types=");
            for (k, ty) in types.iter().enumerate() {
                if k != 0 {
                    out.push(',');
                }
                push_percent_encoded(&mut out, ty);
            }
        }
        // The top layer's paint order: renderers paint these elements above
        // the document by rank (one empty check without a top layer).
        if let Some(rank) = self.top_layer_rank(self.id_of(n)) {
            if !out.is_empty() {
                out.push(' ');
            }
            let _ = std::fmt::Write::write_fmt(&mut out, format_args!("top-layer={rank}"));
        }
        if let Some((_, anchor, msg)) = &self.validation_bubble {
            if *anchor == self.id_of(n) {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str("validation-bubble=");
                push_percent_encoded(&mut out, msg);
            }
        }
        (!out.is_empty()).then_some(out)
    }

    /// The elements inside a fieldset, optgroup or select `i` whose `:enabled`/`:disabled` state
    /// token follows its `disabled` attribute (the controls, options and nested fieldsets).
    fn disabled_dependents(&self, i: u32, out: &mut Vec<u32>) {
        if !self.slot_live(i) || !matches!(self.html_local(i).map(|l| &**l), Some("fieldset" | "optgroup" | "select")) {
            return;
        }
        let mut n = self.n(i).first_child;
        while n != NIL {
            if self.is_form_control_idx(n) || self.is_face_idx(n) {
                out.push(n);
            }
            n = self.following_in(n, i);
        }
    }

    /// Whether child `k` appears in the render tree (as itself).
    fn render_child(&self, k: u32) -> bool {
        match &self.n(k).kind {
            NodeKind::Text(_) | NodeKind::CData(_) => true,
            // pyro: every element, `<noscript>` and `<template>` included (without their content).
            NodeKind::Element(_) => true,
            _ => false,
        }
    }

    /// Whether `slot` is the slot its shadow root assigns the nodes named `name` to (DOM "find a
    /// slot"): the first slot of that name in tree order, in a root that assigns by name. A
    /// `slotAssignment: "manual"` root assigns none (`HTMLSlotElement.assign()` holds no state
    /// yet, as `Dom::find_slot`): its slots render their fallback content.
    fn takes_assignment(&self, slot: u32, name: &str) -> bool {
        let root = self.root_idx(slot);
        match &self.n(root).kind {
            NodeKind::Fragment(f) if f.shadow.is_some() && f.flags & crate::node::shadow_flags::MANUAL_SLOTS == 0 => {
                self.find_named_slot_cached(root, name) == Some(slot)
            }
            _ => false,
        }
    }

    /// Whether `slot`'s shadow root assigns its slots manually (`HTMLSlotElement.assign()`).
    fn assigns_manually(&self, slot: u32) -> bool {
        matches!(&self.n(self.root_idx(slot)).kind,
            NodeKind::Fragment(f) if f.shadow.is_some() && f.flags & crate::node::shadow_flags::MANUAL_SLOTS != 0)
    }
}

/// The render key of the `n`th adopted sheet rendered: bit 62 marks it
/// apart from node keys. Keys follow the rendering order (not the sheet), so
/// a reordered list changes the texts of the same elements: the renderer
/// cascades its sheets in the order it made their elements.
fn adopted_key(n: usize) -> u64 {
    (1 << 62) | n as u64
}

impl Dom {
    fn push_dom_children(&self, stack: &mut Vec<Step>, parent: u32, scope: Scope) {
        let mut c = self.n(parent).last_child;
        while c != NIL {
            stack.push(Step::Enter(c, scope));
            c = self.n(c).prev;
        }
    }

    /// pyro: whether element `n` is a `<details>` element the render tree gives its user-agent
    /// shadow tree (its slots: `Step::DetailsSlot`): an HTML one that is no shadow host itself.
    fn renders_details_slots(&self, n: u32) -> bool {
        self.n(n).element().is_some_and(|e| {
            e.is_html() && &*e.name.local == "details" && (e.shadow_root == NIL || self.has_ua_shadow_idx(e.shadow_root))
        })
    }
}

fn push_children(stack: &mut Vec<Step>, kids: &[u32], scope: Scope) {
    stack.extend(kids.iter().copied().rev().map(|k| Step::Enter(k, scope)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_dom_changes_broadened_svg_and_plain_html_and_safety_guards() {
        let dom = std::rc::Rc::new(std::cell::RefCell::new(Dom::new()));
        let doc = crate::parse::parse_html_unsafe(
            &dom,
            "<!doctype html><html><body>\
            <label id=\"l\">hi</label>\
            <meter id=\"m\" value=\"0.5\"></meter>\
            <svg><rect id=\"r\" width=\"10\"/><image id=\"img\" href=\"a.png\"/><style id=\"st\"></style></svg>\
            <div id=\"d\"></div>\
            </body></html>",
        );

        let mut dom = dom.borrow_mut();
        let label = dom.get_element_by_id(doc, "l").unwrap().unwrap();
        let meter = dom.get_element_by_id(doc, "m").unwrap().unwrap();
        let rect = dom.get_element_by_id(doc, "r").unwrap().unwrap();
        let svg_img = dom.get_element_by_id(doc, "img").unwrap().unwrap();
        let svg_style = dom.get_element_by_id(doc, "st").unwrap().unwrap();
        let div = dom.get_element_by_id(doc, "d").unwrap().unwrap();

        let v0 = dom.version();
        dom.set_attribute(label, "for", "x").unwrap();
        dom.set_attribute(meter, "value", "0.8").unwrap();
        dom.set_attribute(rect, "width", "20").unwrap();
        let fast = dom.fast_dom_changes(doc, v0).expect("label, meter, and svg rect should use fast path");
        assert_eq!(fast.len(), 3);
        assert!(matches!(fast[0], FastDomChange::PlainElementAttrs { key, .. } if key == render_key(label)));
        assert!(matches!(fast[1], FastDomChange::PlainElementAttrs { key, .. } if key == render_key(meter)));
        assert!(matches!(fast[2], FastDomChange::PlainElementAttrs { key, .. } if key == render_key(rect)));

        let v1 = dom.version();
        dom.set_attribute(svg_img, "href", "b.png").unwrap();
        assert!(dom.fast_dom_changes(doc, v1).is_none(), "svg <image> must fall back");

        let v2 = dom.version();
        dom.set_attribute(svg_style, "type", "text/plain").unwrap();
        assert!(dom.fast_dom_changes(doc, v2).is_none(), "svg <style> must fall back");

        let v3 = dom.version();
        dom.set_attribute(div, "srcdoc", "<p>x</p>").unwrap();
        assert!(dom.fast_dom_changes(doc, v3).is_none(), "srcdoc attribute must fall back");
    }
}
