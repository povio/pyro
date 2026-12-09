//! Node storage types. Nodes live in a `Dom` arena slot and are addressed by
//! `NodeId` (slot index + generation) so stale handles are detected instead of
//! aliasing reused memory.

use markup5ever::{local_name, LocalName, Namespace, Prefix, QualName};

pub(crate) const NIL: u32 = u32::MAX;

/// Handle to a node inside one `Dom` store. Copyable; validity is checked on
/// every access via the generation counter.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId {
    pub(crate) idx: u32,
    pub(crate) gen: u32,
}

impl NodeId {
    /// Raw slot index; stable for the node's lifetime, reused after collection.
    pub fn index(self) -> u32 {
        self.idx
    }
    pub fn generation(self) -> u32 {
        self.gen
    }
}

/// DOM `Node.nodeType` values.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum NodeType {
    Element = 1,
    Attribute = 2,
    Text = 3,
    CDataSection = 4,
    ProcessingInstruction = 7,
    Comment = 8,
    Document = 9,
    DocumentType = 10,
    DocumentFragment = 11,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum QuirksMode {
    NoQuirks,
    LimitedQuirks,
    Quirks,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DocumentKind {
    Html,
    Xml,
}

/// Registry associated with an element, shadow root, or document. Default
/// identifies the node document's global registry, including after adoption.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum RegistryAssociation {
    Default,
    Null,
    Scoped(u64),
}

impl RegistryAssociation {
    pub(crate) fn effective_global(self) -> Self {
        if self == Self::Default { Self::Default } else { Self::Null }
    }
}

/// Definition used to construct a custom element. Unlike the node's registry
/// association this remains fixed when its owner document changes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CustomDefinitionOwner {
    pub page: u64,
    pub realm: u64,
    pub registry: RegistryAssociation,
}

#[derive(Debug)]
pub struct DocumentData {
    pub(crate) has_global_registry: bool,
    pub(crate) preferred_sheet_name: Option<Box<str>>,
    pub raster_budget: pyro_raster::PageRasters,
    pub kind: DocumentKind,
    /// When true, JS wraps this document as `Document` rather than `XMLDocument`
    /// (HTML `DOMParser.parseFromString` for XML types).
    pub plain_interface: bool,
    pub quirks: QuirksMode,
    pub content_type: Box<str>,
    /// Encoding name (`document.characterSet`).
    pub charset: &'static str,
    pub url: Box<str>,
    /// `url` parsed, made on first use (`Dom::document_url_parsed`) and
    /// reset when the URL changes; `None` inside when it does not parse.
    pub(crate) parsed_url: std::cell::OnceCell<Option<url::Url>>,
    /// Embedder-supplied inherited base for initial blank/srcdoc documents.
    pub(crate) base_url: Option<Box<str>>,
    /// Resolved first `<base href>`, computed on demand and reset when a
    /// `<base>` enters or leaves the document tree, a connected one's `href`
    /// changes, or the fallback base URL changes.
    pub(crate) html_base: std::cell::OnceCell<Option<Box<str>>>,
    /// The URL's fragment, percent-decoded, as an id (`:target`); `None`
    /// without one (or when it does not decode to UTF-8).
    pub(crate) url_target: Option<Atom>,
    /// Node index of the element matched by a URL text directive (`:~:text=...`), if any (`:target`).
    pub(crate) text_target: Option<u32>,
    /// Container `<iframe>`/`<frame>` `marginwidth`/`marginheight` pixel lengths (HTML § 15.3.1).
    pub(crate) frame_margins: (Option<f32>, Option<f32>),
    /// Container `<iframe>`/`<frame>` `scrolling="no"` suppresses viewport scrollbars.
    pub(crate) frame_scrolling_disabled: bool,
    /// Elements of the document tree by id (`getElementById`) and labels
    /// by `for`.
    pub(crate) ids: crate::tree_scope::ScopeIndex,
    /// Owner of `<template>` contents created while parsing this document.
    pub(crate) inert_doc: u32,
    /// HTML "scripting is enabled" for the nodes of this document: it has a
    /// browsing context whose sandbox allows scripts. The embedder sets it
    /// (`Dom::set_document_scripting`); documents made by script, by
    /// DOMParser or XHR, clones and template contents owners keep it off.
    /// The fragment parser and the fragment serializer read it (`noscript`).
    pub(crate) scripting: bool,
    /// Number of live nodes (including itself) whose owner document is this.
    pub(crate) owned: u32,
    /// How many of those nodes have an external reference (`Node::ext_refs`
    /// above zero). While it is not zero the document cannot be collected,
    /// which `Dom::collect_garbage` then knows without walking its tree: a
    /// page's wrappers die in many small batches after a navigation, and each
    /// batch otherwise cost a walk of the whole old document.
    pub(crate) held: u32,
    /// Set while a browsing context (window) displays this document. Such a
    /// document and its tree are never collected.
    pub active: bool,
    /// HTML "allow declarative shadow roots": documents displayed in a
    /// browsing context and `parseHTMLUnsafe`, not DOMParser or XHR.
    pub(crate) allow_declarative_shadow_roots: bool,
    /// The temporary document the HTML fragment parsing algorithm builds
    /// in. It is not connected (nothing observes its tree as such), so its
    /// nodes get no tree flags and its ids no map: the parsed nodes leave
    /// it without a traversal and enter their real tree scope once.
    pub(crate) fragment_parse_host: bool,
    /// Focused element (NIL = none, i.e. body is the active element).
    pub(crate) focused: u32,
    /// Element under the (virtual) pointer for :hover.
    pub(crate) hovered: u32,
    /// Pseudo-element tag (`snapshot::pseudo_render_key`) on `hovered`, if any.
    pub(crate) hovered_pseudo: Option<u8>,
    /// Element being activated (a primary press or Space on it) for
    /// `:active`, which also matches its shadow-including ancestors.
    pub(crate) activated: u32,
    /// `activated` is a keyboard activation (Space held on a button): only that element is
    /// `:active`, not its ancestors (Blink `Element::SetActive` without the hover/active chain).
    pub(crate) activated_alone: bool,
    /// The focused element matches `:focus-visible` (Chrome's heuristics,
    /// decided by the bindings when focus moves).
    pub(crate) focus_visible: bool,
    /// The element `focus({focusVisible: false})` focused: it does not match `:focus-visible`
    /// even when it takes typed text (HTML focusing steps, `FocusOptions.focusVisible`).
    pub(crate) focus_visible_off: u32,
    /// The focused element holds the focus for its `::scroll-marker-group` (a marker of it in tabs
    /// mode was pressed or tabbed to), whether that focus shows its ring: the active marker has
    /// `:focus`. Ends when the focused element changes.
    pub(crate) marker_focus: Option<bool>,
    /// HTML `document.designMode` is "on": the whole document is editable.
    pub(crate) design_mode: bool,
    /// The editing commands' CSS styling flag and default single-line container.
    pub style_with_css: bool,
    pub default_paragraph_separator: &'static str,
    /// The document element (first element child), its first HTML `head`
    /// child and its first HTML `body` or `frameset` child; NIL for none.
    /// Kept by `tree_linked`/`tree_unlinking`, which every link and unlink
    /// passes, so `document.body` is one load, not two child-list walks.
    pub(crate) document_element: u32,
    pub(crate) head: u32,
    pub(crate) body: u32,
    /// The viewport `<meta>` this document processed last
    /// (`Dom::viewport_meta`).
    pub(crate) viewport_meta: Option<crate::viewport_meta::MetaViewport>,
    /// The referrer policy the last processed `<meta name=referrer>` gave
    /// the document (`Dom::meta_referrer_policy`).
    pub(crate) meta_referrer_policy: Option<&'static str>,
    pub(crate) header_referrer_policy: Option<&'static str>,
    pub(crate) layout_client: Option<(String, std::sync::Weak<crate::geometry::SubresourceBodies>)>,
    /// A `<meta name="responsive-embedded-sizing">` was processed before the document had a body: an
    /// iframe of `frame-sizing: content-height` showing it takes its content's height (css-sizing-4
    /// responsive iframes; `Dom::is_responsively_embedded`).
    pub(crate) responsive_embedded: bool,
    /// The `content` of that `<meta>` (its `allow-origins=` list: the embedders that may take the
    /// document's size; `Dom::responsive_embedding_policy`).
    pub(crate) responsive_embedding_policy: Option<Box<str>>,
    /// The language its response's `Content-Language` header gave
    /// (`Dom::set_content_language`): the last fallback of `:lang()`.
    pub(crate) content_language: Option<Box<str>>,
    /// HTML's pragma-set default language: the last `<meta http-equiv="content-language">`
    /// processed (inserted into the document); removing that element keeps it.
    pub(crate) pragma_language: Option<Box<str>>,
    /// The `<meta http-equiv="Accept-CH">` (`false`) and `<meta http-equiv="Delegate-CH">` (`true`)
    /// elements the document's parser inserted (or its preload scan found) and their `content`, in
    /// order, at most 16 (`Dom::client_hint_metas`). Script-inserted ones are not trusted and not here.
    pub(crate) client_hint_metas: Vec<(bool, Box<str>)>,
    /// What the preload scanner found in markup the parser had not reached: provisional, they count
    /// only until the parser reaches `<body>` (then only the ones it inserted itself stand).
    pub(crate) scanned_client_hint_metas: Vec<(bool, Box<str>)>,
    /// Permissions-Policy `vertical-scroll` is disabled for this document.
    pub(crate) vertical_scroll_disabled: bool,
}

#[derive(Debug, Clone)]
pub struct PiData {
    pub target: Box<str>,
    pub data: String,
}

/// Parse ProcessingInstruction pseudo-attributes for both DOM access and HTML content patching.
pub fn parse_pi_attributes(data: &str) -> Option<Vec<(String, String)>> {
    let mut out: Vec<(String, String)> = Vec::new();
    // Names seen, for the duplicate check: a scan of `out` is quadratic in their number.
    let mut seen: rustc_hash::FxHashSet<&str> = rustc_hash::FxHashSet::default();
    let mut rest = data.trim_start_matches(|c: char| c.is_ascii_whitespace());
    while !rest.is_empty() {
        let end = rest.find(|c: char| c.is_ascii_whitespace() || matches!(c, '=' | '>' | '/'))?;
        let (name, tail) = rest.split_at(end);
        if name.is_empty() {
            return None;
        }
        let tail = tail.trim_start_matches(|c: char| c.is_ascii_whitespace()).strip_prefix('=')?;
        let tail = tail.trim_start_matches(|c: char| c.is_ascii_whitespace());
        let quote = tail.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let close = tail[1..].find(quote)? + 1;
        let value = decode_char_refs(&tail[1..close]);
        if seen.insert(name) {
            out.push((name.to_owned(), value));
        }
        rest = &tail[close + 1..];
        if !rest.is_empty() && !rest.starts_with(|c: char| c.is_ascii_whitespace()) {
            return None;
        }
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
    }
    Some(out)
}

/// Decodes the character references an attribute serialization writes (`&amp;`, `&quot;`,
/// `&lt;`, `&gt;`, `&nbsp;`, `&apos;`, numeric ones); others stay as written.
fn decode_char_refs(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        // The longest reference this decodes is 11 bytes (`&#x10FFFF;` is 10): searching the whole
        // remainder for each `&` made a run of them quadratic (a page can hand this 8 MiB).
        let Some(semi) = rest.as_bytes().iter().take(11).position(|&b| b == b';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "quot" => Some('"'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "nbsp" => Some('\u{a0}'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .map(|h| u32::from_str_radix(h, 16))
                .or_else(|| entity.strip_prefix('#').map(|d| d.parse::<u32>()))
                .and_then(|r| r.ok())
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[derive(Debug)]
pub struct DoctypeData {
    pub name: Box<str>,
    pub public_id: Box<str>,
    pub system_id: Box<str>,
}

#[derive(Debug, Clone)]
pub struct Attr {
    pub name: QualName,
    pub value: Box<str>,
}

impl Attr {
    /// Qualified name as exposed by `Attr.name` / `getAttributeNames()`.
    pub fn qualified_name(&self) -> String {
        match &self.name.prefix {
            Some(p) if !p.is_empty() => format!("{}:{}", p, self.name.local),
            _ => self.name.local.to_string(),
        }
    }
}

/// An `Attr` node: an attribute seen as a node (`getAttributeNode`,
/// `createAttribute`). While `owner` is set the element's attribute list holds
/// the value; `value` is the value of a detached one.
#[derive(Debug, Clone)]
pub struct AttrNodeData {
    pub name: QualName,
    pub(crate) value: String,
    /// Element this attribute belongs to; NIL while detached.
    pub(crate) owner: u32,
}

impl AttrNodeData {
    /// Qualified name (`Attr.name`).
    pub fn qualified_name(&self) -> String {
        match &self.name.prefix {
            Some(p) if !p.is_empty() => format!("{}:{}", p, self.name.local),
            _ => self.name.local.to_string(),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ShadowRootMode {
    Open,
    Closed,
}

#[derive(Debug)]
pub struct FragmentData {
    /// Template element (for template contents) or shadow host; NIL otherwise.
    pub(crate) host: u32,
    pub(crate) shadow: Option<ShadowRootMode>,
    /// `shadow_flags` of a shadow root.
    pub(crate) flags: u8,
    /// The ID designated by this shadow root, including an explicitly empty ID.
    pub(crate) reference_target: Option<LocalName>,
    /// A shadow root's elements by id and labels by `for`, made when the
    /// first enters it.
    pub(crate) ids: Option<Box<crate::tree_scope::ScopeIndex>>,
}

impl FragmentData {
    pub(crate) fn new(host: u32, shadow: Option<ShadowRootMode>, flags: u8) -> Self {
        let ids = shadow.map(|_| Box::default());
        FragmentData { host, shadow, flags, reference_target: None, ids }
    }
}

/// Shadow root state (`attachShadow` init dictionary, HTML `shadowroot*`
/// attributes and DOM's "declarative").
pub mod shadow_flags {
    pub const CLONABLE: u8 = 1;
    pub const SERIALIZABLE: u8 = 2;
    pub const DELEGATES_FOCUS: u8 = 4;
    /// `slotAssignment: "manual"`.
    pub const MANUAL_SLOTS: u8 = 8;
    /// Made by the parser and not yet claimed by `attachShadow`.
    pub const DECLARATIVE: u8 = 16;
    /// "Available to element internals": attached while the host was a
    /// custom element (state "precustomized" or "custom"), so
    /// `ElementInternals.shadowRoot` returns it.
    pub const AVAILABLE_TO_INTERNALS: u8 = 32;
    /// A user-agent shadow root (an SVG `<use>` instance): not rendered (the
    /// renderer resolves `<use>` itself) and not reachable from script.
    pub const USER_AGENT: u8 = 64;
    pub const KEEP_REGISTRY_NULL: u8 = 128;
}

/// Mutable form-control state that is not reflected in attributes.
#[derive(Debug, Default, Clone)]
pub struct ControlState {
    /// Current value; `None` means "use default value" (value attribute / text).
    pub value: Option<String>,
    pub dirty_value: bool,
    pub checked: Option<bool>,
    pub dirty_checked: bool,
    pub indeterminate: bool,
    /// Selection in UTF-16 code units (start, end).
    pub selection: (u32, u32),
    /// Selection explicitly set (otherwise caret sits at the end of value).
    pub selection_set: bool,
    /// Monotonic counter bumped on every `set_selection_range` call (even when the endpoints match).
    pub selection_generation: u32,
    /// Selection direction script gave (`true`: backward), with the
    /// selection it was given for: any other selection has direction "none".
    pub(crate) selection_direction: Option<(bool, (u32, u32))>,
    /// Value changed by user editing (enables tooLong/tooShort).
    pub user_edited: bool,
    /// The user edited the value since the control got focus (or since its
    /// last `change`): only then does blurring it fire `change`.
    pub edited_since_focus: bool,
    /// HTML "user validity": the user committed a change, or a submission
    /// validated the form (`:user-valid` / `:user-invalid`); reset clears it.
    pub user_validity: bool,
    /// `setCustomValidity` message.
    pub custom_validity: Option<String>,
    /// `<option>` selectedness when explicitly set.
    pub selected: Option<bool>,
    /// `<option>`: `selected` was set without the dirtiness (the `Option()`
    /// constructor), so a change of the `selected` attribute still sets the
    /// selectedness (`selected` back to `None`).
    pub(crate) selected_clean: bool,
    /// `<select>`: script deselected every option (`selectedIndex = -1`) of
    /// this list of options, so none is selected by default until an option
    /// is inserted, removed or selected.
    pub(crate) no_selection: Option<Box<[u32]>>,
    /// `<select>`: the option its selectedcontent elements were last filled
    /// from (`Some(NIL)`: emptied; `None`: never filled), so an update that
    /// leaves the selected option as it was mutates nothing.
    pub(crate) selectedcontent_option: Option<u32>,
    /// `<select>`: a connected `<option>` was inserted; its post-connection
    /// step (or a `<selectedcontent>`'s) updates selectedcontent once and
    /// clears this.
    pub(crate) pending_selectedcontent_update: bool,
    /// `<select>`: a microtask update is queued (`run_selectedcontent_updates`);
    /// a synchronous `update_select_selectedcontent` clears this so the
    /// queued microtask becomes a no-op, and a newly inserted `<selectedcontent>`
    /// leaves its initial fill to the queued microtask.
    pub(crate) queued_selectedcontent_update: bool,
    /// `<output>`: its "default value override" (`None`: its default value is its descendant
    /// text content; set while script has set `value`).
    pub(crate) output_default_override: Option<String>,
}

/// Atoms of ids and class names: Stylo's, which the cascade and both
/// selector engines compare (one `u64` per comparison).
pub type Atom = style::Atom;

#[derive(Debug, PartialEq)]
pub(crate) struct InlineStyleBacking {
    pub semantic: Option<String>,
    pub typed: Option<crate::stylo::declarations::TypedStyleValues>,
    /// Cascade-only style declarations when prior declarations retain an older base URL.
    pub cascade: Option<String>,
    /// Base URL in effect when the non-frozen declarations in this inline style were parsed.
    pub base_url: Option<std::sync::Arc<str>>,
}

/// Inline storage for parsed `class` attribute tokens: zero heap allocation
/// for 0 or 1 class (the overwhelming majority of elements).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum ClassAtoms {
    #[default]
    Empty,
    One(Atom),
    Many(Box<[Atom]>),
}

impl ClassAtoms {
    #[inline]
    pub(crate) fn as_slice(&self) -> &[Atom] {
        match self {
            ClassAtoms::Empty => &[],
            ClassAtoms::One(a) => std::slice::from_ref(a),
            ClassAtoms::Many(b) => b,
        }
    }
}

pub(crate) mod extra_element_flags {
    /// HTML tree builder learns the intended parent after allocating a token.
    pub const PARSER_NEEDS_REGISTRY: u8 = 1 << 0;
    pub const LINK_EXPLICITLY_ENABLED: u8 = 1 << 1;
    /// The parser dropped a duplicate attribute of this element's start tag (a parse error):
    /// CSP3 "is element nonceable" does not trust its nonce.
    pub const HAD_DUPLICATE_ATTRIBUTES: u8 = 1 << 2;
    /// HTML script "force async": true for a script element created by
    /// script (`createElement`, cloning), false for one a parser created.
    /// Meaningless for other elements.
    pub const SCRIPT_FORCE_ASYNC: u8 = 1 << 3;
    /// CSSOM already checked whether the current style text needs a separate parser input.
    pub const CHECKED_STYLE_BACKING: u8 = 1 << 4;
}

/// Rarely-used per-element state moved out of `ElementData` to keep common
/// elements compact.
#[derive(Debug)]
pub(crate) struct ElementRareData {
    /// A `<script>` or `<style>` the document's parser created: the source line of its start tag's
    /// end (its inline text's first line, 1-based); 0 for any other element or script.
    pub(crate) script_start_line: u32,
    pub(crate) template_contents: u32,
    /// Internal CSS input only when CSSOM serialization discarded a parsed numeric sign.
    pub(crate) semantic_style: Option<std::sync::Arc<InlineStyleBacking>>,
    pub(crate) control: Option<Box<ControlState>>,
    /// HTML parser "form element pointer" association: the form the tree builder gave this
    /// form-associated element although it is no descendant of it (`<table><form><tr><td><input>`);
    /// NIL for none. It stays while the element and the form share a tree and ends when the element
    /// itself is removed (the "reset the form owner" of an ancestor chain change of the element).
    /// (A generation-checked handle: slots are recycled, so a form released since reads as none.)
    pub(crate) parser_form: Option<NodeId>,
    /// An HTML `<style>`: the `Dom::style_text_revision` at which its child
    /// text content last changed (0: not since it was created).
    pub(crate) style_text_revision: u64,
}

impl Default for ElementRareData {
    fn default() -> Self {
        Self {
            script_start_line: 0,
            template_contents: NIL,
            semantic_style: None,
            control: None,
            parser_form: None,
            style_text_revision: 0,
        }
    }
}

#[derive(Debug)]
pub struct ElementData {
    pub name: QualName,
    /// Read freely; written only through the methods that keep `id` and
    /// `classes` in step (`set_attrs`, `push_attr`, `remove_attr`,
    /// `replace_attr_value`, `rename_attr`).
    pub attrs: Vec<Attr>,
    /// The `id` attribute (no namespace) as an atom, parsed when written.
    id: Option<Atom>,
    /// The `class` attribute (no namespace) split on ASCII whitespace,
    /// parsed when written.
    classes: ClassAtoms,
    /// DOM "is value": the name of the customized built-in element definition this element is
    /// for (`<button is=x-b>`, `createElement("button", {is})`), set when it is created and
    /// never changed by its `is` attribute after that.
    pub is_value: Option<LocalName>,
    rare: Option<Box<ElementRareData>>,
    pub(crate) shadow_root: u32,
    /// `element_flags` bits.
    pub flags: u8,
    /// `extra_element_flags` bits.
    extra_flags: u8,
}

pub mod element_flags {
    /// Script "already started" (HTML §4.12.1.1).
    pub const SCRIPT_ALREADY_STARTED: u8 = 1;
    /// Inserted by the HTML parser (as opposed to DOM APIs).
    pub const PARSER_INSERTED: u8 = 2;
    /// Created by the fragment parser (innerHTML etc.); scripts never run.
    pub const FRAGMENT_PARSED: u8 = 4;
    /// Custom element has been defined/upgraded (`:defined`).
    pub const CUSTOM_DEFINED: u8 = 8;
    /// The element's custom element definition observes attributes
    /// (`observedAttributes` with an `attributeChangedCallback`): attribute
    /// changes queue reactions. Unset, an attribute change pays one test.
    pub const OBSERVES_ATTRIBUTES: u8 = 16;
    /// Custom element state "failed": its constructor threw, so it is
    /// never upgraded again.
    pub const CUSTOM_FAILED: u8 = 32;
    /// A form-associated custom element (`static formAssociated = true`).
    pub const FORM_ASSOCIATED: u8 = 64;
    /// An HTML `<style>` a parser created and has not popped off its stack
    /// of open elements yet: its text is still coming, so it has no style
    /// block to process (HTML "update a style block" runs at the pop).
    pub const STYLE_PARSING: u8 = 128;
}

impl ElementData {
    pub fn new(name: QualName) -> Self {
        ElementData {
            name,
            attrs: Vec::new(),
            id: None,
            classes: ClassAtoms::Empty,
            is_value: None,
            rare: None,
            shadow_root: NIL,
            flags: 0,
            extra_flags: extra_element_flags::SCRIPT_FORCE_ASYNC,
        }
    }

    /// Resets a recycled `ElementData` for reuse with a new tag name,
    /// keeping small `attrs` capacity to avoid per-element heap churn.
    #[inline]
    pub(crate) fn reset(&mut self, name: QualName) {
        self.name = name;
        self.attrs.clear();
        if self.attrs.capacity() > 4 {
            self.attrs.shrink_to(4);
        }
        self.id = None;
        self.classes = ClassAtoms::Empty;
        self.is_value = None;
        self.rare = None;
        self.shadow_root = NIL;
        self.flags = 0;
        self.extra_flags = extra_element_flags::SCRIPT_FORCE_ASYNC;
    }

    #[inline]
    fn set_extra_flag(&mut self, bit: u8, value: bool) {
        if value {
            self.extra_flags |= bit;
        } else {
            self.extra_flags &= !bit;
        }
    }
    #[inline]
    pub(crate) fn parser_needs_registry(&self) -> bool {
        self.extra_flags & extra_element_flags::PARSER_NEEDS_REGISTRY != 0
    }
    #[inline]
    pub(crate) fn set_parser_needs_registry(&mut self, v: bool) {
        self.set_extra_flag(extra_element_flags::PARSER_NEEDS_REGISTRY, v);
    }
    #[inline]
    pub(crate) fn take_parser_needs_registry(&mut self) -> bool {
        let was = self.parser_needs_registry();
        self.extra_flags &= !extra_element_flags::PARSER_NEEDS_REGISTRY;
        was
    }
    #[inline]
    pub(crate) fn link_explicitly_enabled(&self) -> bool {
        self.extra_flags & extra_element_flags::LINK_EXPLICITLY_ENABLED != 0
    }
    #[inline]
    pub(crate) fn set_link_explicitly_enabled(&mut self, v: bool) {
        self.set_extra_flag(extra_element_flags::LINK_EXPLICITLY_ENABLED, v);
    }
    #[inline]
    pub(crate) fn had_duplicate_attributes(&self) -> bool {
        self.extra_flags & extra_element_flags::HAD_DUPLICATE_ATTRIBUTES != 0
    }
    #[inline]
    pub(crate) fn set_had_duplicate_attributes(&mut self, v: bool) {
        self.set_extra_flag(extra_element_flags::HAD_DUPLICATE_ATTRIBUTES, v);
    }
    #[inline]
    pub(crate) fn script_force_async(&self) -> bool {
        self.extra_flags & extra_element_flags::SCRIPT_FORCE_ASYNC != 0
    }
    #[inline]
    pub(crate) fn set_script_force_async(&mut self, v: bool) {
        self.set_extra_flag(extra_element_flags::SCRIPT_FORCE_ASYNC, v);
    }
    #[inline]
    pub(crate) fn checked_style_backing(&self) -> bool {
        self.extra_flags & extra_element_flags::CHECKED_STYLE_BACKING != 0
    }
    #[inline]
    pub(crate) fn set_checked_style_backing(&mut self, v: bool) {
        self.set_extra_flag(extra_element_flags::CHECKED_STYLE_BACKING, v);
    }

    #[inline]
    fn rare_mut(&mut self) -> &mut ElementRareData {
        self.rare.get_or_insert_with(Default::default)
    }
    #[inline]
    pub(crate) fn script_start_line(&self) -> u32 {
        self.rare.as_ref().map_or(0, |r| r.script_start_line)
    }
    #[inline]
    pub(crate) fn set_script_start_line(&mut self, v: u32) {
        if v != 0 || self.rare.is_some() {
            self.rare_mut().script_start_line = v;
        }
    }
    #[inline]
    pub(crate) fn template_contents(&self) -> u32 {
        self.rare.as_ref().map_or(NIL, |r| r.template_contents)
    }
    #[inline]
    pub(crate) fn set_template_contents(&mut self, v: u32) {
        if v != NIL || self.rare.is_some() {
            self.rare_mut().template_contents = v;
        }
    }
    #[inline]
    pub(crate) fn parser_form(&self) -> Option<NodeId> {
        self.rare.as_ref().and_then(|r| r.parser_form)
    }
    #[inline]
    pub(crate) fn set_parser_form(&mut self, v: Option<NodeId>) {
        if v.is_some() {
            self.rare_mut().parser_form = v;
        } else if let Some(r) = self.rare.as_mut() {
            r.parser_form = None;
        }
    }
    #[inline]
    pub(crate) fn style_text_revision(&self) -> u64 {
        self.rare.as_ref().map_or(0, |r| r.style_text_revision)
    }
    #[inline]
    pub(crate) fn set_style_text_revision(&mut self, v: u64) {
        if v != 0 || self.rare.is_some() {
            self.rare_mut().style_text_revision = v;
        }
    }
    #[inline]
    pub(crate) fn control(&self) -> Option<&ControlState> {
        self.rare.as_ref().and_then(|r| r.control.as_deref())
    }
    #[inline]
    pub(crate) fn control_mut_if_present(&mut self) -> Option<&mut ControlState> {
        self.rare.as_mut().and_then(|r| r.control.as_deref_mut())
    }
    #[inline]
    pub(crate) fn control_or_insert(&mut self) -> &mut ControlState {
        self.rare_mut().control.get_or_insert_with(Default::default)
    }
    #[inline]
    pub(crate) fn set_control(&mut self, v: Option<Box<ControlState>>) {
        if v.is_some() {
            self.rare_mut().control = v;
        } else if let Some(r) = self.rare.as_mut() {
            r.control = None;
        }
    }
    #[inline]
    pub(crate) fn semantic_style(&self) -> Option<&std::sync::Arc<InlineStyleBacking>> {
        self.rare.as_ref().and_then(|r| r.semantic_style.as_ref())
    }
    #[inline]
    pub(crate) fn set_semantic_style(&mut self, v: Option<std::sync::Arc<InlineStyleBacking>>) {
        if v.is_some() {
            self.rare_mut().semantic_style = v;
        } else if let Some(r) = self.rare.as_mut() {
            r.semantic_style = None;
        }
    }
    /// DOM defines both uncustomized elements and successfully upgraded elements.
    /// Only HTML elements are eligible for the undefined custom element state.
    pub(crate) fn is_defined(&self) -> bool {
        self.flags & element_flags::CUSTOM_DEFINED != 0
            || !self.is_html()
            || (self.is_value.is_none() && !crate::dom::is_valid_custom_element_name(&self.name.local))
    }

    /// Whether a custom element definition named `name` may be this element's: an autonomous one
    /// of its local name, or a customized built-in one of its is value.
    pub fn may_be_defined_as(&self, name: &LocalName) -> bool {
        self.name.local == *name || self.is_value.as_ref() == Some(name)
    }
    pub fn local_name(&self) -> &LocalName {
        &self.name.local
    }
    pub fn namespace(&self) -> &Namespace {
        &self.name.ns
    }
    pub fn prefix(&self) -> Option<&Prefix> {
        self.name.prefix.as_ref()
    }
    pub fn is_html(&self) -> bool {
        self.name.ns == markup5ever::ns!(html)
    }
    /// Override for the style parser. DOM attribute access and selector matching use `attrs`.
    pub fn semantic_inline_style(&self) -> Option<&str> { self.semantic_style().and_then(|s| s.semantic.as_deref()) }
    /// Cascade-only override when declarations preserve differing parse-time base URLs.
    pub fn cascade_inline_style(&self) -> Option<&str> { self.semantic_style().and_then(|s| s.cascade.as_deref()) }
    /// Base URL in effect when this inline style's declarations were parsed.
    pub fn inline_style_base_url(&self) -> Option<&str> { self.semantic_style().and_then(|s| s.base_url.as_deref()) }
    /// True when the element tracks any inline style cascade or base URL backing.
    pub fn has_inline_style_backing(&self) -> bool { self.semantic_style().is_some() }
    /// Specified representations assigned as Typed OM objects rather than parsed CSS strings.
    pub fn typed_style_values(&self) -> Option<&crate::stylo::declarations::TypedStyleValues> {
        self.semantic_style()?.typed.as_ref()
    }
    pub fn checked_inline_style_backing(&self) -> Option<bool> {
        self.checked_style_backing().then(|| self.semantic_inline_style().is_some())
    }

    /// The attribute in no namespace named `local` (a dynamic name; see
    /// [`ElementData::attr_local`] for a constant one).
    pub fn attr(&self, local: &str) -> Option<&str> {
        self.attrs.iter().find(|a| a.name.ns == markup5ever::ns!() && &*a.name.local == local).map(|a| &*a.value)
    }
    /// The attribute in no namespace named `local`, compared as atoms (for
    /// `local_name!(..)` names).
    #[inline]
    pub fn attr_local(&self, local: &LocalName) -> Option<&str> {
        self.attrs.iter().find(|a| a.name.local == *local && a.name.ns == markup5ever::ns!()).map(|a| &*a.value)
    }
    pub fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }
    /// The `id` attribute as an atom.
    #[inline]
    pub fn id_atom(&self) -> Option<&Atom> {
        self.id.as_ref()
    }
    /// The `class` attribute's tokens as atoms, in order (duplicates kept).
    #[inline]
    pub fn classes(&self) -> &[Atom] {
        self.classes.as_slice()
    }
    /// The atom this element keeps for attribute `k`'s value, if any: its
    /// `id` atom when `k` is `id` (no namespace).
    #[inline]
    pub fn attr_atom(&self, k: usize) -> Option<&Atom> {
        let name = &self.attrs.get(k)?.name;
        if name.local == local_name!("id") && name.ns == markup5ever::ns!() {
            self.id.as_ref()
        } else {
            None
        }
    }
    /// The `class` attribute (no namespace), with its token's atom when the
    /// value is one token and nothing else (`className`).
    #[inline]
    pub fn class_value(&self) -> Option<(&str, Option<&Atom>)> {
        let value = self.attr_local(&local_name!("class"))?;
        // The token is the value less ASCII whitespace: one as long is the
        // whole value (and the value's text need not be read).
        let only = match &self.classes {
            ClassAtoms::One(only) if only.len() == value.len() => Some(only),
            _ => None,
        };
        Some((value, only))
    }
    /// Whether `class` contains the token `name` (case-sensitive).
    #[inline]
    pub fn has_class(&self, name: &Atom) -> bool {
        self.classes.as_slice().contains(name)
    }

    // ----- attribute writes (keep `id` and `classes` in step) ----------

    fn refresh(&mut self, local: &LocalName) {
        if *local == local_name!("id") {
            self.id = self.attr_local(&local_name!("id")).map(Atom::from);
        } else if *local == local_name!("class") {
            self.classes = self.attr_local(&local_name!("class")).map(parse_classes).unwrap_or_default();
        }
    }
    /// Replaces every attribute (element creation, cloning).
    pub(crate) fn set_attrs(&mut self, attrs: Vec<Attr>) {
        if self.checked_style_backing() {
            let next = attrs.iter().find(|a| a.name.local == local_name!("style") && a.name.ns == markup5ever::ns!());
            if self.attr_local(&local_name!("style")) != next.map(|a| &*a.value) {
                self.set_semantic_style(None);
                self.set_checked_style_backing(false);
            }
        }
        self.attrs = attrs;
        self.refresh(&local_name!("id"));
        self.refresh(&local_name!("class"));
    }
    /// The attributes with their parsed atoms, for [`ElementData::set_attr_state`]
    /// (cloning: nothing is parsed again).
    pub(crate) fn attr_state(&self) -> AttrState {
        AttrState(self.attrs.clone(), self.id.clone(), self.classes.clone(), self.semantic_style().cloned(), self.checked_style_backing())
    }
    pub(crate) fn set_attr_state(&mut self, state: AttrState) {
        let AttrState(attrs, id, classes, semantic_style, checked_style_backing) = state;
        self.set_checked_style_backing(checked_style_backing);
        self.set_semantic_style(semantic_style);
        self.attrs = attrs;
        self.id = id;
        self.classes = classes;
    }
    pub(crate) fn push_attr(&mut self, attr: Attr) {
        let refresh = derives(&attr.name).then(|| attr.name.local.clone());
        // The first two attributes take room for one each: most elements a
        // script builds get one or two (`Vec` would start at four, 160 bytes).
        if self.attrs.capacity() < 2 && self.attrs.len() == self.attrs.capacity() {
            self.attrs.reserve_exact(1);
        }
        self.attrs.push(attr);
        if let Some(local) = refresh {
            self.refresh(&local);
        }
    }
    /// Fast path of [`push_attr`] for appending a brand-new `class` attribute:
    /// avoids `derives` + `LocalName::clone` + `refresh` re-scan of `attrs`.
    #[inline]
    pub(crate) fn push_class_attr(&mut self, value: &str) {
        if self.attrs.capacity() < 2 && self.attrs.len() == self.attrs.capacity() {
            self.attrs.reserve_exact(1);
        }
        self.attrs.push(Attr {
            name: QualName::new(None, markup5ever::ns!(), local_name!("class")),
            value: value.into(),
        });
        self.classes = parse_classes(value);
    }
    pub(crate) fn remove_attr(&mut self, k: usize) -> Attr {
        let attr = self.attrs.remove(k);
        if derives(&attr.name) {
            self.refresh(&attr.name.local);
        }
        attr
    }
    /// Sets attribute `k`'s value, returning the old one.
    pub(crate) fn replace_attr_value(&mut self, k: usize, value: Box<str>) -> Box<str> {
        let old = std::mem::replace(&mut self.attrs[k].value, value);
        if derives(&self.attrs[k].name) && *old != *self.attrs[k].value {
            let local = self.attrs[k].name.local.clone();
            self.refresh(&local);
        }
        old
    }
    /// Gives attribute `k` another name.
    pub(crate) fn rename_attr(&mut self, k: usize, name: QualName) {
        let old = std::mem::replace(&mut self.attrs[k].name, name);
        if derives(&old) {
            self.refresh(&old.local);
        }
        if derives(&self.attrs[k].name) {
            let local = self.attrs[k].name.local.clone();
            self.refresh(&local);
        }
    }
    /// Whether `id` and `classes` match the attributes (tests and debug
    /// assertions).
    #[doc(hidden)]
    pub fn derived_in_step(&self) -> bool {
        let id = self.attr_local(&local_name!("id")).map(Atom::from);
        let classes = self.attr_local(&local_name!("class")).map(parse_classes).unwrap_or_default();
        self.id == id && self.classes == classes
    }
}

/// An element's attributes with their parsed id and classes.
pub(crate) struct AttrState(Vec<Attr>, Option<Atom>, ClassAtoms, Option<std::sync::Arc<InlineStyleBacking>>, bool);

/// Whether an attribute of this name feeds `ElementData::id` or `classes`.
#[inline]
fn derives(name: &QualName) -> bool {
    name.ns == markup5ever::ns!() && (name.local == local_name!("id") || name.local == local_name!("class"))
}

pub(crate) fn parse_classes(value: &str) -> ClassAtoms {
    if value.is_empty() {
        return ClassAtoms::Empty;
    }
    if !value.bytes().any(|b| b.is_ascii_whitespace()) {
        return ClassAtoms::One(Atom::from(value));
    }
    let mut it = value.split_ascii_whitespace();
    let Some(first) = it.next() else {
        return ClassAtoms::Empty;
    };
    let Some(second) = it.next() else {
        return ClassAtoms::One(Atom::from(first));
    };
    let mut classes = Vec::with_capacity(2 + it.clone().count());
    classes.push(Atom::from(first));
    classes.push(Atom::from(second));
    classes.extend(it.map(Atom::from));
    ClassAtoms::Many(classes.into_boxed_slice())
}

#[derive(Debug)]
pub enum NodeKind {
    Document(Box<DocumentData>),
    Doctype(Box<DoctypeData>),
    Fragment(FragmentData),
    Element(Box<ElementData>),
    Text(String),
    CData(String),
    Comment(String),
    ProcessingInstruction(Box<PiData>),
    /// An attribute as a node; never linked into a tree.
    Attr(Box<AttrNodeData>),
}

impl NodeKind {
    pub fn node_type(&self) -> NodeType {
        match self {
            NodeKind::Document(_) => NodeType::Document,
            NodeKind::Doctype(_) => NodeType::DocumentType,
            NodeKind::Fragment(_) => NodeType::DocumentFragment,
            NodeKind::Element(_) => NodeType::Element,
            NodeKind::Text(_) => NodeType::Text,
            NodeKind::CData(_) => NodeType::CDataSection,
            NodeKind::Comment(_) => NodeType::Comment,
            NodeKind::ProcessingInstruction(_) => NodeType::ProcessingInstruction,
            NodeKind::Attr(_) => NodeType::Attribute,
        }
    }
    /// `CharacterData.data` for text-like nodes.
    pub fn char_data(&self) -> Option<&str> {
        match self {
            NodeKind::Text(s) | NodeKind::CData(s) | NodeKind::Comment(s) => Some(s),
            NodeKind::ProcessingInstruction(p) => Some(&p.data),
            _ => None,
        }
    }
    pub(crate) fn char_data_mut(&mut self) -> Option<&mut String> {
        match self {
            NodeKind::Text(s) | NodeKind::CData(s) | NodeKind::Comment(s) => Some(s),
            NodeKind::ProcessingInstruction(p) => Some(&mut p.data),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub struct Node {
    pub(crate) parent: u32,
    pub(crate) first_child: u32,
    pub(crate) last_child: u32,
    pub(crate) prev: u32,
    pub(crate) next: u32,
    pub(crate) owner_doc: u32,
    /// Number of children (low bits) and `tree_flags` (high bits), packed so
    /// the header keeps to 64 bytes.
    counts: u32,
    /// External strong references: JS wrappers (one per realm), pending
    /// mutation records, ranges, iterators. Collection requires zero refs in
    /// the whole detached tree.
    pub(crate) ext_refs: u32,
    pub kind: NodeKind,
}

/// Where a node is, kept in its header by every link and unlink (see
/// `crate::tree_scope`) so the questions are bit tests, not walks to the root.
pub(crate) mod tree_flags {
    /// Its shadow-including root is a document (`isConnected`).
    pub const CONNECTED: u32 = 1 << 31;
    /// Its root is a shadow root (the shadow root itself included).
    pub const IN_SHADOW_TREE: u32 = 1 << 30;
    pub const MASK: u32 = CONNECTED | IN_SHADOW_TREE;
}

impl Node {
    pub(crate) fn new(kind: NodeKind, owner_doc: u32) -> Self {
        Node {
            parent: NIL,
            first_child: NIL,
            last_child: NIL,
            prev: NIL,
            next: NIL,
            owner_doc,
            counts: 0,
            ext_refs: 0,
            kind,
        }
    }
    #[inline]
    pub(crate) fn child_count(&self) -> u32 {
        self.counts & !tree_flags::MASK
    }
    #[inline]
    pub(crate) fn add_child_count(&mut self) {
        debug_assert!(self.child_count() < !tree_flags::MASK, "child count overflow");
        self.counts += 1;
    }
    #[inline]
    pub(crate) fn sub_child_count(&mut self) {
        debug_assert!(self.child_count() > 0);
        self.counts -= 1;
    }
    /// `tree_flags` bits.
    #[inline]
    pub(crate) fn tree_flags(&self) -> u32 {
        self.counts & tree_flags::MASK
    }
    #[inline]
    pub(crate) fn set_tree_flags(&mut self, flags: u32) {
        self.counts = (self.counts & !tree_flags::MASK) | (flags & tree_flags::MASK);
    }
    #[inline]
    pub(crate) fn is_connected(&self) -> bool {
        self.counts & tree_flags::CONNECTED != 0
    }
    #[inline]
    pub(crate) fn in_shadow_tree(&self) -> bool {
        self.counts & tree_flags::IN_SHADOW_TREE != 0
    }
    /// In a document's tree (connected, not in a shadow tree): Stylo's
    /// `is_in_document`.
    #[inline]
    pub(crate) fn in_document_tree(&self) -> bool {
        self.tree_flags() == tree_flags::CONNECTED
    }
    pub fn element(&self) -> Option<&ElementData> {
        match &self.kind {
            NodeKind::Element(e) => Some(e),
            _ => None,
        }
    }
    pub(crate) fn element_mut(&mut self) -> Option<&mut ElementData> {
        match &mut self.kind {
            NodeKind::Element(e) => Some(e),
            _ => None,
        }
    }
    pub fn is_element(&self) -> bool {
        matches!(self.kind, NodeKind::Element(_))
    }
}

#[cfg(test)]
mod size_tests {
    use super::*;
    #[test]
    fn node_header_is_compact() {
        // 7 u32 links/counters + ext_refs + 32-byte kind (String payload + tag).
        assert!(std::mem::size_of::<Node>() <= 64, "Node = {}", std::mem::size_of::<Node>());
        assert!(std::mem::size_of::<ElementData>() <= 104, "ElementData = {}", std::mem::size_of::<ElementData>());
    }
}
