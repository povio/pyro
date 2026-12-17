//! `CSSStyleDeclaration` for inline styles (`element.style`) backed by the
//! `style` attribute, and `CSSStyleSheet` for `<style>`/`<link>`, whose rules
//! are parsed from the sheet text when a script first asks for them.
//!
//! Declaration blocks are Stylo's (`pyro_dom::stylo::declarations`), as the
//! cascade parses them: invalid values are dropped, shorthands expand into
//! their longhands (`margin` sets `margin-top`, ...), values serialize as
//! CSSOM says (`#f00` reads back `rgb(255, 0, 0)`), and a write serializes
//! the whole block back. Properties Chrome has that the engine's Stylo does
//! not parse ([`UNPARSED`]) are kept as written. Computed styles come from
//! pyro-dom's style engine via `getComputedStyle`.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use pyro_dom::cssom::{
    format_apply_head, format_function_head, format_mixin_head, normalize_relative_selector,
    parse_one_rule_in, parse_one_rule_in_context, parse_one_rule_in_function, parse_rules,
    CounterDescriptor, CounterRule, FeatureRule, FunctionDescriptorBlock, FunctionInsertError,
    FunctionParam, Namespaces, NestingKind, PaletteRule, ParsedRule, ParseRelative, PrivateBlock,
    PropertyRule,
};
use pyro_dom::stylo::declarations::{self, CssRuleType, DeclarationBlock, TypedStyleValues};
use pyro_dom::NodeId;
use pyro_js::{ClassDef, IdentityKey, JsClass, JsError, JsResult, NoParent, Object, Scope, Value};

use crate::collections::NodeHold;
use crate::node::NodeData;
use crate::page::PageDom;
use crate::util::*;

pub use pyro_dom::style::Declaration;

pub fn parse_declarations(text: &str) -> Vec<Declaration> {
    let mut declarations: Vec<Declaration> = Vec::new();
    for mut declaration in pyro_dom::style::parse_declarations(text) {
        if !declaration.name.starts_with("--") {
            declaration.name.make_ascii_lowercase();
        }
        declarations.retain(|previous| previous.name != declaration.name);
        declarations.push(declaration);
    }
    declarations
}

pub fn serialize_declarations(decls: &[Declaration]) -> String {
    decls
        .iter()
        .map(|d| {
            let mut name = String::with_capacity(d.name.len());
            cssparser::serialize_identifier(&d.name, &mut name).unwrap();
            format!("{name}: {}{};", d.value, if d.important { " !important" } else { "" })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// camelCase IDL attribute -> CSS property (`backgroundColor` ->
/// `background-color`, `webkitTransform` -> `-webkit-transform`, `cssFloat`
/// -> `float`).
pub fn camel_to_css(name: &str) -> String {
    if name == "cssFloat" {
        return "float".into();
    }
    let mut out = String::with_capacity(name.len() + 4);
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
        if i == 0 && name.starts_with("webkit") && c == 'w' {
            out.insert(0, '-');
        }
    }
    out
}

/// Properties Chrome supports that the engine's Stylo (servo build) may not
/// parse: their declarations are kept as written, so scripts that set and
/// read them back keep working. Only the names Stylo does not know count.
/// Sorted (binary search).
const UNPARSED: &[&str] = &[
    "-webkit-appearance",
    "-webkit-backdrop-filter",
    "-webkit-box-align",
    "-webkit-box-decoration-break",
    "-webkit-box-direction",
    "-webkit-box-flex",
    "-webkit-box-orient",
    "-webkit-box-pack",
    "-webkit-font-smoothing",
    "-webkit-hyphens",
    "-webkit-line-clamp",
    "-webkit-mask",
    "-webkit-mask-image",
    "-webkit-mask-position",
    "-webkit-mask-repeat",
    "-webkit-mask-size",
    "-webkit-print-color-adjust",
    "-webkit-tap-highlight-color",
    "-webkit-text-fill-color",
    "-webkit-text-size-adjust",
    "-webkit-text-stroke",
    "-webkit-text-stroke-color",
    "-webkit-text-stroke-width",
    "-webkit-user-drag",
    "accent-color",
    "anchor-name",
    "appearance",
    "backdrop-filter",
    "box-decoration-break",
    "caret-color",
    "color-scheme",
    "column-fill",
    "column-rule",
    "column-rule-color",
    "column-rule-style",
    "column-rule-width",
    "contain-intrinsic-height",
    "contain-intrinsic-size",
    "contain-intrinsic-width",
    "content-visibility",
    "counter-set",
    "dominant-baseline",
    "field-sizing",
    "flood-color",
    "flood-opacity",
    "font-synthesis",
    "forced-color-adjust",
    "hyphens",
    "image-orientation",
    "initial-letter",
    "interpolate-size",
    "lighting-color",
    "line-clamp",
    "marker",
    "marker-end",
    "marker-mid",
    "marker-start",
    "mask",
    "mask-clip",
    "mask-composite",
    "mask-image",
    "mask-mode",
    "mask-origin",
    "mask-position",
    "mask-repeat",
    "mask-size",
    "mask-type",
    "offset-distance",
    "offset-path",
    "offset-rotate",
    "overflow-anchor",
    "overflow-clip-margin",
    "overscroll-behavior",
    "overscroll-behavior-x",
    "overscroll-behavior-y",
    "paint-order",
    "position-anchor",
    "position-area",
    "position-try",
    "resize",
    "ruby-position",
    "scroll-behavior",
    "scroll-padding",
    "scroll-padding-bottom",
    "scroll-padding-left",
    "scroll-padding-right",
    "scroll-padding-top",
    "scroll-snap-align",
    "scroll-snap-stop",
    "scroll-snap-type",
    "scrollbar-color",
    "scrollbar-gutter",
    "scrollbar-width",
    "shape-image-threshold",
    "shape-margin",
    "shape-outside",
    "stop-color",
    "stop-opacity",
    "tab-size",
    "text-anchor",
    "text-combine-upright",
    "text-emphasis",
    "text-emphasis-color",
    "text-emphasis-position",
    "text-emphasis-style",
    "text-orientation",
    "text-size-adjust",
    "text-underline-position",
    "text-wrap",
    "text-wrap-mode",
    "text-wrap-style",
    "view-transition-name",
    "white-space-collapse",
    "zoom",
];

/// A property Chrome has and Stylo does not parse (kept as written).
fn unparsed(name: &str) -> bool {
    UNPARSED.binary_search(&name).is_ok() && !pyro_dom::stylo::is_property(name)
}

/// A CSS property name `CSSStyleDeclaration` reads and writes: one Stylo
/// knows, a custom property, or an [`UNPARSED`] one.
fn css_property(name: &str) -> bool {
    pyro_dom::stylo::is_property(name) || unparsed(name)
}

/// A property name as `getPropertyValue`/`setProperty` take it: custom
/// properties case-sensitive, others ASCII-lowercased.
fn property_arg(name: String) -> String {
    if name.starts_with("--") {
        name
    } else {
        name.to_ascii_lowercase()
    }
}

/// Small direct-mapped thread-local cache for `declarations::declaration_text_with_quirks`.
/// `declaration_text_with_quirks` is a pure function of `(name, value, important, quirks)`,
/// so caching its output avoids invoking Stylo/cssparser on repeated inline style writes.
fn cached_declaration_text<R>(
    name: &str,
    value: &str,
    important: bool,
    quirks: bool,
    f: impl FnOnce(Option<&str>) -> R,
) -> R {
    use std::hash::{Hash, Hasher};
    const SLOTS: usize = 2048;
    struct Entry {
        hash: u64,
        name: String,
        value: String,
        important: bool,
        quirks: bool,
        result: Option<String>,
    }
    thread_local! {
        static CACHE: RefCell<Box<[Option<Entry>]>> =
            RefCell::new((0..SLOTS).map(|_| None).collect::<Vec<_>>().into_boxed_slice());
    }
    // Skip caching huge values (e.g. giant data URLs) to keep memory bounded.
    if value.len() > 256 || name.len() > 64 {
        let computed = declarations::declaration_text_with_quirks(name, value, important, quirks);
        return f(computed.as_deref());
    }
    let mut h = rustc_hash::FxHasher::default();
    name.hash(&mut h);
    value.hash(&mut h);
    important.hash(&mut h);
    quirks.hash(&mut h);
    let hash = h.finish();
    let idx = (hash as usize) & (SLOTS - 1);
    CACHE.with(|cell| {
        {
            let cache = cell.borrow();
            if let Some(entry) = &cache[idx] {
                if entry.hash == hash
                    && entry.important == important
                    && entry.quirks == quirks
                    && entry.name == name
                    && entry.value == value
                {
                    return f(entry.result.as_deref());
                }
            }
        }
        let computed = declarations::declaration_text_with_quirks(name, value, important, quirks);
        let out = f(computed.as_deref());
        let mut cache = cell.borrow_mut();
        cache[idx] = Some(Entry {
            hash,
            name: name.to_owned(),
            value: value.to_owned(),
            important,
            quirks,
            result: computed,
        });
        out
    })
}

pub struct StyleData {
    source: StyleSource,
    // Owned by a live CSSOM wrapper, never by ordinary DOM elements.
    edits: RefCell<Option<Box<DeclarationEdits>>>,
    /// Cached `(dom_version, source_text, quirks, parsed_block)` for fast repeated
    /// `getPropertyValue` / `getPropertyPriority` / shorthand writes / `names` without re-parsing.
    read_cache: RefCell<Option<CachedBlock>>,
    /// Cached `(dom_version, source_text, quirks, property_names)` for fast
    /// `length` / `item(i)` / `[i]` iteration without re-parsing.
    names_cache: RefCell<Option<(u64, String, bool, Vec<String>)>>,
}

struct CachedBlock {
    dom_version: u64,
    text: String,
    quirks: bool,
    block: Block,
}

struct DeclarationEdits {
    dom_version: u64,
    canonical: String,
    semantic: Option<String>,
    slots: Vec<(String, std::ops::Range<usize>, Option<std::ops::Range<usize>>)>,
}

/// Fast-path CSS declaration serializer for common simple independent longhand values.
/// Returns `Some(true)` if the formatted declaration equals `existing`, `Some(false)` if it
/// differs and was written to `out`, or `None` to fall back to Stylo's full parser/serializer.
fn fast_declaration_compare_or_format(
    name: &str,
    value: &str,
    important: bool,
    existing: Option<&str>,
    out: &mut String,
) -> Option<bool> {
    let valid = match name {
        "left" | "top" | "right" | "bottom" | "width" | "height" | "min-width" | "min-height"
        | "max-width" | "max-height" | "margin-top" | "margin-right" | "margin-bottom" | "margin-left"
        | "padding-top" | "padding-right" | "padding-bottom" | "padding-left" | "font-size"
        | "border-top-width" | "border-right-width" | "border-bottom-width" | "border-left-width"
        | "gap" | "row-gap" | "column-gap" | "inset-block-start" | "inset-block-end"
        | "inset-inline-start" | "inset-inline-end" => {
            if let Some(num) = value.strip_suffix("px") {
                !num.is_empty()
                    && num.len() <= 6
                    && num.bytes().all(|b| b.is_ascii_digit())
                    && (num.len() == 1 || !num.starts_with('0'))
            } else {
                false
            }
        }
        "opacity" => {
            if value == "0" || value == "1" {
                true
            } else if let Some(frac) = value.strip_prefix("0.") {
                !frac.is_empty()
                    && frac.len() <= 6
                    && frac.bytes().all(|b| b.is_ascii_digit())
                    && !frac.ends_with('0')
            } else {
                false
            }
        }
        "color" | "background-color" | "border-top-color" | "border-right-color"
        | "border-bottom-color" | "border-left-color" => {
            matches!(
                value,
                "red" | "blue" | "green" | "black" | "white" | "transparent" | "currentcolor"
                    | "yellow" | "cyan" | "magenta" | "gray" | "grey" | "orange" | "purple" | "pink"
            )
        }
        "display" => matches!(
            value,
            "none" | "block" | "inline" | "inline-block" | "flex" | "inline-flex" | "grid" | "inline-grid" | "contents"
        ),
        "position" => matches!(value, "static" | "relative" | "absolute" | "fixed" | "sticky"),
        "visibility" => matches!(value, "visible" | "hidden" | "collapse"),
        "pointer-events" => matches!(value, "auto" | "none"),
        "box-sizing" => matches!(value, "content-box" | "border-box"),
        "overflow-x" | "overflow-y" => matches!(value, "visible" | "hidden" | "scroll" | "auto" | "clip"),
        _ => false,
    };
    if !valid {
        return None;
    }
    let suffix = if important { " !important;" } else { ";" };
    let expected_len = name.len() + 2 + value.len() + suffix.len();
    if let Some(ex) = existing {
        if ex.len() == expected_len
            && ex.starts_with(name)
            && ex.as_bytes()[name.len()] == b':'
            && ex.as_bytes()[name.len() + 1] == b' '
            && ex[name.len() + 2..].starts_with(value)
            && ex.ends_with(suffix)
        {
            return Some(true);
        }
    }
    out.clear();
    out.reserve(expected_len);
    out.push_str(name);
    out.push_str(": ");
    out.push_str(value);
    out.push_str(suffix);
    Some(false)
}

impl DeclarationEdits {
    fn source(&self) -> &str { self.semantic.as_deref().unwrap_or(&self.canonical) }

    fn independent_range(text: &str, name: &str) -> Option<std::ops::Range<usize>> {
        use cssparser::{Delimiter, ParseError, Parser};
        if !text.contains(name) { return None }
        let mut parser = Parser::new(text);
        let mut names = Vec::new();
        let mut found = None;
        while !parser.is_exhausted() {
            parser.skip_whitespace();
            let start = parser.position().byte_index();
            let prop = parser.expect_ident_cloned().ok()?;
            parser.expect_colon().ok()?;
            parser.parse_until_before(Delimiter::Semicolon, |input| -> Result<(), ParseError<()>> {
                while input.next().is_ok() {}
                Ok(())
            }).ok()?;
            parser.expect_semicolon().ok()?;
            if prop.as_ref() == name {
                if found.is_some() { return None }
                found = Some(start..parser.position().byte_index());
            }
            names.push(prop);
        }
        let found = found?;
        let name_strs: Vec<&str> = names.iter().map(|p| p.as_ref()).collect();
        can_edit_independently(name, &name_strs).then_some(found)
    }

    fn slot(&mut self, name: &str) -> Option<usize> {
        if let Some(i) = self.slots.iter().position(|(n, ..)| n == name) { return Some(i) }
        let canonical = Self::independent_range(&self.canonical, name)?;
        let semantic = match &self.semantic {
            Some(text) => {
                let range = Self::independent_range(text, name)?;
                // An exposed zero may stand for a negative zero in this very longhand.
                if self.canonical[canonical.clone()] != text[range.clone()] { return None }
                Some(range)
            }
            None => None,
        };
        if self.slots.len() == 16 { self.slots.remove(0); }
        self.slots.push((name.to_owned(), canonical, semantic));
        Some(self.slots.len() - 1)
    }

    fn replace(&mut self, slot: usize, css: &str) {
        fn replace_ranges<'a>(
            text: &mut String, old: std::ops::Range<usize>, css: &str,
            ranges: impl Iterator<Item = &'a mut std::ops::Range<usize>>,
        ) {
            let delta = css.len() as isize - old.len() as isize;
            text.replace_range(old.clone(), css);
            for r in ranges {
                if r.start >= old.end {
                    r.start = r.start.checked_add_signed(delta).unwrap();
                    r.end = r.end.checked_add_signed(delta).unwrap();
                } else if r.start == old.start {
                    r.end = r.start + css.len();
                }
            }
        }
        let canonical = self.slots[slot].1.clone();
        let semantic = self.slots[slot].2.clone();
        replace_ranges(&mut self.canonical, canonical, css, self.slots.iter_mut().map(|s| &mut s.1));
        if let (Some(text), Some(range)) = (&mut self.semantic, semantic) {
            replace_ranges(text, range, css, self.slots.iter_mut().filter_map(|s| s.2.as_mut()));
        }
    }
}

fn can_edit_independently(name: &str, names: &[&str]) -> bool {
    if declarations::serializes_independently(name, names.iter().copied()) {
        return true;
    }
    // Physical 4-sided box/inset longhands serialize independently whenever no
    // overlapping property (`inset`/`margin`/`padding`/`all`/etc.) is present
    // AND not all 4 physical sides are present together (which Stylo would
    // collapse into the shorthand on serialization).
    let sides: Option<&[&str; 4]> = match name {
        "top" | "right" | "bottom" | "left" => Some(&["top", "right", "bottom", "left"]),
        "margin-top" | "margin-right" | "margin-bottom" | "margin-left" => {
            Some(&["margin-top", "margin-right", "margin-bottom", "margin-left"])
        }
        "padding-top" | "padding-right" | "padding-bottom" | "padding-left" => {
            Some(&["padding-top", "padding-right", "padding-bottom", "padding-left"])
        }
        _ => None,
    };
    let Some(sides) = sides else { return false };
    if names.iter().any(|&other| other != name && declarations::overlaps(other, name)) {
        return false;
    }
    !sides.iter().all(|side| names.contains(side))
}

/// A declaration block as CSSOM sees it: Stylo's declarations, then the
/// [`UNPARSED`] ones kept as written.
struct Block {
    parsed: DeclarationBlock,
    kept: Vec<Declaration>,
}

impl Block {
    fn parse(text: &str) -> Block {
        Self::parse_with_quirks(text, false)
    }
    fn parse_with_quirks(text: &str, quirks: bool) -> Block {
        let kept = if text.is_empty() {
            Vec::new()
        } else {
            parse_declarations(text).into_iter().filter(|d| unparsed(&d.name)).collect()
        };
        Block { parsed: DeclarationBlock::parse_with_quirks(text, quirks), kept }
    }
    fn names(&self) -> Vec<String> {
        let mut names = self.parsed.names();
        names.extend(self.kept.iter().map(|d| d.name.clone()));
        names
    }
    fn css_text(&self) -> String {
        self.with_kept(self.parsed.css_text())
    }
    fn css_with_typed(&self, typed: Option<&TypedStyleValues>) -> String {
        match typed {
            Some(values) => self.with_kept(self.parsed.css_with_typed_values(values)),
            None => self.css_text(),
        }
    }
    fn with_kept(&self, parsed: String) -> String {
        let kept = serialize_declarations(&self.kept);
        match (parsed.is_empty(), kept.is_empty()) {
            (_, true) => parsed,
            (true, false) => kept,
            (false, false) => format!("{parsed} {kept}"),
        }
    }
}

/// What a CSSStyleDeclaration reads and writes.
enum StyleSource {
    /// An element's `style` attribute.
    Inline(NodeHold),
    /// The declaration block of a style rule of `owner`'s sheet.
    Rule { owner: SheetOwner, node: Rc<RuleNode> },
    /// A read-only `getComputedStyle()` declaration block.
    Computed(crate::layout_api::ComputedData),
}

impl StyleData {
    fn new(source: StyleSource) -> Self {
        Self {
            source,
            edits: RefCell::default(),
            read_cache: RefCell::default(),
            names_cache: RefCell::default(),
        }
    }
    fn inline_dom_version(&self) -> u64 {
        match &self.source {
            StyleSource::Inline(el) => el.page.dom.borrow().version(),
            _ => 0,
        }
    }
    pub(crate) fn new_computed(computed: crate::layout_api::ComputedData) -> Self {
        Self::new(StyleSource::Computed(computed))
    }
    pub(crate) fn as_computed(&self) -> Option<&crate::layout_api::ComputedData> {
        match &self.source {
            StyleSource::Computed(c) => Some(c),
            _ => None,
        }
    }

    fn quirks(&self) -> bool {
        match &self.source {
            StyleSource::Inline(el) => {
                let dom = el.page.dom.borrow();
                let doc = dom.node_document(el.id).unwrap_or_else(|_| el.page.document());
                dom.is_quirks_mode(doc)
            }
            StyleSource::Rule { owner: SheetOwner::Node(hold, _), .. } => {
                let dom = hold.page.dom.borrow();
                let doc = dom.node_document(hold.id).unwrap_or_else(|_| hold.page.document());
                dom.is_quirks_mode(doc)
            }
            _ => false,
        }
    }

    fn is_keyframe(&self) -> bool {
        matches!(&self.source, StyleSource::Rule { node, .. } if matches!(node.kind, RuleKind::Other { rule_type: 8, .. }))
    }

    fn is_page_rule(&self) -> bool {
        matches!(&self.source, StyleSource::Rule { node, .. } if is_page(node))
    }

    fn is_font_face(&self) -> bool {
        matches!(&self.source, StyleSource::Rule { node, .. } if matches!(node.kind, RuleKind::Other { rule_type: 5, .. }))
    }

    fn is_function_descriptors(&self) -> bool {
        matches!(&self.source, StyleSource::Rule { node, .. } if matches!(node.kind, RuleKind::FunctionDeclarations(_)))
    }

    fn is_private_block(&self) -> bool {
        matches!(&self.source, StyleSource::Rule { node, .. } if matches!(node.kind, RuleKind::Private { .. } | RuleKind::PrivateDeclarations(_)))
    }

    fn font_block(&self, text: &str) -> Option<pyro_dom::font_face::DescriptorBlock> {
        let StyleSource::Rule { owner, node } = &self.source else { return None };
        if !matches!(node.kind, RuleKind::Other { rule_type: 5, .. }) { return None; }
        Some(owner.font_descriptors(text))
    }

    fn names_len(&self) -> usize {
        self.with_names(|names| names.len())
    }

    fn with_names<R>(&self, f: impl FnOnce(&[String]) -> R) -> R {
        if matches!(self.source, StyleSource::Computed(_)) {
            return f(&[]);
        }
        if let StyleSource::Inline(el) = &self.source {
            crate::csp::resolve_inline_styles(&el.page);
            let dom = el.page.dom.borrow();
            let ver = dom.version();
            if let Some((cached_ver, _, _, ref names)) = *self.names_cache.borrow() {
                if cached_ver == ver && ver != 0 {
                    return f(names);
                }
            }
            if dom.style_attribute_blocked(el.id) {
                return f(&[]);
            }
            let Ok(e) = dom.element(el.id) else { return f(&[]) };
            let text = e.semantic_inline_style()
                .or_else(|| e.attr_local(&markup5ever::local_name!("style")))
                .unwrap_or("");
            if text.is_empty() {
                return f(&[]);
            }
            let doc = dom.node_document(el.id).unwrap_or_else(|_| el.page.document());
            let quirks = dom.is_quirks_mode(doc);
            let names = {
                let cache = self.read_cache.borrow();
                if let Some(c) = cache.as_ref().filter(|c| c.quirks == quirks && ((c.dom_version == ver && ver != 0) || c.text == text)) {
                    c.block.names()
                } else {
                    drop(cache);
                    let block = Block::parse_with_quirks(text, quirks);
                    let names = block.names();
                    *self.read_cache.borrow_mut() = Some(CachedBlock {
                        dom_version: ver,
                        text: text.to_owned(),
                        quirks,
                        block,
                    });
                    names
                }
            };
            let res = f(&names);
            *self.names_cache.borrow_mut() = Some((ver, text.to_owned(), quirks, names));
            return res;
        }
        let text = self.text();
        if text.is_empty() {
            return f(&[]);
        }
        if self.is_function_descriptors() {
            return f(&FunctionDescriptorBlock::parse(&text).names());
        }
        if self.is_private_block() {
            return f(&PrivateBlock::parse(&text).names());
        }
        if let Some(rule) = self.declaration_rule() {
            return f(&DeclarationBlock::parse_in_rule(&text, rule).names());
        }
        if let Some(block) = self.font_block(&text) {
            return f(&block.names());
        }
        let quirks = self.quirks();
        {
            let cache = self.names_cache.borrow();
            if let Some((_, cached_text, cached_quirks, names)) = &*cache {
                if *cached_quirks == quirks && *cached_text == text {
                    return f(names);
                }
            }
        }
        let names = Block::parse_with_quirks(&text, quirks).names();
        let res = f(&names);
        *self.names_cache.borrow_mut() = Some((0, text, quirks, names));
        res
    }

    fn css_text(&self) -> String {
        if matches!(self.source, StyleSource::Computed(_)) { return String::new(); }
        let (text, _, typed) = self.text_and_backing();
        if self.is_function_descriptors() { return FunctionDescriptorBlock::parse(&text).css_text(); }
        if self.is_private_block() { return PrivateBlock::parse(&text).css_text(); }
        if let Some(rule) = self.declaration_rule() { return DeclarationBlock::parse_in_rule(&text, rule).css_text(); }
        self.font_block(&text).map_or_else(|| Block::parse_with_quirks(&text, self.quirks()).css_with_typed(typed.as_ref()), |block| block.css_text())
    }
    fn is_position_try(&self) -> bool {
        matches!(&self.source, StyleSource::Rule { node, .. } if matches!(&node.kind, RuleKind::Other { rule_type: 0, text } if text.borrow().starts_with("@position-try ")))
    }

    fn declaration_rule(&self) -> Option<CssRuleType> {
        if self.is_keyframe() { return Some(CssRuleType::Keyframe); }
        if self.is_page_rule() { return Some(CssRuleType::Page); }
        if matches!(&self.source, StyleSource::Rule { node, .. } if matches!(node.kind, RuleKind::Other { rule_type: MARGIN_RULE, .. })) {
            return Some(CssRuleType::Margin);
        }
        self.is_position_try().then_some(CssRuleType::PositionTry)
    }

    /// Whether the property attribute `name` exists on this declaration object: a `@page` block keeps every
    /// declaration (as Chrome's CSSOM does) and exposes the properties of the page box (css-page-3: the
    /// `size`, `page-orientation`, `marks` and `bleed` descriptors and the margin, padding, border, outline
    /// and background properties, `pagerule.style.paddingLeft` in css/css-page/parsing/margin-rules-002),
    /// not the rest (`style.cssFloat` is `undefined` there, css/cssom/page-descriptors).
    fn exposes(&self, name: &str) -> bool {
        if self.is_function_descriptors() || self.is_private_block() { return false; }
        !self.is_page_rule()
            || matches!(name, "size" | "page-orientation" | "marks" | "bleed")
            || ["margin", "padding", "border", "outline", "background"].iter().any(|group| name.strip_prefix(group).is_some_and(|rest| rest.is_empty() || rest.starts_with('-')))
    }

    fn allows(&self, name: &str) -> bool {
        if self.is_function_descriptors() { return name.eq_ignore_ascii_case("result") || name.starts_with("--"); }
        if self.is_private_block() { return PrivateBlock::is_valid_name(name); }
        if self.is_font_face() { return pyro_dom::font_face::DescriptorBlock::supports(name); }
        self.declaration_rule().is_none_or(|rule| DeclarationBlock::allowed_in_rule(name, rule))
    }
    /// The block's text: the `style` attribute, or the rule's block.
    fn text(&self) -> String { self.text_and_backing().0 }

    fn text_and_backing(&self) -> (String, Option<bool>, Option<TypedStyleValues>) {
        match &self.source {
            StyleSource::Inline(el) => {
                // pyro: a `style` attribute CSP blocked declares nothing (as Chrome: the element's
                // inline style is empty), from the moment it was set.
                crate::csp::resolve_inline_styles(&el.page);
                let dom = el.page.dom.borrow();
                if dom.style_attribute_blocked(el.id) {
                    return (String::new(), None, None);
                }
                let Ok(e) = dom.element(el.id) else { return (String::new(), None, None) };
                (e.semantic_inline_style().or_else(|| e.attr_local(&markup5ever::local_name!("style")))
                    .unwrap_or("").to_owned(), e.checked_inline_style_backing(), e.typed_style_values().cloned())
            }
            StyleSource::Rule { owner, .. } if owner.access().is_err() => (String::new(), None, None),
            StyleSource::Rule { node, .. } => match &node.kind {
                RuleKind::Style { block, .. } | RuleKind::Declarations(block) =>
                    (block.borrow().clone(), node.checked_style_backing.get(), node.typed_values.borrow().clone()),
                RuleKind::FunctionDeclarations(block)
                | RuleKind::PrivateDeclarations(block)
                | RuleKind::Private { block, .. } => (block.borrow().clone(), None, None),
                RuleKind::Other { text, .. } => {
                    let text = text.borrow();
                    let Some((_, body)) = split_block(&text) else { return (String::new(), None, None) };
                    (if is_page(node) { page_parts(body).0 } else { body.trim().to_owned() }, None, None)
                }
                _ => (String::new(), None, None),
            },
            StyleSource::Computed(_) => (String::new(), None, None),
        }
    }

    /// An independently serialized longhand can be replaced in both strings directly.
    /// Keying by the actual source also checks edits through other wrappers and DOM APIs.
    fn replace_independent(
        &self,
        dom_version: u64,
        text: &str,
        signed: bool,
        name: &str,
        value: &str,
        important: bool,
        quirks: bool,
    ) -> JsResult<bool> {
        let mut cache = self.edits.borrow_mut();
        let cache_hit = cache.as_ref().is_some_and(|c| {
            c.semantic.is_some() == signed
                && ((dom_version != 0 && c.dom_version == dom_version) || c.source() == text)
        });
        if !cache_hit {
            if !text.contains(name) { return Ok(false) }
            let canonical = if signed {
                match &self.source {
                    StyleSource::Inline(el) => el.page.dom.borrow().get_attribute(el.id, "style").ok().flatten().unwrap_or("").to_owned(),
                    StyleSource::Rule { .. } => Block::parse_with_quirks(text, quirks).css_text(),
                    StyleSource::Computed(_) => return Ok(false),
                }
            } else { text.to_owned() };
            *cache = Some(Box::new(DeclarationEdits {
                dom_version,
                canonical,
                semantic: signed.then(|| text.to_owned()),
                slots: Vec::new(),
            }));
        }
        let edit = cache.as_mut().unwrap();
        let Some(slot) = edit.slot(name) else { return Ok(false) };
        enum Action {
            Invalid,
            Unchanged,
            NotIndependent,
            Updated(String, Option<String>),
        }
        let existing = &edit.canonical[edit.slots[slot].1.clone()];
        let mut css_buf = String::new();
        let action = match fast_declaration_compare_or_format(name, value, important, Some(existing), &mut css_buf) {
            Some(true) => Action::Unchanged,
            Some(false) => {
                edit.replace(slot, &css_buf);
                Action::Updated(edit.canonical.clone(), edit.semantic.clone())
            }
            None => cached_declaration_text(name, value, important, quirks, |css| {
                let Some(css) = css else { return Action::Invalid };
                if !css.strip_prefix(name).is_some_and(|tail| tail.starts_with(':')) {
                    return Action::NotIndependent;
                }
                if edit.canonical[edit.slots[slot].1.clone()] == *css {
                    return Action::Unchanged;
                }
                edit.replace(slot, css);
                Action::Updated(edit.canonical.clone(), edit.semantic.clone())
            }),
        };
        match action {
            Action::Invalid => Ok(true),
            Action::NotIndependent => Ok(false),
            // An unchanged public string may hide a typed-value change. Let the signed
            // path compare the parsed declaration as it does for uncached writes.
            Action::Unchanged => Ok(!signed),
            Action::Updated(canonical, semantic) => {
                drop(cache);
                self.write_semantic(canonical, semantic)?;
                if dom_version != 0 {
                    let new_ver = self.inline_dom_version();
                    if let Some(edit) = self.edits.borrow_mut().as_mut() {
                        edit.dom_version = new_ver;
                    }
                }
                Ok(true)
            }
        }
    }

    /// Computes an updated cascade-only declaration block and current document base URL
    /// when an incremental inline style mutation preserves older declarations' base URLs.
    fn compute_inline_url_cascade(&self, name: &str, value: &str, important: bool) -> Option<(String, String)> {
        let StyleSource::Inline(el) = &self.source else {
            return None;
        };
        {
            let dom = el.page.dom.borrow();
            let Ok(e) = dom.element(el.id) else { return None };
            if e.cascade_inline_style().is_none() && e.inline_style_base_url().is_none() {
                return None;
            }
        }
        let (source, cascade, old_base, cur_base) = el.page.dom.borrow().inline_style_url_state(el.id).ok()?;
        let base_differs = old_base.as_deref().is_some_and(|b| b != cur_base);
        if cascade.is_none() && !base_differs {
            return None;
        }
        let prev = cascade.as_deref().or(source.as_deref()).unwrap_or("");
        let frozen_prev = match old_base.as_deref() {
            Some(b) if b != cur_base => pyro_dom::stylo::declarations::freeze_css_urls(prev, b),
            _ => prev.to_owned(),
        };
        let mut block = Block::parse(&frozen_prev);
        if value.is_empty() {
            if unparsed(name) {
                block.kept.retain(|d| d.name != name);
            } else {
                block.parsed.remove(name);
            }
        } else {
            let frozen_val = if pyro_dom::Dom::contains_css_url_icase(value) {
                pyro_dom::stylo::declarations::freeze_css_urls(value, &cur_base)
            } else {
                value.to_owned()
            };
            if unparsed(name) {
                match block.kept.iter_mut().find(|d| d.name == name) {
                    Some(d) => {
                        d.value = frozen_val;
                        d.important = important;
                    }
                    None => block.kept.push(Declaration { name: name.into(), value: frozen_val, important }),
                }
            } else {
                block.parsed.set(name, &frozen_val, important)?;
            }
        }
        let new_cascade = block.parsed.css_for_reparse().map(|v| block.with_kept(v)).unwrap_or_else(|| block.css_text());
        Some((new_cascade, cur_base))
    }

    /// Serializes `block` back into the attribute or the rule.
    fn write(&self, block: &Block) -> JsResult<()> {
        self.write_with_url(block, None)
    }
    fn write_with_url(&self, block: &Block, inline_cascade: Option<(String, String)>) -> JsResult<()> {
        let canonical = block.css_text();
        let semantic = block.parsed.css_for_reparse().map(|css| block.with_kept(css)).filter(|css| *css != canonical);
        self.write_origins_with_url(canonical, semantic, None, inline_cascade)
    }
    /// Writes `text` unless it is what the block already holds (`before`):
    /// an unchanged block is no attribute mutation.
    fn write_text(&self, before: &str, text: String, inline_cascade: Option<(String, String)>) -> JsResult<()> {
        if text == before && inline_cascade.is_none() {
            return Ok(());
        }
        self.write_raw_with_url(text, inline_cascade)
    }
    /// Rule blocks are the renderer's input. CSSOM reads serialize that input canonically.
    fn write_semantic(&self, canonical: String, semantic: Option<String>) -> JsResult<()> {
        self.write_origins(canonical, semantic, None)
    }

    fn write_origins(&self, canonical: String, semantic: Option<String>, typed: Option<TypedStyleValues>) -> JsResult<()> {
        self.write_origins_with_url(canonical, semantic, typed, None)
    }

    fn write_origins_with_url(
        &self,
        canonical: String,
        semantic: Option<String>,
        typed: Option<TypedStyleValues>,
        inline_cascade: Option<(String, String)>,
    ) -> JsResult<()> {
        match &self.source {
            StyleSource::Inline(el) => {
                if let Some((new_cascade, cur_base)) = inline_cascade {
                    let cssom_src = semantic.as_deref().unwrap_or(&canonical);
                    let cascade = (new_cascade != cssom_src).then_some(new_cascade);
                    let base_url = (cascade.is_some() || pyro_dom::Dom::contains_css_url_icase(cssom_src))
                        .then(|| std::sync::Arc::<str>::from(cur_base.as_str()));
                    el.page.dom.borrow_mut().set_cssom_inline_style_full(el.id, canonical, semantic, typed, cascade, base_url).js()
                } else {
                    el.page.dom.borrow_mut().set_cssom_inline_style_with_typed_values(el.id, canonical, semantic, typed).js()
                }
            }
            StyleSource::Rule { node, .. } => match &node.kind {
                RuleKind::Style { .. } | RuleKind::Declarations(_) => {
                    let signed = semantic.is_some();
                    self.write_raw(semantic.unwrap_or(canonical))?;
                    node.checked_style_backing.set(Some(signed));
                    *node.typed_values.borrow_mut() = typed;
                    Ok(())
                }
                _ => self.write_raw(canonical),
            },
            StyleSource::Computed(_) => Err(JsError::dom("NoModificationAllowedError", "These styles are computed, and therefore read-only.")),
        }
    }
    fn write_raw(&self, text: String) -> JsResult<()> {
        self.write_raw_with_url(text, None)
    }
    fn write_raw_with_url(&self, text: String, inline_cascade: Option<(String, String)>) -> JsResult<()> {
        match &self.source {
            StyleSource::Computed(_) => Err(JsError::dom("NoModificationAllowedError", "These styles are computed, and therefore read-only.")),
            StyleSource::Inline(el) => {
                if let Some((new_cascade, cur_base)) = inline_cascade {
                    let cascade = (new_cascade != text).then_some(new_cascade);
                    let base_url = (cascade.is_some() || pyro_dom::Dom::contains_css_url_icase(&text))
                        .then(|| std::sync::Arc::<str>::from(cur_base.as_str()));
                    el.page.dom.borrow_mut().set_cssom_inline_style_full(el.id, text, None, None, cascade, base_url).js()
                } else {
                    el.page.dom.borrow_mut().set_cssom_inline_style(el.id, text, None).js()
                }
            }
            StyleSource::Rule { owner, node } => {
                owner.access()?;
                match &node.kind {
                    RuleKind::Style { block, .. } | RuleKind::Declarations(block) => {
                        *block.borrow_mut() = text;
                        node.checked_style_backing.set(Some(false));
                        node.typed_values.borrow_mut().take();
                    }
                    RuleKind::FunctionDeclarations(block)
                    | RuleKind::PrivateDeclarations(block)
                    | RuleKind::Private { block, .. } => {
                        *block.borrow_mut() = text;
                    }
                    RuleKind::Other { .. } if is_page(node) => write_page(&*owner.rules()?, node, Some(&text)),
                    RuleKind::Other { text: rule, .. } => {
                        let head = split_block(&rule.borrow()).map(|(h, _)| h.to_owned());
                        let Some(head) = head else { return Ok(()) };
                        *rule.borrow_mut() =
                            if text.trim().is_empty() { format!("{head} {{ }}") } else { format!("{head} {{ {} }}", text.trim()) };
                        // A margin rule lives in its `@page` rule's text.
                        if let Some(page) = node.parent.borrow().upgrade().filter(|p| is_page(p)) {
                            write_page(&*owner.rules()?, &page, None);
                        }
                    }
                    RuleKind::Features(_) | RuleKind::Counter(_) | RuleKind::Group { .. } | RuleKind::Function { .. } | RuleKind::Mixin { .. } | RuleKind::Result { .. } | RuleKind::Apply { .. } | RuleKind::Contents { .. } | RuleKind::Property(_) | RuleKind::Palette(_) | RuleKind::CustomMedia { .. } | RuleKind::ViewTransition { .. } => return Ok(()),
                }
                owner.commit(&*owner.rules()?);
                Ok(())
            }
        }
    }
    /// The declarations of `text` that can change what `name` reads (those
    /// setting one of its longhands), as a block's text.
    fn relevant(text: &str, name: &str) -> Option<String> {
        let relevant: Vec<Declaration> = pyro_dom::style::parse_declarations(text)
            .into_iter()
            .filter_map(|mut d| {
                if !d.name.starts_with("--") {
                    d.name.make_ascii_lowercase();
                }
                declarations::overlaps(&d.name, name).then_some(d)
            })
            .collect();
        (!relevant.is_empty()).then(|| {
            let mut block = serialize_declarations(&relevant);
            // No `;` after the last declaration: a url, string or block left open at the end of the source
            // (`background-image: url(foo`, valid at EOF) would swallow it and read as `url("foo;")`.
            block.pop();
            block
        })
    }
    fn with_read_source<R>(&self, f: impl FnOnce(&str, Option<&TypedStyleValues>) -> R) -> R {
        match &self.source {
            StyleSource::Inline(el) => {
                crate::csp::resolve_inline_styles(&el.page);
                let dom = el.page.dom.borrow();
                if dom.style_attribute_blocked(el.id) {
                    return f("", None);
                }
                let Ok(e) = dom.element(el.id) else { return f("", None) };
                let text = e.semantic_inline_style()
                    .or_else(|| e.attr_local(&markup5ever::local_name!("style")))
                    .unwrap_or("");
                f(text, e.typed_style_values())
            }
            StyleSource::Rule { owner, .. } if owner.access().is_err() => f("", None),
            StyleSource::Rule { node, .. } => match &node.kind {
                RuleKind::Style { block, .. } | RuleKind::Declarations(block) => {
                    let b = block.borrow();
                    let tv = node.typed_values.borrow();
                    f(&b, tv.as_ref())
                }
                RuleKind::FunctionDeclarations(block)
                | RuleKind::PrivateDeclarations(block)
                | RuleKind::Private { block, .. } => f(&block.borrow(), None),
                RuleKind::Other { text, .. } => {
                    let text = text.borrow();
                    let Some((_, body)) = split_block(&text) else { return f("", None) };
                    if is_page(node) {
                        f(&page_parts(body).0, None)
                    } else {
                        f(body.trim(), None)
                    }
                }
                _ => f("", None),
            },
            StyleSource::Computed(_) => f("", None),
        }
    }

    fn with_cached_block<R>(&self, dom_version: u64, text: &str, quirks: bool, f: impl FnOnce(&DeclarationBlock) -> R) -> Option<R> {
        if text.bytes().any(|b| matches!(b, b'(' | b'"' | b'\'' | b'\\')) {
            return None;
        }
        {
            let cache = self.read_cache.borrow();
            if let Some(c) = &*cache {
                if c.quirks == quirks && ((dom_version != 0 && c.dom_version == dom_version) || c.text == text) {
                    return Some(f(&c.block.parsed));
                }
            }
        }
        let block = Block::parse_with_quirks(text, quirks);
        let res = f(&block.parsed);
        *self.read_cache.borrow_mut() = Some(CachedBlock {
            dom_version,
            text: text.to_owned(),
            quirks,
            block,
        });
        Some(res)
    }

    /// Extracts the value of an independent longhand declaration (`"name: value;"`)
    /// from `DeclarationEdits` without invoking Stylo's block parser.
    fn extract_independent_value<'a>(decl: &'a str, name: &str) -> Option<&'a str> {
        let rest = decl.strip_prefix(name)?.trim_start().strip_prefix(':')?.trim();
        let val = rest.strip_suffix(';').unwrap_or(rest).trim_end();
        (!val.contains('!')).then_some(val)
    }

    /// Fast `getPropertyValue(name)` directly into a JS string when possible.
    fn get_js<'s>(&self, s: &Scope<'s>, name: &str) -> Value<'s> {
        if let StyleSource::Inline(el) = &self.source {
            if !unparsed(name) {
                crate::csp::resolve_inline_styles(&el.page);
                let dom = el.page.dom.borrow();
                let ver = dom.version();
                if !dom.style_attribute_blocked(el.id) {
                    if let Ok(e) = dom.element(el.id) {
                        if e.typed_style_values().is_none() {
                            if let Some(edit) = self.edits.borrow().as_ref() {
                                if ver != 0 && edit.dom_version == ver {
                                    if let Some((_, range, _)) = edit.slots.iter().find(|(n, ..)| n == name) {
                                        if let Some(val) = Self::extract_independent_value(&edit.canonical[range.clone()], name) {
                                            return s.string(val);
                                        }
                                    }
                                }
                            }
                            let text = e
                                .semantic_inline_style()
                                .or_else(|| e.attr_local(&markup5ever::local_name!("style")))
                                .unwrap_or("");
                            if text.is_empty() {
                                return s.string("");
                            }
                            if let Some(edit) = self.edits.borrow().as_ref() {
                                if edit.source() == text {
                                    if let Some((_, range, _)) = edit.slots.iter().find(|(n, ..)| n == name) {
                                        if let Some(val) = Self::extract_independent_value(&edit.canonical[range.clone()], name) {
                                            return s.string(val);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        s.string(&self.get(name))
    }

    /// `getPropertyValue(name)`. Only the declarations that can change the
    /// answer are parsed.
    fn get(&self, name: &str) -> String {
        if self.is_function_descriptors() {
            return FunctionDescriptorBlock::parse(&self.text()).get(name);
        }
        if self.is_private_block() {
            return PrivateBlock::parse(&self.text()).get(name);
        }
        let decl_rule = self.declaration_rule();
        let is_font = self.is_font_face();
        let dom_version = self.inline_dom_version();
        self.with_read_source(|text, typed| {
            if let Some((_, value)) = typed.and_then(|v| v.iter().find(|(n, _)| n == name)) {
                return value.clone();
            }
            if text.is_empty() {
                return String::new();
            }
            if let Some(rule) = decl_rule {
                return DeclarationBlock::parse_in_rule(text, rule).value(name);
            }
            if is_font {
                if let Some(block) = self.font_block(text) {
                    return block.get(name);
                }
            }
            if unparsed(name) {
                return parse_declarations(text).into_iter().find(|d| d.name == name).map(|d| d.value).unwrap_or_default();
            }
            if let Some(edit) = self.edits.borrow().as_ref() {
                if (dom_version != 0 && edit.dom_version == dom_version) || edit.source() == text {
                    if let Some((_, range, _)) = edit.slots.iter().find(|(n, ..)| n == name) {
                        if let Some(val) = Self::extract_independent_value(&edit.canonical[range.clone()], name) {
                            return val.to_owned();
                        }
                    }
                }
            }
            let quirks = self.quirks();
            if let Some(val) = self.with_cached_block(dom_version, text, quirks, |b| b.value(name)) {
                return val;
            }
            Self::relevant(text, name).map(|t| DeclarationBlock::parse_with_quirks(&t, quirks).value(name)).unwrap_or_default()
        })
    }
    /// `getPropertyPriority(name) == "important"`.
    fn important(&self, name: &str) -> bool {
        if self.is_function_descriptors() || self.is_private_block() || self.is_font_face() {
            return false;
        }
        let decl_rule = self.declaration_rule();
        let dom_version = self.inline_dom_version();
        self.with_read_source(|text, _| {
            if text.is_empty() {
                return false;
            }
            if let Some(rule) = decl_rule {
                return DeclarationBlock::parse_in_rule(text, rule).important(name);
            }
            if unparsed(name) {
                return parse_declarations(text).iter().any(|d| d.name == name && d.important);
            }
            let quirks = self.quirks();
            if let Some(imp) = self.with_cached_block(dom_version, text, quirks, |b| b.important(name)) {
                return imp;
            }
            Self::relevant(text, name).is_some_and(|t| DeclarationBlock::parse_with_quirks(&t, quirks).important(name))
        })
    }
    /// The declarations of `text` as written, but those of no property.
    fn written(text: &str) -> Vec<Declaration> {
        let mut decls = parse_declarations(text);
        decls.retain(|d| css_property(&d.name));
        decls
    }
    fn signed_block(text: &str, known: Option<bool>, quirks: bool) -> Option<Block> {
        match known {
            Some(false) => None,
            Some(true) => Some(Block::parse_with_quirks(text, quirks)),
            None if declarations::may_need_signed_zero_backing(text) => {
                let block = Block::parse_with_quirks(text, quirks);
                block.parsed.css_for_reparse().is_some().then_some(block)
            }
            None => None,
        }
    }

    pub(crate) fn typed_text(&self, name: &str) -> JsResult<Option<String>> {
        let find = |typed: Option<&TypedStyleValues>| {
            typed.and_then(|values| values.iter().find(|(n, _)| n == name)).map(|(_, v)| v.clone())
        };
        Ok(match &self.source {
            StyleSource::Inline(el) => find(el.page.dom.borrow().element(el.id).js()?.typed_style_values()),
            StyleSource::Rule { owner, node } => { owner.access()?; find(node.typed_values.borrow().as_ref()) }
            StyleSource::Computed(_) => None,
        })
    }

    /// Mutate parsed values for cascade and retain the specified serialization for
    /// typed longhands. CSS text writes revoke the origin for every affected longhand.
    fn edit_typed(
        &self, text: &str, name: &str, value: &str, important: bool,
        prior: Option<TypedStyleValues>, from_object: bool,
    ) -> JsResult<String> {
        let inline_cascade = self.compute_inline_url_cascade(name, value, important);
        let quirks = self.quirks();
        let mut block = Block::parse_with_quirks(text, quirks);
        let mut typed = prior.as_ref().map_or_else(Vec::new, |v| v.as_ref().clone());
        let old = typed.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone()).unwrap_or_else(|| block.parsed.value(name));
        let changed = if unparsed(name) {
            let i = block.kept.iter().position(|d| d.name == name);
            if value.is_empty() {
                if let Some(i) = i { let old = block.kept.remove(i).value; self.publish_typed(&block, typed, inline_cascade)?; return Ok(old) }
                return Ok(old);
            }
            let decl = Declaration { name: name.into(), value: value.into(), important };
            if let Some(i) = i { block.kept[i] = decl; } else { block.kept.push(decl); }
            true
        } else if value.is_empty() {
            block.parsed.remove(name)
        } else {
            let Some(changed) = block.parsed.set_with_quirks(name, value, important, quirks) else { return Ok(old) };
            changed
        };
        typed.retain(|(n, _)| (from_object && n == name) || !declarations::overlaps(n, name));
        if from_object {
            if let Some((_, old_value)) = typed.iter_mut().find(|(n, _)| n == name) {
                value.clone_into(old_value);
            } else {
                typed.push((name.to_owned(), value.to_owned()));
            }
        }
        if changed || typed.as_slice() != prior.as_ref().map_or(&[][..], |v| v.as_slice()) || inline_cascade.is_some() {
            self.publish_typed(&block, typed, inline_cascade)?;
        }
        Ok(old)
    }

    fn publish_typed(&self, block: &Block, values: Vec<(String, String)>, inline_cascade: Option<(String, String)>) -> JsResult<()> {
        let typed = (!values.is_empty()).then(|| std::sync::Arc::new(values));
        let canonical = block.css_with_typed(typed.as_ref());
        let semantic = block.parsed.css_for_reparse().map(|v| block.with_kept(v)).filter(|v| *v != canonical);
        self.write_origins_with_url(canonical, semantic, typed, inline_cascade)
    }

    pub(crate) fn set_typed(&self, name: &str, value: &str) -> JsResult<()> {
        if matches!(self.source, StyleSource::Computed(_)) {
            return Err(JsError::dom("NoModificationAllowedError", "These styles are computed, and therefore read-only."));
        }
        if !self.allows(name) || self.declaration_rule().is_some() { return Ok(()); }
        let (source, _, typed) = self.text_and_backing();
        self.edit_typed(&source, name, value, false, typed, true)?;
        Ok(())
    }

    /// `setProperty(name, value, priority)`: an empty value removes the
    /// property; an invalid one, or a name that is no property, changes
    /// nothing. When no other declaration sets a longhand of `name`, the new
    /// declaration replaces its own in place and the others stay as written;
    /// otherwise the whole block is parsed, updated and serialized.
    fn set(&self, name: &str, value: &str, important: bool) -> JsResult<()> {
        if matches!(self.source, StyleSource::Computed(_)) {
            return Err(JsError::dom("NoModificationAllowedError", "These styles are computed, and therefore read-only."));
        }
        if !self.allows(name) || (important && (self.is_position_try() || self.is_keyframe() || self.is_function_descriptors())) {
            return Ok(());
        }
        if self.is_function_descriptors() {
            if value.is_empty() {
                self.remove(name)?;
                return Ok(());
            }
            let mut block = FunctionDescriptorBlock::parse(&self.text());
            if block.set(name, value) {
                self.write_raw(block.css_text())?;
            }
            return Ok(());
        }
        if self.is_private_block() {
            if value.is_empty() {
                self.remove(name)?;
                return Ok(());
            }
            let mut block = PrivateBlock::parse(&self.text());
            if block.set(name, value) {
                self.write_raw(block.css_text())?;
            }
            return Ok(());
        }
        let value = if name.starts_with("--") && !value.trim().is_empty() { value } else { value.trim() };
        if let Some(rule) = self.declaration_rule().filter(|_| !value.is_empty()) {
            let mut block = DeclarationBlock::parse_in_rule(&self.text(), rule);
            if block.set_in_rule(name, value, important, rule) == Some(true) { self.write_raw(block.source_text())?; }
            return Ok(());
        }
        if self.is_font_face() {
            let text = self.text();
            if let Some(mut block) = self.font_block(&text) {
                if (!important || value.is_empty()) && block.update(name, value) { self.write_raw(block.css_text())?; }
            }
            return Ok(());
        }
        if value.is_empty() {
            self.remove(name)?;
            return Ok(());
        }
        if !css_property(name) {
            return Ok(());
        }
        if name.eq_ignore_ascii_case("image-animation") {
            if let StyleSource::Inline(el) = &self.source {
                el.page.note_image_animation(el.id, value);
            }
        }
        let inline_cascade = self.compute_inline_url_cascade(name, value, important);
        let may_need_backing = declarations::may_need_signed_zero_backing(value)
            || ((name.eq_ignore_ascii_case("page-break-before")
                || name.eq_ignore_ascii_case("page-break-after")
                || name.eq_ignore_ascii_case("page-break-inside"))
                && value.as_bytes().windows(4).any(|w| w.eq_ignore_ascii_case(b"var(")));
        // Zero-clone fast path for inline styles with an independent longhand slot.
        if inline_cascade.is_none() && !may_need_backing && !unparsed(name) {
            if let StyleSource::Inline(el) = &self.source {
                crate::csp::resolve_inline_styles(&el.page);
                let fast_hit = {
                    let dom = el.page.dom.borrow();
                    let ver = dom.version();
                    if !dom.style_attribute_blocked(el.id) {
                        if let Ok(e) = dom.element(el.id) {
                            if e.typed_style_values().is_none() {
                                if let Some(signed) = e.checked_inline_style_backing() {
                                    let text = e.semantic_inline_style()
                                        .or_else(|| e.attr_local(&markup5ever::local_name!("style")))
                                        .unwrap_or("");
                                    if text.len() <= 8192 {
                                        let doc = dom.node_document(el.id).unwrap_or_else(|_| el.page.document());
                                        let quirks = dom.is_quirks_mode(doc);
                                        // Check edits while borrowing `dom` (no `text` clone); drop `dom` before writing.
                                        let mut cache = self.edits.borrow_mut();
                                        let cache_hit = cache.as_ref().is_some_and(|c| {
                                            c.semantic.is_some() == signed
                                                && ((ver != 0 && c.dom_version == ver) || c.source() == text)
                                        });
                                        if !cache_hit && text.contains(name) {
                                            let canonical = if signed {
                                                e.attr_local(&markup5ever::local_name!("style")).unwrap_or("").to_owned()
                                            } else {
                                                text.to_owned()
                                            };
                                            *cache = Some(Box::new(DeclarationEdits {
                                                dom_version: ver,
                                                canonical,
                                                semantic: signed.then(|| text.to_owned()),
                                                slots: Vec::new(),
                                            }));
                                        }
                                        if let Some(edit) = cache.as_mut().filter(|c| {
                                            c.semantic.is_some() == signed
                                                && ((ver != 0 && c.dom_version == ver) || c.source() == text)
                                        }) {
                                            if let Some(slot) = edit.slot(name) {
                                                let existing = &edit.canonical[edit.slots[slot].1.clone()];
                                                let mut css_buf = String::new();
                                                enum FastAction {
                                                    Done,
                                                    Fallback,
                                                    Updated(String, Option<String>),
                                                }
                                                let action = match fast_declaration_compare_or_format(
                                                    name,
                                                    value,
                                                    important,
                                                    Some(existing),
                                                    &mut css_buf,
                                                ) {
                                                    Some(true) => if !signed { FastAction::Done } else { FastAction::Fallback },
                                                    Some(false) => {
                                                        edit.replace(slot, &css_buf);
                                                        FastAction::Updated(edit.canonical.clone(), edit.semantic.clone())
                                                    }
                                                    None => cached_declaration_text(name, value, important, quirks, |css| {
                                                        let Some(css) = css else { return FastAction::Done };
                                                        if !css.strip_prefix(name).is_some_and(|tail| tail.starts_with(':')) {
                                                            return FastAction::Fallback;
                                                        }
                                                        if edit.canonical[edit.slots[slot].1.clone()] == *css {
                                                            return if !signed { FastAction::Done } else { FastAction::Fallback };
                                                        }
                                                        edit.replace(slot, css);
                                                        FastAction::Updated(edit.canonical.clone(), edit.semantic.clone())
                                                    }),
                                                };
                                                match action {
                                                    FastAction::Done => Some(None),
                                                    FastAction::Updated(canonical, semantic) => Some(Some((canonical, semantic))),
                                                    FastAction::Fallback => None,
                                                }
                                            } else {
                                                None
                                            }
                                        } else {
                                            None
                                        }
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                };
                if let Some(to_write) = fast_hit {
                    if let Some((canonical, semantic)) = to_write {
                        self.write_semantic(canonical, semantic)?;
                        let new_ver = self.inline_dom_version();
                        if let Some(edit) = self.edits.borrow_mut().as_mut() {
                            edit.dom_version = new_ver;
                        }
                    }
                    return Ok(());
                }
            }
        }
        let dom_version = self.inline_dom_version();
        let (text, known, typed) = self.text_and_backing();
        if typed.is_some() { self.edit_typed(&text, name, value, important, typed, false)?; return Ok(()) }
        let quirks = self.quirks();
        if inline_cascade.is_none() {
            if let Some(signed) = known {
                if !may_need_backing && text.len() <= 8192 && !unparsed(name)
                    && self.replace_independent(dom_version, &text, signed, name, value, important, quirks)? {
                    return Ok(());
                }
            }
        }
        let mut incoming = None;
        let mut signed = Self::signed_block(&text, known, quirks);
        if signed.is_none() && !unparsed(name) && may_need_backing {
            let mut declaration = DeclarationBlock::parse("");
            if declaration.set_with_quirks(name, value, important, quirks).is_none() { return Ok(()); }
            if declaration.css_for_reparse().is_some() { signed = Some(Block::parse_with_quirks(&text, quirks)); }
            incoming = Some(declaration);
        }
        if let Some(mut block) = signed {
            if unparsed(name) {
                match block.kept.iter_mut().find(|d| d.name == name) {
                    Some(d) if d.value == value && d.important == important => {
                        if inline_cascade.is_none() {
                            return Ok(());
                        }
                    }
                    Some(d) => { d.value = value.into(); d.important = important; }
                    None => block.kept.push(Declaration { name: name.into(), value: value.into(), important }),
                }
            } else {
                match block.parsed.set_with_quirks(name, value, important, quirks) {
                    Some(true) => {}
                    Some(false) if inline_cascade.is_some() => {}
                    _ => return Ok(()),
                }
            }
            return self.write_with_url(&block, inline_cascade);
        }
        if unparsed(name) {
            let mut decls = Self::written(&text);
            match decls.iter_mut().find(|d| d.name == name) {
                Some(d) => {
                    d.value = value.to_owned();
                    d.important = important;
                }
                None => decls.push(Declaration { name: name.to_owned(), value: value.to_owned(), important }),
            }
            return self.write_text(&text, serialize_declarations(&decls), inline_cascade);
        }
        let mut cached_block = self.read_cache.borrow_mut().take().filter(|c| {
            c.quirks == quirks && ((dom_version != 0 && c.dom_version == dom_version) || c.text == text)
        });
        if let Some(ref mut cached) = cached_block {
            match cached.block.parsed.set_with_quirks(name, value, important, quirks) {
                Some(true) => {
                    let canonical = cached.block.css_text();
                    let semantic = cached.block.parsed.css_for_reparse().map(|css| cached.block.with_kept(css)).filter(|css| *css != canonical);
                    let cached_text = semantic.as_deref().unwrap_or(&canonical).to_owned();
                    self.write_origins_with_url(canonical, semantic, None, inline_cascade)?;
                    cached.dom_version = self.inline_dom_version();
                    cached.text = cached_text;
                }
                Some(false) if inline_cascade.is_some() => {
                    let canonical = cached.block.css_text();
                    let semantic = cached.block.parsed.css_for_reparse().map(|css| cached.block.with_kept(css)).filter(|css| *css != canonical);
                    let cached_text = semantic.as_deref().unwrap_or(&canonical).to_owned();
                    self.write_origins_with_url(canonical, semantic, None, inline_cascade)?;
                    cached.dom_version = self.inline_dom_version();
                    cached.text = cached_text;
                }
                _ => {}
            }
            *self.read_cache.borrow_mut() = cached_block;
            return Ok(());
        }
        let decls = Self::written(&text);
        if decls.iter().any(|d| d.name != name && !unparsed(&d.name) && declarations::overlaps(&d.name, name)) {
            let mut block = Block::parse_with_quirks(&text, quirks);
            let res = block.parsed.set_with_quirks(name, value, important, quirks);
            let write_res = match res {
                Some(true) => self.write_with_url(&block, inline_cascade),
                Some(false) if inline_cascade.is_some() => self.write_with_url(&block, inline_cascade),
                _ => Ok(()),
            };
            if write_res.is_ok() && res.is_some() {
                let new_ver = self.inline_dom_version();
                let new_text = self.text();
                *self.read_cache.borrow_mut() = Some(CachedBlock {
                    dom_version: new_ver,
                    text: new_text,
                    quirks,
                    block,
                });
            }
            return write_res;
        }
        let declaration = match incoming {
            Some(block) => block.css_text(),
            None => match cached_declaration_text(name, value, important, quirks, |c| c.map(str::to_owned)) {
                Some(css) => css,
                None => return Ok(()),
            },
        };
        let mut out = Vec::with_capacity(decls.len() + 1);
        let mut replaced = false;
        for d in &decls {
            if d.name == name {
                if !replaced {
                    out.push(declaration.clone());
                }
                replaced = true;
            } else {
                out.push(serialize_declarations(std::slice::from_ref(d)));
            }
        }
        if !replaced {
            out.push(declaration);
        }
        self.write_text(&text, out.join(" "), inline_cascade)
    }
    /// `removeProperty(name)`: the value it had.
    fn remove(&self, name: &str) -> JsResult<String> {
        if matches!(self.source, StyleSource::Computed(_)) {
            return Err(JsError::dom(
                "NoModificationAllowedError",
                format!("These styles are computed, and therefore the '{name}' property is read-only."),
            ));
        }
        let (text, known, typed) = self.text_and_backing();
        if self.is_function_descriptors() {
            let mut block = FunctionDescriptorBlock::parse(&text);
            let old = block.remove(name);
            self.write_raw(block.css_text())?;
            return Ok(old);
        }
        if self.is_private_block() {
            let mut block = PrivateBlock::parse(&text);
            let old = block.remove(name);
            self.write_raw(block.css_text())?;
            return Ok(old);
        }
        if typed.is_some() { return self.edit_typed(&text, name, "", false, typed, false) }
        if let Some(rule) = self.declaration_rule() {
            let mut block = DeclarationBlock::parse_in_rule(&text, rule);
            let old = block.value(name);
            if block.remove(name) { self.write_raw(block.source_text())?; }
            return Ok(old);
        }
        if let Some(mut block) = self.font_block(&text) {
            let old = block.get(name);
            if block.update(name, "") { self.write_raw(block.css_text())?; }
            return Ok(old);
        }
        if !text.contains(':') {
            return Ok(String::new());
        }
        let inline_cascade = self.compute_inline_url_cascade(name, "", false);
        let quirks = self.quirks();
        if let Some(mut block) = Self::signed_block(&text, known, quirks) {
            let old = if unparsed(name) {
                let Some(i) = block.kept.iter().position(|d| d.name == name) else { return Ok(String::new()) };
                block.kept.remove(i).value
            } else {
                let old = block.parsed.value(name);
                if !block.parsed.remove(name) { return Ok(old); }
                old
            };
            self.write_with_url(&block, inline_cascade)?;
            return Ok(old);
        }
        let mut decls = Self::written(&text);
        if unparsed(name) {
            let Some(i) = decls.iter().position(|d| d.name == name) else { return Ok(String::new()) };
            let old = decls.remove(i).value;
            self.write_text(&text, serialize_declarations(&decls), inline_cascade)?;
            return Ok(old);
        }
        if !decls.iter().any(|d| declarations::overlaps(&d.name, name)) {
            return Ok(String::new());
        }
        if decls.iter().all(|d| d.name == name || unparsed(&d.name) || !declarations::overlaps(&d.name, name)) {
            let old = Self::relevant(&text, name).map(|t| DeclarationBlock::parse_with_quirks(&t, quirks).value(name)).unwrap_or_default();
            decls.retain(|d| d.name != name);
            self.write_text(&text, serialize_declarations(&decls), inline_cascade)?;
            return Ok(old);
        }
        let mut block = Block::parse_with_quirks(&text, quirks);
        let old = block.parsed.value(name);
        if block.parsed.remove(name) {
            self.write_with_url(&block, inline_cascade)?;
        }
        Ok(old)
    }
    /// `cssText = text`: the block parsed from `text`, serialized.
    fn set_css_text(&self, text: &str) -> JsResult<()> {
        if matches!(self.source, StyleSource::Computed(_)) {
            return Err(JsError::dom("NoModificationAllowedError", "These styles are computed, and therefore read-only."));
        }
        if self.is_function_descriptors() {
            return self.write_raw(FunctionDescriptorBlock::parse(text).css_text());
        }
        if self.is_private_block() {
            return self.write_raw(PrivateBlock::parse(text).css_text());
        }
        if let Some(rule) = self.declaration_rule() {
            return self.write_raw(DeclarationBlock::parse_in_rule(text, rule).source_text());
        }
        if let Some(block) = self.font_block(text) { return self.write_raw(block.css_text()); }
        self.write(&Block::parse_with_quirks(text, self.quirks()))
    }
}

fn style_property_getter<'s, const I: usize>(s: &Scope<'s>, st: &StyleData) -> JsResult<Value<'s>> {
    let property = crate::layout_api::computed_property_names()[I];
    if let Some(c) = st.as_computed() {
        return Ok(crate::layout_api::computed_string(s, &c.value(s, property)));
    }
    if !st.allows(property) || !st.exposes(property) {
        return Ok(s.string(""));
    }
    Ok(st.get_js(s, property))
}

fn style_property_setter<'s, const I: usize>(_s: &Scope<'s>, st: &StyleData, v: Value<'s>) -> JsResult<()> {
    if matches!(st.source, StyleSource::Computed(_)) {
        return Err(JsError::dom("NoModificationAllowedError", "These styles are computed, and therefore read-only."));
    }
    let property = crate::layout_api::computed_property_names()[I];
    if !st.allows(property) || !st.exposes(property) {
        return Ok(());
    }
    if v.is_null() {
        st.set(property, "", false)
    } else {
        with_str(v, |value| st.set(property, value, false))
    }
}

type StyleGetter = for<'s> fn(&Scope<'s>, &StyleData) -> JsResult<Value<'s>>;
type StyleSetter = for<'s> fn(&Scope<'s>, &StyleData, Value<'s>) -> JsResult<()>;

macro_rules! style_getters_block {
    ($b:literal; $($i:literal),*) => { [ $( style_property_getter::<{ $b * 16 + $i }> as StyleGetter ),* ] };
}
macro_rules! style_setters_block {
    ($b:literal; $($i:literal),*) => { [ $( style_property_setter::<{ $b * 16 + $i }> as StyleSetter ),* ] };
}
macro_rules! style_accessors {
    ($($b:literal),*) => {
        (
            [ $( style_getters_block!($b; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15) ),* ],
            [ $( style_setters_block!($b; 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15) ),* ],
        )
    };
}

const MAX_STYLE_PROPERTIES: usize = 864;
static STYLE_ACCESSORS: ([[StyleGetter; 16]; MAX_STYLE_PROPERTIES / 16], [[StyleSetter; 16]; MAX_STYLE_PROPERTIES / 16]) = style_accessors!(
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30,
    31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53
);

fn expose_on_style_properties_prototype(property: &str) -> bool {
    pyro_dom::stylo::is_property(property)
        && !matches!(
            property,
            "size"
                | "page-orientation"
                | "scroll-snap-margin"
                | "scroll-snap-margin-top"
                | "scroll-snap-margin-right"
                | "scroll-snap-margin-bottom"
                | "scroll-snap-margin-left"
                | "-webkit-font-smoothing"
                | "-webkit-print-color-adjust"
                | "-webkit-user-drag"
        )
}

/// `CSSStyleProperties`: the declarations of a style attribute, style rule,
/// or computed style (`CSSStyleDeclaration` with `cssFloat` and WebIDL
/// property attributes on its prototype).
pub struct CssStyleProperties;
impl JsClass for CssStyleProperties {
    const NAME: &'static str = "CSSStyleProperties";
    type Data = StyleData;
    type Parent = CssStyleDeclaration;
    fn define(def: &mut ClassDef<Self>) {
        let computed_names = crate::layout_api::computed_property_names();
        let names = crate::layout_api::property_attribute_names();
        assert!(names.len() <= MAX_STYLE_PROPERTIES, "CSS properties beyond getter table: raise MAX_STYLE_PROPERTIES");
        let ordinary = computed_names.len() - crate::computed_properties::EPUB_ALIASES.len();
        for (i, attrs) in names[..ordinary].iter().enumerate() {
            if !expose_on_style_properties_prototype(computed_names[i]) {
                continue;
            }
            let get = STYLE_ACCESSORS.0[i / 16][i % 16];
            let set = STYLE_ACCESSORS.1[i / 16][i % 16];
            for &(name, enumerable) in attrs {
                def.pure_accessor_typed(name, pyro_js::GetterResult::String, get, set);
                if !enumerable {
                    def.unenumerable_last_accessor();
                }
            }
        }
    }
}

pub struct CssStyleDeclaration;
impl JsClass for CssStyleDeclaration {
    const NAME: &'static str = "CSSStyleDeclaration";
    type Data = StyleData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.indexed_iterator();
        def.accessor(
            "cssText",
            |s, st| Ok(s.string(&st.css_text())),
            |_s, st, v| st.set_css_text(&dom_string(v)?),
        );
        def.getter("length", |s, st| match st.as_computed() {
            Some(c) => Ok(s.number(crate::layout_api::computed_length(c) as f64)),
            None => Ok(s.number(st.names_len() as f64)),
        });
        def.getter("parentRule", |s, st| match &st.source {
            StyleSource::Inline(_) | StyleSource::Computed(_) => Ok(s.null()),
            StyleSource::Rule { owner, node } => Ok(rule_wrapper(s, node, owner)?.value()),
        });
        def.pure_method("item", 1, |s, st, a| {
            a.require(1, "CSSStyleDeclaration.item")?;
            let i = to_u32(a.get(0))? as usize;
            match st.as_computed() {
                Some(c) => Ok(crate::layout_api::computed_item(s, c, i).unwrap_or_else(|| s.string(""))),
                None => Ok(st.with_names(|names| s.string(names.get(i).map(String::as_str).unwrap_or("")))),
            }
        });
        def.indexed(|s, st, i| match st.as_computed() {
            Some(c) => Ok(crate::layout_api::computed_item(s, c, i as usize)),
            None => Ok(st.with_names(|names| names.get(i as usize).map(|name| s.string(name)))),
        });
        def.pure_method("getPropertyValue", 1, |s, st, a| {
            let raw = arg_string(&a, 0, "CSSStyleDeclaration.getPropertyValue")?;
            if let Some(c) = st.as_computed() {
                if !raw.starts_with("--") {
                    let lower = if raw.bytes().any(|b| b.is_ascii_uppercase()) {
                        std::borrow::Cow::Owned(raw.to_ascii_lowercase())
                    } else {
                        std::borrow::Cow::Borrowed(raw.as_str())
                    };
                    if !crate::layout_api::chrome_computed_property(&lower) && pyro_dom::stylo::is_property(&lower) {
                        return Ok(s.string(""));
                    }
                }
                return Ok(crate::layout_api::computed_string(s, &c.value(s, &raw)));
            }
            let name = property_arg(raw);
            Ok(s.string(&st.get(&name)))
        });
        def.pure_method("getPropertyPriority", 1, |s, st, a| {
            let raw = arg_string(&a, 0, "CSSStyleDeclaration.getPropertyPriority")?;
            if st.as_computed().is_some() {
                return Ok(s.string(""));
            }
            let name = property_arg(raw);
            Ok(s.string(if st.important(&name) { "important" } else { "" }))
        });
        def.method("setProperty", 2, |s, st, a| {
            a.require(2, "CSSStyleDeclaration.setProperty")?;
            let name = property_arg(arg_string(&a, 0, "CSSStyleDeclaration.setProperty")?);
            let value = null_to_empty(a.get(1))?;
            let prio = if a.get(2).is_undefined() { String::new() } else { null_to_empty(a.get(2))? };
            if st.as_computed().is_some() {
                return Err(JsError::dom("NoModificationAllowedError", "These styles are computed, and therefore read-only."));
            }
            if value.is_empty() {
                st.remove(&name)?;
                return Ok(s.undefined());
            }
            if !prio.is_empty() && !prio.eq_ignore_ascii_case("important") {
                return Ok(s.undefined());
            }
            st.set(&name, &value, !prio.is_empty())?;
            Ok(s.undefined())
        });
        def.method("removeProperty", 1, |s, st, a| {
            let name = property_arg(arg_string(&a, 0, "CSSStyleDeclaration.removeProperty")?);
            Ok(s.string(&st.remove(&name)?))
        });
    }
}

pub fn inline_style<'s>(s: &Scope<'s>, page: &PageDom, id: NodeId) -> JsResult<Object<'s>> {
    let base = page.node_identity(id);
    let key = IdentityKey(base.0 | (1 << 61) | (22 << 48), base.1);
    if let Some(o) = s.lookup_identity(key) {
        return Ok(o);
    }
    let page = crate::target::page_of(s)?;
    s.wrap::<CssStyleProperties>(StyleData::new(StyleSource::Inline(NodeHold::new(&page, id)?)), Some(key))
}

// ----- stylesheets ------------------------------------------------------------

/// A sheet's CSSOM rules, parsed from its text on first use. Holds no JS
/// references. `source` is the text the rules came from: a `<style>` whose text
/// no longer matches is reparsed, which drops any CSSOM edits, as HTML does.
pub struct SheetModel {
    source: RefCell<String>,
    edited: Cell<bool>,
    dirty: Cell<bool>,
    list: RuleList,
    namespaces: RefCell<Namespaces>,
    /// `Dom::version` at the last source check: unchanged means nothing to compare.
    checked: Cell<u64>,
    /// The margin rules of each `@page` rule of the sheet (by its identity),
    /// parsed from its text when that changes, so their objects stay the same.
    margins: RefCell<MarginCache>,
    /// pyro: the sheet object of its node the rules are of ([`SheetGeneration`]): another one (a
    /// repointed link's, a replaced `<style>`'s) gets rule objects of its own, even for the same
    /// text, never the previous object's rules (and their imports).
    generation: Cell<Option<SheetGeneration>>,
}

type MarginCache = std::collections::HashMap<(u64, u64), (Vec<String>, Vec<Rc<RuleNode>>)>;

impl SheetModel {
    /// CSSOM edits replaced the text the style engine reads for this sheet.
    pub(crate) fn edited(&self) -> bool {
        self.edited.get()
    }
}

#[derive(Default)]
struct RuleList {
    rules: RefCell<Vec<Rc<RuleNode>>>,
    /// Bumped on every change; the JS array is rebuilt when it differs.
    generation: Cell<u32>,
    /// Number of `@import` rules in `rules`, maintained incrementally for O(1) prologue checks.
    import_count: Cell<usize>,
    /// Number of `@namespace` rules in `rules`, maintained incrementally for O(1) prologue checks.
    namespace_count: Cell<usize>,
}

impl RuleList {
    fn replace(&self, rules: Vec<Rc<RuleNode>>) {
        let mut imports = 0usize;
        let mut namespaces = 0usize;
        for r in &rules {
            match r.kind {
                RuleKind::Other { rule_type: IMPORT_RULE, .. } => imports += 1,
                RuleKind::Other { rule_type: 10, .. } => namespaces += 1,
                _ => {}
            }
        }
        *self.rules.borrow_mut() = rules;
        self.import_count.set(imports);
        self.namespace_count.set(namespaces);
        self.generation.set(self.generation.get().wrapping_add(1));
    }

    fn insert(&self, index: usize, node: Rc<RuleNode>) {
        match node.kind {
            RuleKind::Other { rule_type: IMPORT_RULE, .. } => {
                self.import_count.set(self.import_count.get() + 1);
            }
            RuleKind::Other { rule_type: 10, .. } => {
                self.namespace_count.set(self.namespace_count.get() + 1);
            }
            _ => {}
        }
        self.rules.borrow_mut().insert(index, node);
        self.generation.set(self.generation.get().wrapping_add(1));
    }

    fn push(&self, node: Rc<RuleNode>) {
        match node.kind {
            RuleKind::Other { rule_type: IMPORT_RULE, .. } => {
                self.import_count.set(self.import_count.get() + 1);
            }
            RuleKind::Other { rule_type: 10, .. } => {
                self.namespace_count.set(self.namespace_count.get() + 1);
            }
            _ => {}
        }
        self.rules.borrow_mut().push(node);
        self.generation.set(self.generation.get().wrapping_add(1));
    }

    fn remove(&self, index: usize) -> Rc<RuleNode> {
        let removed = self.rules.borrow_mut().remove(index);
        match removed.kind {
            RuleKind::Other { rule_type: IMPORT_RULE, .. } => {
                self.import_count.set(self.import_count.get().saturating_sub(1));
            }
            RuleKind::Other { rule_type: 10, .. } => {
                self.namespace_count.set(self.namespace_count.get().saturating_sub(1));
            }
            _ => {}
        }
        self.generation.set(self.generation.get().wrapping_add(1));
        removed
    }
}

enum RuleKind {
    Counter(RefCell<CounterRule>),
    Features(RefCell<FeatureRule>),
    ViewTransition { navigation: String, types: Vec<String>, text: String },
    Declarations(RefCell<String>),
    FunctionDeclarations(RefCell<String>),
    PrivateDeclarations(RefCell<String>),
    Function { name: String, params: Vec<FunctionParam>, return_type: String, list: RuleList },
    Mixin { name: String, params: Vec<FunctionParam>, has_parens: bool, list: RuleList },
    Result { list: RuleList },
    Apply { name: String, args: Vec<String>, has_parens: bool, list: RuleList, has_contents: bool },
    Contents { list: RuleList, has_fallback: bool },
    Private { block: RefCell<String>, list: RuleList },
    Property(PropertyRule),
    Palette(PaletteRule),
    CustomMedia { name: String, query: RefCell<String> },
    Style { selector: RefCell<String>, block: RefCell<String>, list: RuleList },
    Group { name: String, condition: RefCell<String>, list: RuleList, bounds: Option<(Option<String>, Option<String>)> },
    Other { rule_type: u16, text: RefCell<String> },
}

impl RuleKind {
    fn child_list(&self) -> Option<&RuleList> {
        match self {
            RuleKind::Group { list, .. }
            | RuleKind::Style { list, .. }
            | RuleKind::Function { list, .. }
            | RuleKind::Mixin { list, .. }
            | RuleKind::Result { list }
            | RuleKind::Apply { list, .. }
            | RuleKind::Contents { list, .. }
            | RuleKind::Private { list, .. } => Some(list),
            _ => None,
        }
    }
}

struct RuleNode {
    typed_values: RefCell<Option<TypedStyleValues>>,
    checked_style_backing: Cell<Option<bool>>,
    identity: IdentityKey,
    kind: RuleKind,
    parent: RefCell<Weak<RuleNode>>,
}

impl RuleNode {
    fn new(parsed: ParsedRule, parent: Weak<RuleNode>) -> Rc<RuleNode> {
        static NEXT_RULE: AtomicU64 = AtomicU64::new(1);
        let identity = IdentityKey(1 << 56, NEXT_RULE.fetch_add(1, Ordering::Relaxed));
        Rc::new_cyclic(|me| {
            let kind = match parsed {
                ParsedRule::ViewTransition { navigation, types, text } => RuleKind::ViewTransition { navigation, types, text },
                ParsedRule::Declarations(text) => RuleKind::Declarations(RefCell::new(text)),
                ParsedRule::FunctionDeclarations(text) => RuleKind::FunctionDeclarations(RefCell::new(text)),
                ParsedRule::PrivateDeclarations(text) => RuleKind::PrivateDeclarations(RefCell::new(text)),
                ParsedRule::Function { name, params, return_type, rules } => {
                    let list = RuleList::default();
                    list.replace(rules.into_iter().map(|r| RuleNode::new(r, me.clone())).collect());
                    RuleKind::Function { name, params, return_type, list }
                }
                ParsedRule::Mixin { name, params, has_parens, rules } => {
                    let list = RuleList::default();
                    list.replace(rules.into_iter().map(|r| RuleNode::new(r, me.clone())).collect());
                    RuleKind::Mixin { name, params, has_parens, list }
                }
                ParsedRule::Result { rules } => {
                    let list = RuleList::default();
                    list.replace(rules.into_iter().map(|r| RuleNode::new(r, me.clone())).collect());
                    RuleKind::Result { list }
                }
                ParsedRule::Apply { name, args, has_parens, contents } => {
                    let list = RuleList::default();
                    let has_contents = contents.is_some();
                    if let Some(rules) = contents {
                        list.replace(rules.into_iter().map(|r| RuleNode::new(r, me.clone())).collect());
                    }
                    RuleKind::Apply { name, args, has_parens, list, has_contents }
                }
                ParsedRule::Contents { fallback } => {
                    let list = RuleList::default();
                    let has_fallback = fallback.is_some();
                    if let Some(rules) = fallback {
                        list.replace(rules.into_iter().map(|r| RuleNode::new(r, me.clone())).collect());
                    }
                    RuleKind::Contents { list, has_fallback }
                }
                ParsedRule::Private { block, rules } => {
                    let list = RuleList::default();
                    list.replace(rules.into_iter().map(|r| RuleNode::new(r, me.clone())).collect());
                    RuleKind::Private { block: RefCell::new(block), list }
                }
                ParsedRule::Scope { start, end, rules } => {
                    let mut parts = Vec::new();
                    if let Some(start) = &start { parts.push(format!("({start})")); }
                    if let Some(end) = &end { parts.push(format!("to ({end})")); }
                    let list = RuleList::default();
                    list.replace(rules.into_iter().map(|r| RuleNode::new(r, me.clone())).collect());
                    RuleKind::Group { name: "scope".into(), condition: RefCell::new(parts.join(" ")), list, bounds: Some((start, end)) }
                }
                ParsedRule::Property(rule) => RuleKind::Property(rule),
                ParsedRule::Features(rule) => RuleKind::Features(RefCell::new(rule)),
                ParsedRule::Counter(rule) => RuleKind::Counter(RefCell::new(rule)),
                ParsedRule::Palette(rule) => RuleKind::Palette(rule),
                ParsedRule::CustomMedia { name, query } => RuleKind::CustomMedia { name, query: RefCell::new(query) },
                ParsedRule::Style { selector, block, rules } => {
                    let list = RuleList::default();
                    list.replace(rules.into_iter().map(|rule| RuleNode::new(rule, me.clone())).collect());
                    RuleKind::Style { selector: RefCell::new(selector), block: RefCell::new(block), list }
                }
                ParsedRule::Group { name, condition, rules } => {
                    let list = RuleList::default();
                    list.replace(rules.into_iter().map(|r| RuleNode::new(r, me.clone())).collect());
                    RuleKind::Group { name, condition: RefCell::new(condition), list, bounds: None }
                }
                ParsedRule::Other { rule_type, text } => RuleKind::Other { rule_type, text: RefCell::new(text) },
            };
            RuleNode { identity, kind, parent: RefCell::new(parent), checked_style_backing: Cell::new(None), typed_values: RefCell::default() }
        })
    }

    /// The text given to the style engine: blocks stay as written.
    fn source_text(&self) -> String {
        match &self.kind {
            RuleKind::ViewTransition { text, .. } => text.clone(),
            RuleKind::Declarations(text) | RuleKind::FunctionDeclarations(text) | RuleKind::PrivateDeclarations(text) => text.borrow().clone(),
            RuleKind::Function { name, params, return_type, list } => {
                let head = format_function_head(name, params, return_type);
                let body = list.rules.borrow().iter().map(|r| r.source_text()).collect::<Vec<_>>().join("\n");
                format!("{head} {{\n{body}\n}}")
            }
            RuleKind::Mixin { name, params, has_parens, list } => {
                let head = format_mixin_head(name, params, *has_parens);
                let body = list.rules.borrow().iter().map(|r| r.source_text()).collect::<Vec<_>>().join("\n");
                format!("{head} {{\n{body}\n}}")
            }
            RuleKind::Result { list } => {
                let body = list.rules.borrow().iter().map(|r| r.source_text()).collect::<Vec<_>>().join("\n");
                format!("@result {{\n{body}\n}}")
            }
            RuleKind::Apply { name, args, has_parens, list, has_contents } => {
                let head = format_apply_head(name, args, *has_parens);
                if !*has_contents {
                    format!("{head};")
                } else {
                    let body = list.rules.borrow().iter().map(|r| r.source_text()).collect::<Vec<_>>().join("\n");
                    format!("{head} {{\n{body}\n}}")
                }
            }
            RuleKind::Contents { list, has_fallback } => {
                if !*has_fallback {
                    "@contents;".into()
                } else {
                    let body = list.rules.borrow().iter().map(|r| r.source_text()).collect::<Vec<_>>().join("\n");
                    format!("@contents {{\n{body}\n}}")
                }
            }
            RuleKind::Private { block, list } => {
                let children = list.rules.borrow().iter().map(|r| r.source_text()).collect::<Vec<_>>().join("\n");
                let b = block.borrow();
                let sep = if !children.is_empty() && !b.trim_end().ends_with(';') { ";" } else { "" };
                format!("@private {{{b}{sep}{children}}}")
            }
            RuleKind::Counter(rule) => rule.borrow().text(),
            RuleKind::Features(rule) => rule.borrow().text(),
            RuleKind::Palette(rule) => rule.text.clone(),
            RuleKind::CustomMedia { name, query } => {
                let q = query.borrow();
                if q.is_empty() {
                    format!("@custom-media {name};")
                } else {
                    format!("@custom-media {name} {q};")
                }
            }
            RuleKind::Property(rule) => rule.text.clone(),
            RuleKind::Style { selector, block, list } => {
                let children = list.rules.borrow().iter().map(|rule| rule.source_text()).collect::<Vec<_>>().join("\n");
                let block = block.borrow();
                let separator = if !children.is_empty() && !block.trim_end().ends_with(';') { ";" } else { "" };
                format!("{} {{{block}{separator}{children}}}", selector.borrow())
            },
            RuleKind::Group { name, condition, list, .. } => {
                let body = list.rules.borrow().iter().map(|r| r.source_text()).collect::<Vec<_>>().join("\n");
                format!("@{name} {} {{\n{body}\n}}", condition.borrow())
            }
            RuleKind::Other { text, .. } => text.borrow().clone(),
        }
    }

    fn css_text(&self, owner: &SheetOwner) -> String {
        match &self.kind {
            RuleKind::ViewTransition { text, .. } => text.clone(),
            RuleKind::Other { rule_type: 5, text } => {
                let text = text.borrow();
                let body = split_block(&text).map_or("", |(_, body)| body);
                let descriptors = owner.font_descriptors(body).css_text();
                if descriptors.is_empty() { "@font-face { }".into() } else { format!("@font-face {{ {descriptors} }}") }
            }
            RuleKind::Other { rule_type: 8, text } => {
                let text = text.borrow();
                let Some((head, body)) = split_block(&text) else { return String::new() };
                let decls = DeclarationBlock::keyframe(body).css_text();
                if decls.is_empty() { format!("{head} {{ }}") } else { format!("{head} {{ {decls} }}") }
            }
            RuleKind::Other { rule_type: MARGIN_RULE, text } => {
                let text = text.borrow();
                canonical_margin_text(&text).unwrap_or_else(|| text.clone())
            }
            RuleKind::Other { rule_type, text } if *rule_type == 6 || text.borrow().starts_with("@position-try ") => {
                let text = text.borrow();
                if !declarations::may_need_signed_zero_backing(&text) { return text.clone(); }
                let Some((head, body)) = split_block(&text) else { return text.clone() };
                let (block, mut margins) = if *rule_type == 6 {
                    let (decls, margins) = page_parts(body);
                    (DeclarationBlock::page(&decls), margins)
                } else {
                    (DeclarationBlock::position_try(body), Vec::new())
                };
                let mut changed = block.css_for_reparse().is_some();
                for margin in &mut margins {
                    if let Some(canonical) = canonical_margin_text(margin) {
                        *margin = canonical;
                        changed = true;
                    }
                }
                if !changed { return text.clone(); }
                let inner = std::iter::once(block.css_text()).chain(margins)
                    .filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
                format!("{head} {{ {inner} }}")
            }
            RuleKind::Declarations(text) => Block::parse(&text.borrow()).css_with_typed(self.typed_values.borrow().as_ref()),
            RuleKind::FunctionDeclarations(text) => FunctionDescriptorBlock::parse(&text.borrow()).css_text(),
            RuleKind::PrivateDeclarations(text) => PrivateBlock::parse(&text.borrow()).css_text(),
            RuleKind::Function { name, params, return_type, list } => {
                let head = format_function_head(name, params, return_type);
                let lines: Vec<String> = list.rules.borrow().iter()
                    .map(|rule| rule.css_text(owner))
                    .filter(|text| !text.is_empty())
                    .collect();
                if lines.is_empty() {
                    format!("{head} {{ }}")
                } else {
                    format!("{head} {{ {} }}", lines.join(" "))
                }
            }
            RuleKind::Mixin { name, params, has_parens, list } => {
                let head = format_mixin_head(name, params, *has_parens);
                let lines: Vec<String> = list.rules.borrow().iter()
                    .map(|rule| rule.css_text(owner))
                    .filter(|text| !text.is_empty())
                    .collect();
                if lines.is_empty() {
                    format!("{head} {{ }}")
                } else {
                    format!("{head} {{\n  {}\n}}", lines.join("\n  "))
                }
            }
            RuleKind::Result { list } => {
                let lines: Vec<String> = list.rules.borrow().iter()
                    .map(|rule| rule.css_text(owner))
                    .filter(|text| !text.is_empty())
                    .collect();
                if lines.is_empty() {
                    "@result { }".into()
                } else {
                    format!("@result {{\n  {}\n}}", lines.join("\n  "))
                }
            }
            RuleKind::Apply { name, args, has_parens, list, has_contents } => {
                let head = format_apply_head(name, args, *has_parens);
                if !*has_contents {
                    format!("{head};")
                } else {
                    let rules = list.rules.borrow();
                    let lines: Vec<String> = rules.iter()
                        .map(|rule| rule.css_text(owner))
                        .filter(|text| !text.is_empty())
                        .collect();
                    if lines.is_empty() {
                        format!("{head} {{ }}")
                    } else if lines.len() == 1 && rules.len() == 1 && matches!(rules[0].kind, RuleKind::Declarations(_)) {
                        format!("{head} {{ {} }}", lines[0])
                    } else {
                        format!("{head} {{\n  {}\n}}", lines.join("\n  "))
                    }
                }
            }
            RuleKind::Contents { list, has_fallback } => {
                if !*has_fallback {
                    "@contents;".into()
                } else {
                    let lines: Vec<String> = list.rules.borrow().iter()
                        .map(|rule| rule.css_text(owner))
                        .filter(|text| !text.is_empty())
                        .collect();
                    if lines.is_empty() {
                        "@contents { }".into()
                    } else {
                        format!("@contents {{\n  {}\n}}", lines.join("\n  "))
                    }
                }
            }
            RuleKind::Private { block, list } => {
                let decls = PrivateBlock::parse(&block.borrow()).css_text();
                if !list.rules.borrow().is_empty() {
                    let mut lines = Vec::new();
                    if !decls.is_empty() { lines.push(decls); }
                    lines.extend(list.rules.borrow().iter().map(|rule| rule.css_text(owner)).filter(|t| !t.is_empty()));
                    format!("@private {{\n  {}\n}}", lines.join("\n  "))
                } else if decls.is_empty() {
                    "@private { }".into()
                } else {
                    format!("@private {{ {decls} }}")
                }
            }
            RuleKind::Counter(rule) => rule.borrow().text(),
            RuleKind::Features(rule) => rule.borrow().text(),
            RuleKind::Palette(rule) => rule.text.clone(),
            RuleKind::CustomMedia { name, query } => {
                let q = query.borrow();
                let mut out = String::from("@custom-media ");
                let _ = cssparser::serialize_identifier(name, &mut out);
                if !q.is_empty() {
                    out.push(' ');
                    out.push_str(&q);
                }
                out.push(';');
                out
            }
            RuleKind::Property(rule) => rule.text.clone(),
            RuleKind::Style { selector, block, list } => {
                // As the rule's `style.cssText` serializes the block.
                let decls = Block::parse(&block.borrow()).css_with_typed(self.typed_values.borrow().as_ref());
                if !list.rules.borrow().is_empty() {
                    let mut lines = Vec::new();
                    if !decls.is_empty() { lines.push(decls); }
                    lines.extend(list.rules.borrow().iter().map(|rule| rule.css_text(owner)).filter(|text| !text.is_empty()));
                    format!("{} {{\n  {}\n}}", selector.borrow(), lines.join("\n  "))
                } else if decls.is_empty() {
                    format!("{} {{ }}", selector.borrow())
                } else {
                    format!("{} {{ {decls} }}", selector.borrow())
                }
            }
            RuleKind::Group { name, condition, list, .. } => {
                let prelude = condition.borrow();
                let mut out = if matches!(name.as_str(), "layer" | "scope") && prelude.is_empty() {
                    format!("@{name} {{\n")
                } else {
                    format!("@{name} {prelude} {{\n")
                };
                for rule in list.rules.borrow().iter() {
                    let text = rule.css_text(owner);
                    if text.is_empty() { continue; }
                    out.push_str("  ");
                    out.push_str(&text);
                    out.push('\n');
                }
                out.push('}');
                out
            }
            RuleKind::Other { text, .. } => text.borrow().clone(),
        }
    }
}

fn sheet_source(page: &PageDom, owner: NodeId) -> String {
    let dom = page.dom.borrow();
    if dom.element(owner).is_ok_and(|e| *e.local_name() == *"style") {
        // Its child text content, as the style engine reads it.
        return dom.child_text_content(owner).into_owned();
    }
    // pyro: its own text, disabled or not (a disabled sheet keeps its rules).
    page.layout().style().sheet_own_text(owner).unwrap_or_default().to_owned()
}

fn parsed_nodes(text: &str, namespaces: &mut Namespaces) -> Vec<Rc<RuleNode>> {
    parse_rules(text, namespaces).into_iter().map(|r| RuleNode::new(r, Weak::new())).collect()
}

/// The sheet's rules, parsed or reparsed if its text changed.
fn sheet_model(page: &PageDom, owner: NodeId) -> Rc<SheetModel> {
    let version = page.dom.borrow().version();
    let existing = page.sheet_models.borrow().get(&owner).cloned();
    if let Some(model) = existing.as_ref().filter(|m| m.checked.get() == version) {
        return model.clone();
    }
    let source = sheet_source(page, owner);
    let model = existing.unwrap_or_else(|| {
        let model = Rc::new(SheetModel {
            // Never equal to a real source, so the first use parses.
            source: RefCell::new("\0".into()),
            edited: Cell::new(false),
            dirty: Cell::new(false),
            list: RuleList::default(),
            namespaces: RefCell::default(),
            checked: Cell::new(version),
            margins: RefCell::default(),
            generation: Cell::new(None),
        });
        page.sheet_models.borrow_mut().insert(owner, model.clone());
        model
    });
    model.checked.set(version);
    let generation = SheetGeneration::now(page, owner);
    let new_object = model.generation.replace(Some(generation)).is_some_and(|g| g != generation);
    if new_object || *model.source.borrow() != source {
        let mut namespaces = Vec::new();
        model.list.replace(parsed_nodes(&source, &mut namespaces));
        model.margins.borrow_mut().clear();
        model.dirty.set(false);
        *model.namespaces.borrow_mut() = namespaces;
        if model.edited.replace(false) {
            page.set_style_element_sheet(owner);
        }
        *model.source.borrow_mut() = source;
    }
    model
}

/// A CSSOM edit: defer re-serialization and style-engine push until layout/render reads sheets.
fn commit_edit(page: &PageDom, owner: NodeId, model: &SheetModel) {
    model.edited.set(true);
    if !model.dirty.replace(true) {
        page.queue_dirty_style_sheet(owner);
    }
}

pub(crate) fn flush_dirty_sheets(page: &PageDom) {
    let style_owners = std::mem::take(&mut *page.dirty_style_sheets.borrow_mut());
    for owner in style_owners {
        let Some(model) = page.sheet_models.borrow().get(&owner).cloned() else { continue };
        if !model.dirty.replace(false) {
            continue;
        }
        if !model.edited.get() || model.generation.get() != Some(SheetGeneration::now(page, owner)) {
            continue;
        }
        let text = model.list.rules.borrow().iter().map(|r| r.source_text()).collect::<Vec<_>>().join("\n");
        let is_style = page.dom.borrow().element(owner).is_ok_and(|e| *e.local_name() == *"style");
        if is_style {
            let generation = page.dom.borrow().style_sheet_generation(owner);
            page.set_edited_style_element(owner, text, generation);
        } else {
            page.set_stylesheet_text(owner, &text);
            *model.source.borrow_mut() = text;
        }
    }
    let constructed = std::mem::take(&mut *page.dirty_constructed_sheets.borrow_mut());
    for weak in constructed {
        let Some(sheet) = weak.upgrade() else { continue };
        if sheet.model.dirty.get() {
            sheet.push();
        }
    }
}

fn in_style_rule(parent: &Weak<RuleNode>) -> bool {
    std::iter::successors(parent.upgrade(), |node| node.parent.borrow().upgrade())
        .any(|node| matches!(node.kind, RuleKind::Style { .. } | RuleKind::Result { .. } | RuleKind::Apply { .. }))
}

fn selector_context(parent: &Weak<RuleNode>) -> ParseRelative {
    std::iter::successors(parent.upgrade(), |node| node.parent.borrow().upgrade()).find_map(|node| match &node.kind {
        RuleKind::Style { .. } => Some(ParseRelative::ForNesting),
        RuleKind::Group { bounds: Some(_), .. } => Some(ParseRelative::ForScope),
        _ => None,
    }).unwrap_or(ParseRelative::No)
}

fn in_function(parent: &Weak<RuleNode>) -> bool {
    std::iter::successors(parent.upgrade(), |node| node.parent.borrow().upgrade())
        .any(|node| matches!(node.kind, RuleKind::Function { .. }))
}

fn nesting_kind(parent: &Weak<RuleNode>) -> NestingKind {
    for node in std::iter::successors(parent.upgrade(), |node| node.parent.borrow().upgrade()) {
        match &node.kind {
            RuleKind::Mixin { .. } => return NestingKind::Mixin,
            RuleKind::Result { .. } | RuleKind::Apply { .. } | RuleKind::Contents { .. } => return NestingKind::MixinResult,
            RuleKind::Private { .. } => return NestingKind::Private,
            RuleKind::Style { .. } => return NestingKind::Normal,
            _ => {}
        }
    }
    NestingKind::Normal
}

fn insert_into(
    list: &RuleList,
    namespaces: &Namespaces,
    parent: Weak<RuleNode>,
    rule: &str,
    index: usize,
    constructed: bool,
) -> JsResult<()> {
    if index > list.rules.borrow().len() {
        return Err(JsError::dom("IndexSizeError", "The index provided is larger than the number of rules."));
    }
    let mut scoped = namespaces.clone();
    // CSSOM "parse a CSS rule": one rule, and nothing after it but whitespace.
    let invalid = || JsError::dom("SyntaxError", format!("Failed to parse the rule '{rule}'."));
    let nest_kind = nesting_kind(&parent);
    let mut parsed = if in_function(&parent) {
        vec![parse_one_rule_in_function(rule).map_err(|err| match err {
            FunctionInsertError::Syntax => invalid(),
            FunctionInsertError::Hierarchy => {
                JsError::dom("HierarchyRequestError", "This rule cannot be inserted inside an @function rule.")
            }
        })?]
    } else if nest_kind == NestingKind::Private {
        vec![parse_one_rule_in_context(rule, &mut scoped, ParseRelative::ForNesting, NestingKind::Private).or_else(|_| {
            if pyro_dom::cssom::parse_one_rule(rule, &mut namespaces.clone()).is_ok()
                || parse_one_rule_in_context(rule, &mut namespaces.clone(), ParseRelative::ForNesting, NestingKind::Normal).is_ok()
            {
                return Err(JsError::dom("HierarchyRequestError", "This rule cannot be inserted inside an @private rule."));
            }
            let pb = PrivateBlock::parse(rule);
            if pb.is_empty() { return Err(invalid()); }
            Ok(ParsedRule::PrivateDeclarations(pb.css_text()))
        })?]
    } else if nest_kind == NestingKind::Mixin {
        vec![parse_one_rule_in_context(rule, &mut scoped, ParseRelative::ForNesting, NestingKind::Mixin).or_else(|_| {
            if pyro_dom::cssom::parse_one_rule(rule, &mut namespaces.clone()).is_ok()
                || parse_one_rule_in_context(rule, &mut namespaces.clone(), ParseRelative::ForNesting, NestingKind::Normal).is_ok()
            {
                return Err(JsError::dom("HierarchyRequestError", "This rule cannot be inserted inside an @mixin rule."));
            }
            let decls = DeclarationBlock::parse(rule);
            if decls.is_empty() { return Err(invalid()); }
            let pb = PrivateBlock::parse(rule);
            if pb.is_empty() { return Err(invalid()); }
            Ok(ParsedRule::Declarations(decls.source_text()))
        })?]
    } else {
        let relative = selector_context(&parent);
        let ctx_kind = if nest_kind == NestingKind::MixinResult {
            NestingKind::MixinResult
        } else {
            NestingKind::Normal
        };
        let eff_rel = if ctx_kind == NestingKind::MixinResult { ParseRelative::ForNesting } else { relative };
        let in_style = in_style_rule(&parent) || eff_rel == ParseRelative::ForNesting;
        vec![parse_one_rule_in(rule, &mut scoped, eff_rel, ctx_kind, in_style).or_else(|_| {
            if eff_rel == ParseRelative::No {
                return Err(invalid());
            }
            if eff_rel == ParseRelative::ForNesting && matches!(pyro_dom::cssom::parse_one_rule(rule, &mut namespaces.clone()), Ok(parsed) if !matches!(parsed, ParsedRule::Style { .. })) {
                return Err(JsError::dom("HierarchyRequestError", "This rule cannot be nested inside a style rule."));
            }
            let declarations = DeclarationBlock::parse(rule);
            if declarations.is_empty() { return Err(invalid()); }
            Ok(ParsedRule::Declarations(declarations.source_text()))
        })?]
    };
    // CSSOM "insert a CSS rule": past the end is an IndexSizeError; @import and
    // @namespace only belong at the top of a sheet.
    if parent.upgrade().is_some() && matches!(parsed[0], ParsedRule::Other { rule_type: IMPORT_RULE | 10, .. }) {
        return Err(JsError::dom("HierarchyRequestError", format!("'{rule}' may not be inserted inside a grouping rule.")));
    }
    // At the top of a sheet, @import (and @namespace) come before every other
    // rule but @layer statements: CSSOM "insert a CSS rule" step 5.
    if parent.upgrade().is_none() {
        let new_is_import = matches!(parsed[0], ParsedRule::Other { rule_type: IMPORT_RULE | 10, .. });
        let has_imports = list.import_count.get() > 0;
        let has_namespaces = list.namespace_count.get() > 0;
        // Fast path: non-import/non-namespace rule inserted into a sheet with no @import/@namespace
        // rules passes all prologue ordering checks in O(1) without scanning `list.rules`.
        if new_is_import || has_imports || has_namespaces {
            let prologue = |kind: &RuleKind| match kind {
                RuleKind::Other { rule_type: IMPORT_RULE | 10, .. } => true,
                RuleKind::Other { rule_type: 0, text } => {
                    let t = text.borrow();
                    t.starts_with("@layer") && t.trim_end().ends_with(';')
                }
                _ => false,
            };
            let new_is_statement = matches!(&parsed[0], ParsedRule::Other { rule_type: 0, text } if text.starts_with("@layer") && text.trim_end().ends_with(';'));
            let rules = list.rules.borrow();
            let before_ok = !new_is_import || rules[..index].iter().all(|r| prologue(&r.kind));
            let import_after = (has_imports || has_namespaces)
                && rules[index..].iter().any(|r| matches!(r.kind, RuleKind::Other { rule_type: IMPORT_RULE | 10, .. }));
            if (new_is_import && !before_ok) || (!new_is_import && !new_is_statement && import_after) {
                return Err(JsError::dom("HierarchyRequestError", format!("'{rule}' may not be inserted at index {index}.")));
            }
            let namespace = matches!(parsed[0], ParsedRule::Other { rule_type: 10, .. });
            let import = matches!(parsed[0], ParsedRule::Other { rule_type: IMPORT_RULE, .. });
            if (namespace && has_imports && rules[index..].iter().any(|rule| matches!(rule.kind, RuleKind::Other { rule_type: IMPORT_RULE, .. })))
                || (import && has_namespaces && rules[..index].iter().any(|rule| matches!(rule.kind, RuleKind::Other { rule_type: 10, .. }))) {
                return Err(JsError::dom("HierarchyRequestError", "Imports must come before namespaces."));
            }
            if namespace { check_namespace_edit(&rules)?; }
        }
    }
    // Constructed sheets take no `@import` (CSSOM's insert a CSS rule).
    if constructed && matches!(parsed[0], ParsedRule::Other { rule_type: IMPORT_RULE, .. }) {
        return Err(invalid());
    }
    let node = RuleNode::new(parsed.pop().ok_or_else(invalid)?, parent);
    list.insert(index, node);
    Ok(())
}

fn check_namespace_edit(rules: &[Rc<RuleNode>]) -> JsResult<()> {
    if rules.iter().all(|rule| matches!(rule.kind, RuleKind::Other { rule_type: IMPORT_RULE | 10, .. })) { return Ok(()); }
    Err(JsError::dom("InvalidStateError", "Cannot change namespaces in a sheet containing other rules."))
}

fn delete_from(list: &RuleList, index: usize) -> JsResult<()> {
    {
        let rules = list.rules.borrow();
        if index >= rules.len() {
            return Err(JsError::dom("IndexSizeError", "The index provided is outside the rule list."));
        }
        if matches!(rules[index].kind, RuleKind::Other { rule_type: 10, .. }) {
            check_namespace_edit(&rules)?;
        }
    }
    let removed = list.remove(index);
    *removed.parent.borrow_mut() = Weak::new();
    Ok(())
}

/// `cssRules` of a sheet (`group: None`) or of a grouping rule: a live
/// `CSSRuleList`, one object per holder and realm.
fn rule_list<'s>(s: &Scope<'s>, holder: IdentityKey, owner: &SheetOwner, group: Option<Rc<RuleNode>>) -> JsResult<Value<'s>> {
    let key = IdentityKey(holder.0 | (1 << 54), holder.1);
    if let Some(o) = s.lookup_identity(key) {
        return Ok(o.value());
    }
    Ok(s.wrap::<CssRuleList>(RuleListData { owner: owner.hold()?, group }, Some(key))?.value())
}

pub struct RuleListData {
    owner: SheetOwner,
    group: Option<Rc<RuleNode>>,
}

impl RuleListData {
    /// pyro: through the sheet's one accessor (`SheetOwner::rules`), a grouping rule's too: a
    /// retained list of a sheet object that is detached, or not origin-clean, gives nothing.
    fn len(&self) -> JsResult<usize> {
        let model = self.owner.rules()?;
        Ok(match &self.group {
            Some(node) => match &node.kind {
                _ if is_attached(&model, node) && node.kind.child_list().is_some() => {
                    node.kind.child_list().unwrap().rules.borrow().len()
                }
                _ if is_page(node) && is_attached(&model, node) => page_margins(&model, node).len(),
                _ => 0,
            },
            None => model.list.rules.borrow().len(),
        })
    }

    fn get(&self, index: usize) -> JsResult<Option<Rc<RuleNode>>> {
        let model = self.owner.rules()?;
        Ok(match &self.group {
            Some(node) => match &node.kind {
                _ if is_attached(&model, node) && node.kind.child_list().is_some() => {
                    node.kind.child_list().unwrap().rules.borrow().get(index).cloned()
                }
                _ if is_page(node) && is_attached(&model, node) => {
                    page_margins(&model, node).into_iter().nth(index)
                }
                _ => None,
            },
            None => model.list.rules.borrow().get(index).cloned(),
        })
    }
}

/// `CSSRuleList`: live, indexed.
pub struct CssRuleList;
impl JsClass for CssRuleList {
    const NAME: &'static str = "CSSRuleList";
    type Data = RuleListData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("length", |s, l| Ok(s.number(l.len()? as f64)));
        def.pure_method("item", 1, |s, l, a| {
            a.require(1, "CSSRuleList.item")?;
            let idx = to_u32(a.get(0))? as usize;
            match l.get(idx)? {
                Some(rule) => Ok(rule_wrapper(s, &rule, &l.owner)?.value()),
                None => Ok(s.null()),
            }
        });
        def.indexed(|s, l, i| match l.get(i as usize)? {
            Some(rule) => rule_wrapper(s, &rule, &l.owner).map(|o| Some(o.value())),
            None => Ok(None),
        });
        def.indexed_iterator();
    }
}

/// The lowercase at-keyword of a rule kept as text (`import` of `@import ...`).
fn at_name(text: &str) -> String {
    text.trim_start_matches('@').split(|c: char| c.is_ascii_whitespace() || c == '{' || c == ';' || c == '(').next().unwrap_or("").to_ascii_lowercase()
}

fn rule_wrapper<'s>(s: &Scope<'s>, rule: &Rc<RuleNode>, owner: &SheetOwner) -> JsResult<Object<'s>> {
    if let Some(o) = s.lookup_identity(rule.identity) {
        return Ok(o);
    }
    let data = RuleData { owner: owner.hold()?, rule_node: rule.clone() };
    let key = Some(rule.identity);
    match &rule.kind {
        RuleKind::Declarations(_) | RuleKind::PrivateDeclarations(_) => s.wrap::<CssNestedDeclarations>(data, key),
        RuleKind::FunctionDeclarations(_) => s.wrap::<CssFunctionDeclarations>(data, key),
        RuleKind::Function { .. } => s.wrap::<CssFunctionRule>(data, key),
        RuleKind::Mixin { .. } => s.wrap::<CssMixinRule>(data, key),
        RuleKind::Result { .. } => s.wrap::<CssResultRule>(data, key),
        RuleKind::Apply { .. } => s.wrap::<CssApplyBlockRule>(data, key),
        RuleKind::Contents { .. } => s.wrap::<CssContentsRule>(data, key),
        RuleKind::Private { .. } => s.wrap::<CssPrivateRule>(data, key),
        RuleKind::Property(_) => s.wrap::<CssPropertyRule>(data, key),
        RuleKind::Palette(_) => s.wrap::<CssFontPaletteValuesRule>(data, key),
        RuleKind::CustomMedia { .. } => s.wrap::<CssCustomMediaRule>(data, key),
        RuleKind::ViewTransition { .. } => s.wrap::<CssViewTransitionRule>(data, key),
        RuleKind::Style { .. } => s.wrap::<CssStyleRule>(data, key),
        RuleKind::Other { rule_type: 8, .. } => s.wrap::<CssKeyframeRule>(data, key),
        RuleKind::Group { name, .. } if matches!(name.as_str(), "keyframes" | "-webkit-keyframes") => s.wrap::<CssKeyframesRule>(data, key),
        RuleKind::Group { name, .. } if name == "media" => s.wrap::<CssMediaRule>(data, key),
        RuleKind::Group { name, .. } if name == "supports" => s.wrap::<CssSupportsRule>(data, key),
        RuleKind::Group { name, .. } if name == "layer" => s.wrap::<CssLayerBlockRule>(data, key),
        RuleKind::Group { name, .. } if name == "container" => s.wrap::<CssContainerRule>(data, key),
        RuleKind::Group { name, .. } if name == "navigation" => s.wrap::<CssNavigationRule>(data, key),
        RuleKind::Group { bounds: Some(_), .. } => s.wrap::<CssScopeRule>(data, key),
        RuleKind::Group { .. } => s.wrap::<CssConditionRule>(data, key),
        RuleKind::Features(_) => s.wrap::<CssFontFeatureValuesRule>(data, key),
        RuleKind::Counter(_) => s.wrap::<CssCounterStyleRule>(data, key),
        RuleKind::Other { rule_type: MARGIN_RULE, .. } => s.wrap::<CssMarginRule>(data, key),
        RuleKind::Other { text, .. } => {
            let text = text.borrow();
            match at_name(&text).as_str() {
                "import" => s.wrap::<CssImportRule>(data, key),
                "font-face" => s.wrap::<CssFontFaceRule>(data, key),
                "page" => s.wrap::<CssPageRule>(data, key),
                "namespace" => s.wrap::<CssNamespaceRule>(data, key),
                "layer" if text.trim_end().ends_with(';') => s.wrap::<CssLayerStatementRule>(data, key),
                "layer" => s.wrap::<CssLayerBlockRule>(data, key),
                "starting-style" => s.wrap::<CssStartingStyleRule>(data, key),
                "position-try" => s.wrap::<CssPositionTryRule>(data, key),
                _ => s.wrap::<CssRule>(data, key),
            }
        }
    }
}

/// pyro: which sheet object of its node a sheet is: the node's style block generation and the
/// response generation (`PageDom::sheet_response`) it was made for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SheetGeneration {
    style: u32,
    response: u64,
}

impl SheetGeneration {
    fn now(page: &PageDom, owner: NodeId) -> Self {
        SheetGeneration {
            style: page.dom.borrow().style_sheet_generation(owner),
            response: page.sheet_response(owner).generation,
        }
    }
}

/// pyro: the parent identity of `owner`'s sheet object of `generation` for the sheets it imports
/// ([`pyro_dom::cssom::imported_sheet_key`]): a repointed link's (or a changed `<style>`'s) new
/// sheet object starts with no imports, never the previous one's.
pub(crate) fn sheet_parent_identity(owner: NodeId, generation: SheetGeneration) -> String {
    format!("{}#{}:{}", pyro_dom::cssom::sheet_owner_identity(owner), generation.style, generation.response)
}

/// pyro: [`sheet_parent_identity`] of `owner`'s sheet object now (the browser's, as it starts its
/// imports).
pub fn current_sheet_parent_identity(page: &PageDom, owner: NodeId) -> String {
    sheet_parent_identity(owner, SheetGeneration::now(page, owner))
}

fn sheet_key(page: &PageDom, owner: NodeId) -> IdentityKey {
    sheet_key_of(page, owner, SheetGeneration::now(page, owner))
}

/// The identity of `owner`'s sheet object of `generation`: a `<style>` whose children changed
/// has a new one (HTML "update a style block"), pyro: and a `<link>` that applied another
/// response.
fn sheet_key_of(page: &PageDom, owner: NodeId, generation: SheetGeneration) -> IdentityKey {
    sheet_object_key(page, owner, generation, 23)
}

/// pyro: the identity of an object of `owner`'s sheet object of `generation` (`kind`: the sheet
/// itself, 23; its media list, 25).
fn sheet_object_key(page: &PageDom, owner: NodeId, generation: SheetGeneration, kind: u64) -> IdentityKey {
    let base = page.node_identity(owner);
    let mixed = u64::from(generation.style).wrapping_add(generation.response.wrapping_mul(0x9E37_79B9));
    IdentityKey(base.0 | (1 << 61) | (kind << 48), base.1.wrapping_add(mixed << 24))
}

pub struct RuleData {
    owner: SheetOwner,
    /// pyro: reached only through [`RuleData::node`], which checks the sheet object it came from.
    rule_node: Rc<RuleNode>,
}

impl RuleData {
    fn media_owner(&self) -> JsResult<MediaOwner> {
        Ok(MediaOwner::Rule(RuleData { owner: self.owner.hold()?, rule_node: self.node()?.clone() }))
    }

    /// pyro: the rule, through its sheet object's one accessor (`SheetOwner::access`): a rule of a
    /// sheet object whose response is not origin-clean gives a SecurityError; one of a detached
    /// object is its own, frozen content (never its node's newer rules).
    fn node(&self) -> JsResult<&Rc<RuleNode>> {
        self.owner.access()?;
        Ok(&self.rule_node)
    }
}

fn define_rule<C: JsClass<Data = RuleData>>(def: &mut ClassDef<C>) {
    for (name, value) in [
        ("STYLE_RULE", 1.0),
        ("CHARSET_RULE", 2.0),
        ("IMPORT_RULE", 3.0),
        ("MEDIA_RULE", 4.0),
        ("FONT_FACE_RULE", 5.0),
        ("PAGE_RULE", 6.0),
        ("KEYFRAMES_RULE", 7.0),
        ("KEYFRAME_RULE", 8.0),
        ("MARGIN_RULE", 9.0),
        ("NAMESPACE_RULE", 10.0),
        ("COUNTER_STYLE_RULE", 11.0),
        ("SUPPORTS_RULE", 12.0),
        ("FONT_FEATURE_VALUES_RULE", 14.0),
    ] {
        def.constant(name, value);
    }
    def.getter("type", |s, r| {
        Ok(s.number(match &r.node()?.kind {
            RuleKind::Counter(_) => 11.0,
            RuleKind::Features(_) => 14.0,
            RuleKind::Style { .. } => 1.0,
            RuleKind::Group { name, .. } if matches!(name.as_str(), "keyframes" | "-webkit-keyframes") => 7.0,
            RuleKind::Group { name, .. } if name == "media" => 4.0,
            RuleKind::Group { name, .. } if name == "supports" => 12.0,
            RuleKind::Group { .. } | RuleKind::Function { .. } | RuleKind::Mixin { .. } | RuleKind::Result { .. } | RuleKind::Apply { .. } | RuleKind::Contents { .. } | RuleKind::Private { .. } | RuleKind::Property(_) | RuleKind::Palette(_) | RuleKind::CustomMedia { .. } | RuleKind::Declarations(_) | RuleKind::FunctionDeclarations(_) | RuleKind::PrivateDeclarations(_) | RuleKind::ViewTransition { .. } => 0.0,
            RuleKind::Other { rule_type, .. } => f64::from(*rule_type),
        }))
    });
    // Setting a rule's cssText does nothing (CSSOM).
    def.accessor("cssText", |s, r| Ok(s.string(&r.node()?.css_text(&r.owner))), |_s, _r, _v| Ok(()));
    def.getter("parentRule", |s, r| match r.node()?.parent.borrow().upgrade() {
        Some(parent) => Ok(rule_wrapper(s, &parent, &r.owner)?.value()),
        None => Ok(s.null()),
    });
    // Null once the rule (or the rule holding it) was removed from its sheet.
    def.getter("parentStyleSheet", |s, r| {
        let mut top = r.node()?.clone();
        while let Some(parent) = { let parent = top.parent.borrow().upgrade(); parent } {
            top = parent;
        }
        let attached = r.owner.rules()?.list.rules.borrow().iter().any(|n| Rc::ptr_eq(n, &top));
        if attached { Ok(r.owner.wrapper(s)?.value()) } else { Ok(s.null()) }
    });
}

pub struct CssStyleRule;
impl JsClass for CssStyleRule {
    const NAME: &'static str = "CSSStyleRule";
    type Data = RuleData;
    // CSS Nesting: a style rule is a grouping rule (of nested rules).
    type Parent = CssGroupRule;
    fn define(def: &mut ClassDef<Self>) {
        // The rule's declaration block ([PutForwards=cssText]); one object
        // per rule and realm.
        def.accessor(
            "style",
            |s, r| {
                let key = IdentityKey(r.node()?.identity.0 | (1 << 55), r.node()?.identity.1);
                if let Some(o) = s.lookup_identity(key) {
                    return Ok(o.value());
                }
                let source = StyleSource::Rule { owner: r.owner.hold()?, node: r.node()?.clone() };
                Ok(s.wrap::<CssStyleProperties>(StyleData::new(source), Some(key))?.value())
            },
            |_s, r, v| {
                let source = StyleSource::Rule { owner: r.owner.hold()?, node: r.node()?.clone() };
                StyleData::new(source).set_css_text(&dom_string(v)?)
            },
        );
        // CSS Typed OM: the declaration block as a StylePropertyMap.
        def.getter("styleMap", |s, r| {
            let key = IdentityKey(r.node()?.identity.0 | (1 << 55), r.node()?.identity.1);
            let style = match s.lookup_identity(key) {
                Some(o) => o.value(),
                None => {
                    let source = StyleSource::Rule { owner: r.owner.hold()?, node: r.node()?.clone() };
                    s.wrap::<CssStyleProperties>(StyleData::new(source), Some(key))?.value()
                }
            };
            let page = crate::target::page_of(s)?;
            let private_only = r.node().is_ok_and(|n| matches!(n.kind, RuleKind::Private { .. } | RuleKind::PrivateDeclarations(_)));
            crate::typed_om::declaration_map(s, &page, style, private_only)
        });
        def.accessor(
            "selectorText",
            |s, r| match &r.node()?.kind {
                RuleKind::Style { selector, .. } => Ok(s.string(&selector.borrow())),
                _ => Ok(s.undefined()),
            },
            |_s, r, v| {
                let text = dom_string(v)?;
                let model = r.owner.rules()?;
                let normalized = normalize_relative_selector(&text, &model.namespaces.borrow(), selector_context(&r.node()?.parent.borrow()));
                // An invalid selector leaves the rule unchanged.
                if let (Some(normalized), RuleKind::Style { selector, .. }) = (normalized, &r.node()?.kind) {
                    *selector.borrow_mut() = normalized;
                    r.owner.commit(&model);
                }
                Ok(())
            },
        );
    }
}

pub struct CssGroupRule;
impl JsClass for CssGroupRule {
    const NAME: &'static str = "CSSGroupingRule";
    type Data = RuleData;
    type Parent = CssRule;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("cssRules", |s, r| {
            r.owner.rules()?;
            rule_list(s, r.node()?.identity, &r.owner, Some(r.node()?.clone()))
        });
        def.method("insertRule", 1, |s, r, a| {
            let rule = arg_string(&a, 0, "CSSGroupingRule.insertRule")?;
            let index = if a.get(1).is_undefined() { 0 } else { to_u32(a.get(1))? as usize };
            if is_page(r.node()?) {
                let model = r.owner.rules()?;
                edit_page_margins(&model, r.node()?, index, Some(rule.as_str()))?;
                r.owner.commit(&model);
                return Ok(s.number(index as f64));
            }
            let Some(list) = r.node()?.kind.child_list() else { return Ok(s.undefined()) };
            let model = r.owner.rules()?;
            let namespaces = model.namespaces.borrow().clone();
            insert_into(list, &namespaces, Rc::downgrade(r.node()?), &rule, index, r.owner.is_constructed())?;
            r.owner.commit(&model);
            Ok(s.number(index as f64))
        });
        def.method("deleteRule", 1, |s, r, a| {
            a.require(1, "CSSGroupingRule.deleteRule")?;
            let index = to_u32(a.get(0))? as usize;
            if is_page(r.node()?) {
                let model = r.owner.rules()?;
                edit_page_margins(&model, r.node()?, index, None)?;
                r.owner.commit(&model);
                return Ok(s.undefined());
            }
            let Some(list) = r.node()?.kind.child_list() else { return Ok(s.undefined()) };
            delete_from(list, index)?;
            r.owner.commit(&*r.owner.rules()?);
            Ok(s.undefined())
        });
    }
}

/// `CSSRule`, the base of every rule interface (also the class of a rule
/// with no interface of its own).
pub struct CssRule;
impl JsClass for CssRule {
    const NAME: &'static str = "CSSRule";
    type Data = RuleData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        define_rule(def);
    }
}

/// `(head, body)` of an at-rule kept as text: before its `{` and inside it.
fn split_block(text: &str) -> Option<(&str, &str)> {
    let open = if text.starts_with("@position-try ") { text.find(" { ")? + 1 } else { text.find('{')? };
    let close = text.rfind('}').filter(|&c| c > open)?;
    Some((text[..open].trim_end(), &text[open + 1..close]))
}

/// Public margin-rule text when the internal declaration source retains a negative zero.
fn canonical_margin_text(text: &str) -> Option<String> {
    if !declarations::may_need_signed_zero_backing(text) { return None; }
    let (name, body) = split_block(text)?;
    let block = DeclarationBlock::parse_in_rule(body, CssRuleType::Margin);
    block.css_for_reparse()?;
    Some(format!("{name} {{ {} }}", block.css_text()))
}

/// A `@page` body split into its declarations and its margin at-rules.
fn page_parts(body: &str) -> (String, Vec<String>) {
    let (mut decls, mut margins) = (String::new(), Vec::new());
    let mut rest = body;
    while let Some(at) = rest.find('@') {
        decls.push_str(&rest[..at]);
        let after = &rest[at..];
        let Some(open) = after.find('{') else {
            rest = "";
            break;
        };
        let mut depth = 0;
        let mut end = after.len();
        for (i, c) in after[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = open + i + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        margins.push(after[..end].trim().to_owned());
        rest = &after[end..];
    }
    decls.push_str(rest);
    (decls.trim().to_owned(), margins)
}

/// The margin names of `@page` (CSS Paged Media 3 §4.2).
const MARGIN_RULES: &[&str] = pyro_dom::cssom::PAGE_MARGIN_RULES;

/// `CSSRule.type` of a margin rule.
const MARGIN_RULE: u16 = 9;


fn is_page(node: &RuleNode) -> bool {
    matches!(&node.kind, RuleKind::Other { rule_type: 6, .. })
}

/// A margin at-rule as its node keeps it: `@top-left { }`, `@top-left { color: red; }`.
fn margin_rule_text(m: &str) -> String {
    match split_block(m) {
        Some((head, body)) if body.trim().is_empty() => format!("{head} {{ }}"),
        Some((head, body)) => format!("{head} {{ {} }}", body.trim()),
        None => m.to_owned(),
    }
}

/// `insertRule` / `deleteRule` of a `@page` rule: its child rules are its margin rules, kept in its text.
/// `insert` is the rule text to insert at `index`, or `None` to delete the rule at `index`.
fn edit_page_margins(model: &SheetModel, page: &Rc<RuleNode>, index: usize, insert: Option<&str>) -> JsResult<()> {
    let mut nodes = page_margins(model, page);
    match insert {
        Some(rule) => {
            if index > nodes.len() {
                return Err(JsError::dom("IndexSizeError", "The index provided is larger than the number of rules."));
            }
            let rule = rule.trim();
            let syntax = || JsError::dom("SyntaxError", format!("Failed to parse the rule '{rule}'."));
            if !rule.starts_with('@') || split_block(rule).is_none() || !rule.ends_with('}') {
                return Err(syntax());
            }
            if !MARGIN_RULES.contains(&at_name(rule).as_str()) {
                return Err(JsError::dom("HierarchyRequestError", format!("'{rule}' may not be inserted inside an @page rule.")));
            }
            nodes.insert(index, RuleNode::new(ParsedRule::Other { rule_type: MARGIN_RULE, text: margin_rule_text(rule) }, Rc::downgrade(page)));
        }
        None => {
            if index >= nodes.len() {
                return Err(JsError::dom("IndexSizeError", "The index provided is outside the rule list."));
            }
            *nodes.remove(index).parent.borrow_mut() = Weak::new();
        }
    }
    let texts = nodes.iter().map(|n| match &n.kind { RuleKind::Other { text, .. } => text.borrow().clone(), _ => String::new() }).collect();
    model.margins.borrow_mut().insert((page.identity.0, page.identity.1), (texts, nodes));
    write_page(model, page, None);
    Ok(())
}

/// The margin rules of a `@page` rule.
fn page_margins(model: &SheetModel, page: &Rc<RuleNode>) -> Vec<Rc<RuleNode>> {
    let RuleKind::Other { text, rule_type: 6 } = &page.kind else { return Vec::new() };
    let margins = split_block(&text.borrow()).map(|(_, body)| page_parts(body).1).unwrap_or_default();
    let margins: Vec<String> = margins
        .into_iter()
        .filter(|m| MARGIN_RULES.contains(&at_name(m).as_str()))
        .collect();
    let key = (page.identity.0, page.identity.1);
    {
        let mut cache = model.margins.borrow_mut();
        if let Some((texts, nodes)) = cache.get(&key) {
            if *texts == margins {
                return nodes.clone();
            }
        }
        let nodes: Vec<Rc<RuleNode>> = margins
            .iter()
            .map(|m| {
                let text = margin_rule_text(m);
                RuleNode::new(ParsedRule::Other { rule_type: MARGIN_RULE, text }, Rc::downgrade(page))
            })
            .collect();
        // Keep the texts as the page holds them, so an unchanged page reuses the nodes.
        cache.insert(key, (margins, nodes.clone()));
        nodes
    }
}

/// Rewrites a `@page` rule's text from its declarations and margin rules.
fn write_page(model: &SheetModel, page: &RuleNode, decls: Option<&str>) {
    let RuleKind::Other { text, .. } = &page.kind else { return };
    let current = text.borrow().clone();
    let Some((head, body)) = split_block(&current) else { return };
    let (old_decls, _) = page_parts(body);
    let decls = decls.unwrap_or(&old_decls).trim().to_owned();
    let key = (page.identity.0, page.identity.1);
    let margins: Vec<String> = model
        .margins
        .borrow()
        .get(&key)
        .map(|(_, nodes)| {
            nodes.iter().map(|n| match &n.kind { RuleKind::Other { text, .. } => text.borrow().clone(), _ => String::new() }).collect()
        })
        .unwrap_or_else(|| page_parts(body).1);
    let mut inner: Vec<String> = Vec::new();
    if !decls.is_empty() {
        inner.push(decls);
    }
    inner.extend(margins.iter().cloned());
    let body = if inner.is_empty() { " ".to_owned() } else { format!(" {} ", inner.join(" ")) };
    *text.borrow_mut() = format!("{head} {{{body}}}");
    // The cached margins now match the new text.
    if let Some(entry) = model.margins.borrow_mut().get_mut(&key) {
        entry.0 = margins;
    }
}

/// The text of a rule kept as written (`@import ...;`), or "".
fn rule_text(r: &RuleData) -> String {
    // pyro: (nothing of a sheet that may not be read: `RuleData::node`.)
    let Ok(node) = r.node() else { return String::new() };
    match &node.kind {
        RuleKind::Other { text, .. } => text.borrow().clone(),
        _ => String::new(),
    }
}

/// The prelude of a rule kept as text: between the at-keyword and `{` or `;`.
fn rule_prelude(r: &RuleData) -> String {
    let text = rule_text(r);
    let body = text.trim_start_matches('@');
    let body = body.find(|c: char| c.is_ascii_whitespace() || c == '{' || c == ';' || c == '(').map_or("", |i| &body[i..]);
    let mut parser = cssparser::Parser::new(body);
    loop {
        match parser.next_including_whitespace_and_comments() {
            Ok(cssparser::Token::CurlyBracketBlock | cssparser::Token::Semicolon) => {
                return body[..parser.position().byte_index() - 1].trim().to_owned();
            }
            Err(_) => return body.trim().to_owned(),
            _ => {}
        }
    }
}

/// A rule interface with no members of its own.
macro_rules! rule_class {
    ($name:ident, $js:literal, $parent:ty) => {
        rule_class!($name, $js, $parent, |_def| {});
    };
    ($name:ident, $js:literal, $parent:ty, $body:expr) => {
        pub struct $name;
        impl JsClass for $name {
            const NAME: &'static str = $js;
            type Data = RuleData;
            type Parent = $parent;
            fn define(def: &mut ClassDef<Self>) {
                let f: fn(&mut ClassDef<Self>) = $body;
                f(def);
            }
        }
    };
}

rule_class!(CssConditionRule, "CSSConditionRule", CssGroupRule, |def| {
    def.getter("conditionText", |s, r| match &r.node()?.kind {
        RuleKind::Group { condition, .. } => Ok(s.string(&condition.borrow())),
        _ => Ok(s.string(&rule_prelude(r))),
    });
});

/// `media` of `@media` and `@import` rules ([PutForwards=mediaText]): one
/// `MediaList` per rule and realm.
fn define_rule_media<C: JsClass<Data = RuleData>>(def: &mut ClassDef<C>) {
    def.accessor(
        "media",
        rule_media_list,
        |_s, r, v| MediaList::set(&r.media_owner()?, &dom_string(v)?),
    );
}
fn rule_media_list<'s>(s: &Scope<'s>, rule: &RuleData) -> JsResult<Value<'s>> {
    let node = rule.node()?;
    let key = IdentityKey(node.identity.0 | (1 << 53), node.identity.1);
    if let Some(object) = s.lookup_identity(key) {
        return Ok(object.value());
    }
    Ok(s.wrap::<MediaList>(rule.media_owner()?, Some(key))?.value())
}
/// The page whose viewport and style engine a rule's conditions are evaluated against: the one
/// its sheet belongs to (a constructed sheet's: its constructor document's).
fn rule_page(r: &RuleData) -> Option<Rc<PageDom>> {
    match &r.owner {
        SheetOwner::Node(h, _) => Some(h.page.clone()),
        SheetOwner::Constructed(c) => c.page.upgrade(),
    }
}

/// `CSSConditionRule.matches` of an `@media` or `@supports` rule (CSS Conditional 5
/// § CSSConditionRule): whether its own condition holds now. An enclosing rule's condition does
/// not count; the answer follows the viewport (an iframe resized), as `matchMedia` does.
fn condition_matches(r: &RuleData) -> JsResult<bool> {
    let node = r.node()?;
    let RuleKind::Group { name, condition, .. } = &node.kind else { return Ok(false) };
    let condition = condition.borrow();
    Ok(match name.as_str() {
        "media" => {
            let Some(page) = rule_page(r) else { return Ok(false) };
            let list = pyro_dom::cssom::MediaQueryList::parse(&condition);
            let matches = page.layout().style().matches_media_list(&list);
            matches
        }
        _ => pyro_dom::stylo::supports_condition(&condition),
    })
}

rule_class!(CssMediaRule, "CSSMediaRule", CssConditionRule, |def| {
    define_rule_media(def);
    def.getter("matches", |s, r| Ok(s.boolean(condition_matches(r)?)));
});
rule_class!(CssCustomMediaRule, "CSSCustomMediaRule", CssRule, |def| {
    def.getter("name", |s, r| match &r.node()?.kind {
        RuleKind::CustomMedia { name, .. } => Ok(s.string(name)),
        _ => unreachable!(),
    });
    def.getter("query", |s, r| {
        let node = r.node()?;
        let RuleKind::CustomMedia { query, .. } = &node.kind else { unreachable!() };
        let q = query.borrow();
        if *q == "true" {
            return Ok(s.boolean(true));
        }
        if *q == "false" {
            return Ok(s.boolean(false));
        }
        drop(q);
        rule_media_list(s, r)
    });
});
rule_class!(CssSupportsRule, "CSSSupportsRule", CssConditionRule, |def| {
    def.getter("matches", |s, r| Ok(s.boolean(condition_matches(r)?)));
});
/// The conditions of an `@container` rule (style engine serialization).
fn container_conditions(r: &RuleData) -> Vec<(String, String)> {
    let Ok(node) = r.node() else { return Vec::new() };
    let RuleKind::Group { condition, .. } = &node.kind else { return Vec::new() };
    pyro_dom::cssom::container_conditions(&condition.borrow()).unwrap_or_default()
}

rule_class!(CssContainerRule, "CSSContainerRule", CssConditionRule, |def| {
    // The name and query of a single condition; "" with several.
    def.getter("containerName", |s, r| {
        let c = container_conditions(r);
        Ok(s.string(if c.len() == 1 { &c[0].0 } else { "" }))
    });
    def.getter("containerQuery", |s, r| {
        let c = container_conditions(r);
        Ok(s.string(if c.len() == 1 { &c[0].1 } else { "" }))
    });
    // FrozenArray<CSSContainerCondition>.
    def.getter("conditions", |s, r| {
        let mut items = Vec::new();
        for (name, query) in container_conditions(r) {
            let o = s.object();
            o.set_atom("name", s.string(&name))?;
            o.set_atom("query", s.string(&query))?;
            items.push(o.value());
        }
        let array = s.array(&items)?;
        let freeze = s.global().get_atom("Object")?.as_object().expect("Object").get_atom("freeze")?;
        freeze.as_object().expect("Object.freeze").call(None, &[array.value()])
    });
});
rule_class!(CssNavigationRule, "CSSNavigationRule", CssConditionRule, |_def| {});
rule_class!(CssSupportsConditionRule, "CSSSupportsConditionRule", CssGroupRule, |def| {
    def.getter("name", |s, r| Ok(s.string(&rule_prelude(r))));
});
rule_class!(CssImportRule, "CSSImportRule", CssRule, |def| {
    define_rule_media(def);
    def.getter("href", |s, r| Ok(s.string(&import_href(r))));
    // `layer` (anonymous: ""), `layer(name)`, or no layer (null).
    def.getter("layerName", |s, r| match import_parts(&rule_prelude(r)).0 {
        Some(name) => Ok(s.string(&name)),
        None => Ok(s.null()),
    });
    // The imported sheet once it loaded (one object per rule and realm).
    def.getter("styleSheet", |s, r| {
        // pyro: under the sheet object that imports it (by identity, never the request text alone).
        let parent = match &r.owner {
            SheetOwner::Node(h, generation) => sheet_parent_identity(h.id, *generation),
            SheetOwner::Constructed(c) => match &c.import {
                Some(i) => i.key.clone(),
                None => return Ok(s.null()),
            },
        };
        // pyro: one object per rule of that sheet object (a rule of a repointed link's new sheet
        // may have the old one's rule identity: its import object is never the old one's).
        let mixed = {
            use std::hash::{Hash, Hasher};
            let mut h = rustc_hash::FxHasher::default();
            parent.hash(&mut h);
            h.finish()
        };
        let key = IdentityKey(r.node()?.identity.0 | (1 << 52), r.node()?.identity.1 ^ mixed);
        if let Some(o) = s.lookup_identity(key) {
            return Ok(o.value());
        }
        let Some((page, url)) = import_url(r) else { return Ok(s.null()) };
        // pyro: the sheet of this rule's request (URL and modifiers), at its URL after redirects.
        let import = pyro_dom::cssom::import_request(&rule_prelude(r)).unwrap_or_default();
        let request = pyro_dom::cssom::imported_sheet_key(&parent, &pyro_dom::cssom::import_key(&url, &import));
        let existing = page.imported_sheets.borrow().get(&request).cloned();
        let (final_url, text, opaque) =
            if let Some(entry) = existing {
                entry
            } else if let Some(rest) = url.strip_prefix("data:") {
                // Synchronous data: URL import (e.g. sheet.insertRule('@import "data:text/css,"', 0)).
                let Some((meta, data)) = rest.split_once(',') else { return Ok(s.null()) };
                let mime = meta.split(';').next().unwrap_or("").trim();
                if !mime.is_empty() && !mime.eq_ignore_ascii_case("text/css") {
                    return Ok(s.null());
                }
                let decoded = if meta.split(';').any(|p| p.trim().eq_ignore_ascii_case("base64")) {
                    use base64::Engine as _;
                    let clean: String = data.chars().filter(|c| !c.is_ascii_whitespace()).collect();
                    base64::engine::general_purpose::STANDARD
                        .decode(clean)
                        .ok()
                        .and_then(|b| String::from_utf8(b).ok())
                        .unwrap_or_default()
                } else {
                    percent_encoding::percent_decode_str(data).decode_utf8_lossy().into_owned()
                };
                let entry = (url.clone(), decoded, false);
                page.imported_sheets.borrow_mut().insert(request.clone(), entry.clone());
                entry
            } else {
                return Ok(s.null());
            };
        let media = media_text(&pyro_dom::cssom::import_split(&rule_prelude(r)).1);
        let rule = RuleData { owner: r.owner.hold()?, rule_node: r.node()?.clone() };
        let sheet = Constructed::imported(&page, final_url, &text, media, rule, opaque, request);
        Ok(s.wrap::<CssStyleSheet>(SheetData { owner: SheetOwner::Constructed(sheet), flag: None }, Some(key))?.value())
    });
    // The condition of `supports(...)`, or null.
    def.getter("supportsText", |s, r| match import_parts(&rule_prelude(r)).1 {
        Some(text) => Ok(s.string(&text)),
        None => Ok(s.null()),
    });
});
rule_class!(CssFontFaceRule, "CSSFontFaceRule", CssRule, |def| {
    def.accessor("style", rule_style::<CssFontFaceDescriptors>, |_s, rule, value| {
        let source = StyleSource::Rule { owner: rule.owner.hold()?, node: rule.node()?.clone() };
        StyleData::new(source).set_css_text(&dom_string(value)?)
    });
});

pub struct CssFontFaceDescriptors;
impl JsClass for CssFontFaceDescriptors {
    const NAME: &'static str = "CSSFontFaceDescriptors";
    type Data = StyleData;
    type Parent = CssStyleDeclaration;
    fn define(def: &mut ClassDef<Self>) {
        macro_rules! attributes {
            ($(($idl:literal, $css:literal)),*) => {$(
                def.accessor($idl, |s, st| Ok(s.string(&st.get($css))), |_s, st, value| st.set($css, &null_to_empty(value)?, false));
                if $idl != $css {
                    def.accessor($css, |s, st| Ok(s.string(&st.get($css))), |_s, st, value| st.set($css, &null_to_empty(value)?, false));
                }
            )*};
        }
        attributes!(("src", "src"), ("fontFamily", "font-family"), ("fontStyle", "font-style"), ("fontWeight", "font-weight"),
            ("fontStretch", "font-stretch"), ("fontWidth", "font-width"), ("fontSize", "font-size"),
            ("sizeAdjust", "size-adjust"), ("unicodeRange", "unicode-range"),
            ("fontFeatureSettings", "font-feature-settings"), ("fontVariationSettings", "font-variation-settings"),
            ("fontNamedInstance", "font-named-instance"), ("fontDisplay", "font-display"),
            ("fontLanguageOverride", "font-language-override"), ("ascentOverride", "ascent-override"), ("descentOverride", "descent-override"),
            ("lineGapOverride", "line-gap-override"), ("superscriptPositionOverride", "superscript-position-override"),
            ("subscriptPositionOverride", "subscript-position-override"), ("superscriptSizeOverride", "superscript-size-override"),
            ("subscriptSizeOverride", "subscript-size-override"));
    }
}
/// `style` of a rule whose block holds declarations: one object per rule
/// and realm, of class `C`.
fn rule_style<'s, C: JsClass<Data = StyleData>>(s: &Scope<'s>, r: &RuleData) -> JsResult<Value<'s>> {
    let key = IdentityKey(r.node()?.identity.0 | (1 << 55), r.node()?.identity.1);
    if let Some(o) = s.lookup_identity(key) {
        return Ok(o.value());
    }
    let source = StyleSource::Rule { owner: r.owner.hold()?, node: r.node()?.clone() };
    Ok(s.wrap::<C>(StyleData::new(source), Some(key))?.value())
}

macro_rules! descriptor_accessors {
    ($def:ident, $(($idl:literal, $css:literal)),* $(,)?) => {$(
        $def.accessor($idl, |s, st| Ok(s.string(&st.get($css))), |_s, st, v| st.set($css, &dom_string(v)?, false));
        if $idl != $css {
            $def.accessor($css, |s, st| Ok(s.string(&st.get($css))), |_s, st, v| st.set($css, &dom_string(v)?, false));
        }
    )*};
}

/// `CSSPageDescriptors`: the declarations of a `@page` rule.
pub struct CssPageDescriptors;
impl JsClass for CssPageDescriptors {
    const NAME: &'static str = "CSSPageDescriptors";
    type Data = StyleData;
    type Parent = CssStyleDeclaration;
    fn define(def: &mut ClassDef<Self>) {
        descriptor_accessors!(def,
            ("margin", "margin"),
            ("marginTop", "margin-top"),
            ("marginRight", "margin-right"),
            ("marginBottom", "margin-bottom"),
            ("marginLeft", "margin-left"),
            ("size", "size"),
            ("pageOrientation", "page-orientation"),
            ("marks", "marks"),
            ("bleed", "bleed"),
        );
        def.named(false, |s, st, name| {
            let Some(property) = page_named_property(name) else { return Ok(None) };
            if !st.allows(&property) || !st.exposes(&property) { return Ok(None); }
            Ok(Some(s.string(&st.get(&property))))
        });
        def.named_setter(|_s, st, name, v| {
            let Some(property) = page_named_property(name) else { return Ok(false) };
            if !st.allows(&property) || !st.exposes(&property) { return Ok(false); }
            let value = if v.is_null() { String::new() } else { dom_string(v)? };
            st.set(&property, &value, false)?;
            Ok(true)
        });
    }
}

fn page_named_property(name: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    let css = if name.contains('-') {
        if name.starts_with("--") || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
            return None;
        }
        name.to_owned()
    } else {
        if !name.chars().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        camel_to_css(name)
    };
    css_property(&css).then_some(css)
}

rule_class!(CssMarginRule, "CSSMarginRule", CssRule, |def| {
    def.getter("name", |s, r| Ok(s.string(&at_name(&rule_text(r)))));
    def.accessor("style", rule_style::<CssStyleProperties>, |_s, r, v| {
        let source = StyleSource::Rule { owner: r.owner.hold()?, node: r.node()?.clone() };
        StyleData::new(source).set_css_text(&dom_string(v)?)
    });
});

use pyro_dom::cssom::page_selector;

rule_class!(CssPageRule, "CSSPageRule", CssGroupRule, |def| {
    def.accessor("style", rule_style::<CssPageDescriptors>, |_s, r, v| {
        let source = StyleSource::Rule { owner: r.owner.hold()?, node: r.node()?.clone() };
        StyleData::new(source).set_css_text(&dom_string(v)?)
    });
    def.accessor(
        "selectorText",
        |s, r| Ok(s.string(&rule_prelude(r))),
        |_s, r, v| {
            let Some(selector) = page_selector(&dom_string(v)?) else { return Ok(()) };
            if let RuleKind::Other { text, .. } = &r.node()?.kind {
                let block = {
                    let t = text.borrow();
                    t.find('{').map_or_else(|| "{ }".to_owned(), |i| t[i..].to_owned())
                };
                let prefix = if selector.is_empty() { String::new() } else { format!("{selector} ") };
                *text.borrow_mut() = format!("@page {prefix}{block}");
                r.owner.commit(&*r.owner.rules()?);
            }
            Ok(())
        },
    );
});
rule_class!(CssKeyframeRule, "CSSKeyframeRule", CssRule, |def| {
    def.accessor("keyText", |s, r| Ok(s.string(split_block(&rule_text(r)).map_or("", |(head, _)| head))), |_s, r, value| {
        let selector = pyro_dom::cssom::keyframe_selector(&dom_string(value)?).ok_or_else(|| JsError::dom("SyntaxError", "Invalid keyframe selector"))?;
        if let RuleKind::Other { text, .. } = &r.node()?.kind {
            let body = split_block(&text.borrow()).map(|(_, body)| body.to_owned()).unwrap_or_default();
            *text.borrow_mut() = format!("{selector} {{{body}}}");
            r.owner.commit(&*r.owner.rules()?);
        }
        Ok(())
    });
    def.accessor("style", rule_style::<CssStyleProperties>, |_s, r, value| {
        let source = StyleSource::Rule { owner: r.owner.hold()?, node: r.node()?.clone() };
        StyleData::new(source).set_css_text(&dom_string(value)?)
    });
});

rule_class!(CssKeyframesRule, "CSSKeyframesRule", CssRule, |def| {
    fn group(rule: &RuleData) -> JsResult<(&RefCell<String>, &RuleList)> {
        let RuleKind::Group { condition, list, .. } = &rule.node()?.kind else { unreachable!() };
        Ok((condition, list))
    }
    fn find(list: &RuleList, key: &str) -> Option<usize> {
        let selector = pyro_dom::cssom::keyframe_selector(key)?;
        list.rules.borrow().iter().rposition(|child| matches!(&child.kind, RuleKind::Other { text, .. } if split_block(&text.borrow()).is_some_and(|(head, _)| head == selector)))
    }
    def.accessor("name", |s, r| {
        let text = group(r)?.0.borrow();
        let mut parser = cssparser::Parser::new(&text);
        Ok(s.string(parser.expect_ident_or_string().ok().map_or("", |name| name.as_ref())))
    }, |_s, r, value| {
        *group(r)?.0.borrow_mut() = pyro_dom::cssom::serialize_keyframes_name(&dom_string(value)?);
        r.owner.commit(&*r.owner.rules()?);
        Ok(())
    });
    def.getter("cssRules", |s, r| rule_list(s, r.node()?.identity, &r.owner, Some(r.node()?.clone())));
    def.getter("length", |s, r| Ok(s.number(group(r)?.1.rules.borrow().len() as f64)));
    def.indexed(|s, r, index| group(r)?.1.rules.borrow().get(index as usize).map(|child| rule_wrapper(s, child, &r.owner).map(|obj| obj.value())).transpose());
    def.method("appendRule", 1, |s, r, args| {
        if let Some(parsed) = pyro_dom::cssom::parse_one_keyframe(&arg_string(&args, 0, "CSSKeyframesRule.appendRule")?) {
            let list = group(r)?.1;
            list.push(RuleNode::new(parsed, Rc::downgrade(r.node()?)));
            r.owner.commit(&*r.owner.rules()?);
        }
        Ok(s.undefined())
    });
    def.method("findRule", 1, |s, r, args| {
        let list = group(r)?.1;
        let selector = arg_string(&args, 0, "CSSKeyframesRule.findRule")?;
        match find(list, &selector) {
            Some(index) => Ok(rule_wrapper(s, &list.rules.borrow()[index], &r.owner)?.value()),
            None => Ok(s.null()),
        }
    });
    def.method("deleteRule", 1, |s, r, args| {
        let list = group(r)?.1;
        if let Some(index) = find(list, &arg_string(&args, 0, "CSSKeyframesRule.deleteRule")?) {
            delete_from(list, index)?;
            r.owner.commit(&*r.owner.rules()?);
        }
        Ok(s.undefined())
    });
});
rule_class!(CssNamespaceRule, "CSSNamespaceRule", CssRule, |def| {
    // `@namespace [prefix] (url(...) | "...")`.
    fn parts(r: &RuleData) -> (String, String) {
        let prelude = rule_prelude(r);
        let mut p = cssparser::Parser::new(&prelude);
        let (mut prefix, mut uri) = (String::new(), String::new());
        while let Ok(token) = p.next().cloned() {
            match token {
                cssparser::Token::Ident(v) => prefix = v.to_string(),
                cssparser::Token::QuotedString(v) | cssparser::Token::UnquotedUrl(v) => uri = v.to_string(),
                cssparser::Token::Function(f) if f.eq_ignore_ascii_case("url") => {
                    uri = p.parse_nested_block(|n| n.expect_string().map(|v| v.to_string()).map_err(cssparser::ParseError::<()>::from)).unwrap_or_default()
                }
                _ => {}
            }
        }
        (prefix, uri)
    }
    def.getter("namespaceURI", |s, r| Ok(s.string(&parts(r).1)));
    def.getter("prefix", |s, r| Ok(s.string(&parts(r).0)));
});
fn feature_rule(data: &RuleData) -> JsResult<&RefCell<FeatureRule>> {
    match &data.node()?.kind {
        RuleKind::Features(rule) => Ok(rule),
        _ => unreachable!(),
    }
}

fn commit_feature_edit(data: &RuleData) -> JsResult<()> {
    let model = data.owner.rules()?;
    if is_attached(&model, &data.rule_node) { data.owner.commit(&model); }
    Ok(())
}

fn feature_map<'s, const BLOCK: usize>(s: &Scope<'s>, data: &RuleData) -> JsResult<Value<'s>> {
    let node = data.node()?;
    let key = IdentityKey(node.identity.0 | ((BLOCK as u64 + 1) << 40), node.identity.1);
    if let Some(obj) = s.lookup_identity(key) { return Ok(obj.value()); }
    let rule = RuleData { owner: data.owner.hold()?, rule_node: node.clone() };
    Ok(s.wrap::<CssFontFeatureValuesMap>(FeatureMapData { rule, block: BLOCK }, Some(key))?.value())
}

rule_class!(CssFontFeatureValuesRule, "CSSFontFeatureValuesRule", CssRule, |def| {
    def.accessor("fontFamily", |s, d| Ok(s.string(&feature_rule(d)?.borrow().family)), |_s, d, value| {
        let text = dom_string(value)?;
        if feature_rule(d)?.borrow_mut().set_family(&text) { commit_feature_edit(d)?; }
        Ok(())
    });
    def.getter("swash", feature_map::<0>);
    def.getter("stylistic", feature_map::<1>);
    def.getter("ornaments", feature_map::<2>);
    def.getter("annotation", feature_map::<3>);
    def.getter("characterVariant", feature_map::<4>);
    def.getter("styleset", feature_map::<5>);
    def.getter("historicalForms", feature_map::<6>);
});

pub struct FeatureMapData {
    rule: RuleData,
    block: usize,
}

pub(crate) struct CssFontFeatureValuesMap;
impl JsClass for CssFontFeatureValuesMap {
    const NAME: &'static str = "CSSFontFeatureValuesMap";
    type Data = FeatureMapData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("size", |s, d| Ok(s.number(feature_rule(&d.rule)?.borrow().maps[d.block].len() as f64)));
        def.method("get", 1, |s, d, args| {
            args.require(1, "CSSFontFeatureValuesMap.get")?;
            let key = dom_string(args.get(0))?;
            let rule = feature_rule(&d.rule)?.borrow();
            let Some(values) = rule.maps[d.block].get(&key) else { return Ok(s.undefined()) };
            feature_indexes(s, values)
        });
        def.method("has", 1, |s, d, args| {
            args.require(1, "CSSFontFeatureValuesMap.has")?;
            let key = dom_string(args.get(0))?;
            Ok(s.boolean(feature_rule(&d.rule)?.borrow().maps[d.block].get(&key).is_some()))
        });
        def.method("delete", 1, |s, d, args| {
            args.require(1, "CSSFontFeatureValuesMap.delete")?;
            let key = dom_string(args.get(0))?;
            let removed = feature_rule(&d.rule)?.borrow_mut().maps[d.block].delete(&key);
            if removed { commit_feature_edit(&d.rule)?; }
            Ok(s.boolean(removed))
        });
        def.method("clear", 0, |s, d, _| {
            if feature_rule(&d.rule)?.borrow_mut().maps[d.block].clear() { commit_feature_edit(&d.rule)?; }
            Ok(s.undefined())
        });
        // install.js performs WebIDL union conversion before reaching this mutator.
        def.method("set", 2, |s, d, args| {
            args.require(2, "CSSFontFeatureValuesMap.set")?;
            let key = dom_string(args.get(0))?;
            let seq = args.get(1).as_object().ok_or_else(|| JsError::Type("Expected feature indexes".into()))?;
            let count = to_u32(seq.get("length")?)?;
            let limit = match d.block { 5 => u32::MAX, 4 => 2, _ => 1 };
            if count == 0 || count > limit {
                return Err(JsError::dom("InvalidAccessError", "Invalid number of font feature indexes."));
            }
            let values = (0..count).map(|i| to_u32(seq.get_index(i)?)).collect::<JsResult<Vec<_>>>()?;
            if feature_rule(&d.rule)?.borrow_mut().maps[d.block].set(key, values) { commit_feature_edit(&d.rule)?; }
            Ok(s.undefined())
        });
        // Consumed and hidden by the iterator prototype hook.
        def.method("nextEntry", 1, |s, d, args| {
            let cursor = args.get(0).to_number()? as u64;
            let rule = feature_rule(&d.rule)?.borrow();
            let Some((next, key, values)) = rule.maps[d.block].next(cursor) else { return Ok(s.undefined()) };
            let mut entry = pyro_js::RootedVec::new();
            entry.push(s, s.number(next as f64));
            entry.push(s, s.string(key));
            entry.push(s, feature_indexes(s, values)?);
            Ok(s.array(&entry.iter(s).collect::<Vec<_>>())?.value())
        });
    }
}

fn feature_indexes<'s>(s: &Scope<'s>, values: &[u32]) -> JsResult<Value<'s>> {
    Ok(s.array(&values.iter().map(|&v| s.number(v as f64)).collect::<Vec<_>>())?.value())
}

rule_class!(CssLayerBlockRule, "CSSLayerBlockRule", CssGroupRule, |def| {
    def.getter("name", |s, r| match &r.node()?.kind {
        RuleKind::Group { condition, .. } => Ok(s.string(&condition.borrow())),
        _ => Ok(s.string("")),
    });
});
rule_class!(CssLayerStatementRule, "CSSLayerStatementRule", CssRule, |def| {
    def.getter("nameList", |s, r| {
        let names: Vec<_> = rule_prelude(r).split(',').map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()).collect();
        let values = names.iter().map(|n| s.string(n)).collect::<Vec<_>>();
        let array = s.array(&values)?;
        let freeze = s.global().get_atom("Object")?.as_object().expect("Object").get_atom("freeze")?;
        freeze.as_object().expect("Object.freeze").call(None, &[array.value()])
    });
});
fn property_rule(data: &RuleData) -> JsResult<&PropertyRule> {
    match &data.node()?.kind {
        RuleKind::Property(rule) => Ok(rule),
        _ => unreachable!(),
    }
}

rule_class!(CssNestedDeclarations, "CSSNestedDeclarations", CssRule, |def| {
    def.accessor("style", rule_style::<CssStyleProperties>, |_s, r, v| {
        let source = StyleSource::Rule { owner: r.owner.hold()?, node: r.node()?.clone() };
        StyleData::new(source).set_css_text(&dom_string(v)?)
    });
});

pub struct CssFunctionDescriptors;
impl JsClass for CssFunctionDescriptors {
    const NAME: &'static str = "CSSFunctionDescriptors";
    type Data = StyleData;
    type Parent = CssStyleDeclaration;
    fn define(def: &mut ClassDef<Self>) {
        def.accessor(
            "result",
            |s, st| Ok(s.string(&st.get("result"))),
            |_s, st, v| {
                let value = if v.is_null() { String::new() } else { dom_string(v)? };
                st.set("result", &value, false)
            },
        );
    }
}

rule_class!(CssFunctionDeclarations, "CSSFunctionDeclarations", CssRule, |def| {
    def.accessor("style", rule_style::<CssFunctionDescriptors>, |_s, r, v| {
        let source = StyleSource::Rule { owner: r.owner.hold()?, node: r.node()?.clone() };
        StyleData::new(source).set_css_text(&dom_string(v)?)
    });
});

rule_class!(CssFunctionRule, "CSSFunctionRule", CssGroupRule, |def| {
    def.getter("name", |s, r| match &r.node()?.kind {
        RuleKind::Function { name, .. } => Ok(s.string(name)),
        _ => unreachable!(),
    });
    def.getter("returnType", |s, r| match &r.node()?.kind {
        RuleKind::Function { return_type, .. } => Ok(s.string(return_type)),
        _ => unreachable!(),
    });
    def.method("getParameters", 0, |s, r, _| {
        let RuleKind::Function { params, .. } = &r.node()?.kind else { unreachable!() };
        let mut items = Vec::with_capacity(params.len());
        for p in params {
            let obj = s.object();
            obj.set_atom("name", s.string(&p.name))?;
            obj.set_atom("type", s.string(&p.kind))?;
            if let Some(def) = &p.default_value {
                obj.set_atom("defaultValue", s.string(def))?;
            }
            items.push(obj.value());
        }
        Ok(s.array(&items)?.value())
    });
});

rule_class!(CssMixinRule, "CSSMixinRule", CssGroupRule, |def| {
    def.getter("name", |s, r| match &r.node()?.kind {
        RuleKind::Mixin { name, .. } => Ok(s.string(name)),
        _ => unreachable!(),
    });
    def.method("getParameters", 0, |s, r, _| {
        let RuleKind::Mixin { params, .. } = &r.node()?.kind else { unreachable!() };
        let mut items = Vec::with_capacity(params.len());
        for p in params {
            let obj = s.object();
            obj.set_atom("name", s.string(&p.name))?;
            obj.set_atom("type", s.string(&p.kind))?;
            if let Some(def) = &p.default_value {
                obj.set_atom("defaultValue", s.string(def))?;
            }
            items.push(obj.value());
        }
        Ok(s.array(&items)?.value())
    });
});

rule_class!(CssResultRule, "CSSResultRule", CssGroupRule);

rule_class!(CssApplyBlockRule, "CSSApplyBlockRule", CssGroupRule, |def| {
    def.getter("name", |s, r| match &r.node()?.kind {
        RuleKind::Apply { name, .. } => Ok(s.string(name)),
        _ => unreachable!(),
    });
    def.method("getArguments", 0, |s, r, _| {
        let RuleKind::Apply { args, .. } = &r.node()?.kind else { unreachable!() };
        let items: Vec<Value<'_>> = args.iter().map(|a| s.string(a)).collect();
        Ok(s.array(&items)?.value())
    });
});

rule_class!(CssContentsRule, "CSSContentsRule", CssGroupRule);

rule_class!(CssPrivateRule, "CSSPrivateRule", CssStyleRule, |def| {
    def.accessor(
        "selectorText",
        |s, _r| Ok(s.string("")),
        |_s, _r, _v| Ok(()),
    );
});

rule_class!(CssPropertyRule, "CSSPropertyRule", CssRule, |def| {
    def.getter("name", |s, r| Ok(s.string(&property_rule(r)?.name)));
    def.getter("syntax", |s, r| Ok(s.string(&property_rule(r)?.syntax)));
    def.getter("inherits", |s, r| Ok(s.boolean(property_rule(r)?.inherits)));
    def.getter("initialValue", |s, r| Ok(property_rule(r)?.initial_value.as_deref().map_or(s.null(), |v| s.string(v))));
});
rule_class!(CssFontPaletteValuesRule, "CSSFontPaletteValuesRule", CssRule, |def| {
    fn descriptors(data: &RuleData) -> JsResult<&PaletteRule> {
        match &data.node()?.kind { RuleKind::Palette(rule) => Ok(rule), _ => unreachable!() }
    }
    def.getter("name", |s, r| Ok(s.string(&descriptors(r)?.name)));
    def.getter("fontFamily", |s, r| Ok(s.string(&descriptors(r)?.font_family)));
    def.getter("basePalette", |s, r| Ok(s.string(&descriptors(r)?.base_palette)));
    def.getter("overrideColors", |s, r| Ok(s.string(&descriptors(r)?.override_colors)));
});
rule_class!(CssStartingStyleRule, "CSSStartingStyleRule", CssGroupRule);
rule_class!(CssScopeRule, "CSSScopeRule", CssGroupRule, |def| {
    def.getter("start", |s, r| match &r.node()?.kind {
        RuleKind::Group { bounds: Some((Some(start), _)), .. } => Ok(s.string(start)),
        _ => Ok(s.null()),
    });
    def.getter("end", |s, r| match &r.node()?.kind {
        RuleKind::Group { bounds: Some((_, Some(end))), .. } => Ok(s.string(end)),
        _ => Ok(s.null()),
    });
});
rule_class!(CssPositionTryRule, "CSSPositionTryRule", CssRule, |def| {
    def.getter("name", |s, r| {
        let text = rule_text(r);
        Ok(s.string(split_block(&text).and_then(|(head, _)| head.strip_prefix("@position-try ")).unwrap_or("")))
    });
    def.accessor("style", rule_style::<CssPositionTryDescriptors>, |_s, r, v| {
        let source = StyleSource::Rule { owner: r.owner.hold()?, node: r.node()?.clone() };
        StyleData::new(source).set_css_text(&dom_string(v)?)
    });
});

pub struct CssPositionTryDescriptors;
impl JsClass for CssPositionTryDescriptors {
    const NAME: &'static str = "CSSPositionTryDescriptors";
    type Data = StyleData;
    type Parent = CssStyleDeclaration;
    fn define(def: &mut ClassDef<Self>) {
        descriptor_accessors!(def,
            ("margin", "margin"), ("marginTop", "margin-top"), ("marginRight", "margin-right"),
            ("marginBottom", "margin-bottom"), ("marginLeft", "margin-left"),
            ("marginBlock", "margin-block"), ("marginBlockStart", "margin-block-start"), ("marginBlockEnd", "margin-block-end"),
            ("marginInline", "margin-inline"), ("marginInlineStart", "margin-inline-start"), ("marginInlineEnd", "margin-inline-end"),
            ("inset", "inset"), ("top", "top"), ("right", "right"), ("bottom", "bottom"), ("left", "left"),
            ("insetBlock", "inset-block"), ("insetBlockStart", "inset-block-start"), ("insetBlockEnd", "inset-block-end"),
            ("insetInline", "inset-inline"), ("insetInlineStart", "inset-inline-start"), ("insetInlineEnd", "inset-inline-end"),
            ("width", "width"), ("minWidth", "min-width"), ("maxWidth", "max-width"),
            ("height", "height"), ("minHeight", "min-height"), ("maxHeight", "max-height"),
            ("blockSize", "block-size"), ("minBlockSize", "min-block-size"), ("maxBlockSize", "max-block-size"),
            ("inlineSize", "inline-size"), ("minInlineSize", "min-inline-size"), ("maxInlineSize", "max-inline-size"),
            ("placeSelf", "place-self"), ("alignSelf", "align-self"), ("justifySelf", "justify-self"),
            ("positionAnchor", "position-anchor"), ("positionArea", "position-area"),
        );
    }
}
rule_class!(CssViewTransitionRule, "CSSViewTransitionRule", CssRule, |def| {
    def.getter("navigation", |s, rule| match &rule.node()?.kind {
        RuleKind::ViewTransition { navigation, .. } => Ok(s.string(navigation)),
        _ => unreachable!(),
    });
    def.getter_this("types", |s, rule, this| {
        let RuleKind::ViewTransition { types, .. } = &rule.node()?.kind else { unreachable!() };
        if let Some(array) = s.get_hidden(this, "viewTransitionTypes")? { return Ok(array); }
        let array = s.frozen_array(&types.iter().map(|name| s.string(name)).collect::<Vec<_>>())?;
        s.set_hidden(this, "viewTransitionTypes", array)?;
        Ok(array)
    });
});

/// `CSSRule.type` of `@import`.
const IMPORT_RULE: u16 = 3;

pub struct CssCounterStyleRule;
impl JsClass for CssCounterStyleRule {
    const NAME: &'static str = "CSSCounterStyleRule";
    type Data = RuleData;
    type Parent = CssRule;
    fn define(def: &mut ClassDef<Self>) {
        fn counter(data: &RuleData) -> JsResult<&RefCell<CounterRule>> {
            match &data.node()?.kind { RuleKind::Counter(rule) => Ok(rule), _ => unreachable!() }
        }
        fn edit(data: &RuleData, update: impl FnOnce(&mut CounterRule) -> bool) -> JsResult<()> {
            let changed = update(&mut counter(data)?.borrow_mut());
            if changed {
                if let Ok(model) = data.owner.rules() { data.owner.commit(&model); }
            }
            Ok(())
        }
        def.accessor("name", |scope, data| Ok(scope.string(&counter(data)?.borrow().name())), |_, data, value| {
            let value = dom_string(value)?;
            edit(data, |rule| rule.set_name(&value))
        });
        macro_rules! descriptor {
            ($attribute:literal, $id:ident) => {
                def.accessor($attribute, |scope, data| Ok(scope.string(&counter(data)?.borrow().descriptor(CounterDescriptor::$id))), |_, data, value| {
                    let value = dom_string(value)?;
                    edit(data, |rule| rule.set_descriptor(CounterDescriptor::$id, &value))
                });
            };
        }
        descriptor!("system", System);
        descriptor!("symbols", Symbols);
        descriptor!("additiveSymbols", AdditiveSymbols);
        descriptor!("negative", Negative);
        descriptor!("prefix", Prefix);
        descriptor!("suffix", Suffix);
        descriptor!("range", Range);
        descriptor!("pad", Pad);
        descriptor!("speakAs", SpeakAs);
        descriptor!("fallback", Fallback);
    }
}

/// A sheet made by `new CSSStyleSheet()`: it has no owner node and applies
/// where a document or shadow root adopts it (`adoptedStyleSheets`).
pub struct Constructed {
    /// Its id in the style engine's adopted sheets.
    pub(crate) id: u64,
    this: Weak<Constructed>,
    page: Weak<PageDom>,
    /// Its constructor document: only that document and its shadow roots
    /// adopt it.
    document: NodeId,
    identity: IdentityKey,
    model: Rc<SheetModel>,
    /// Its media list's text: the rules apply inside this `@media`.
    media: RefCell<String>,
    disabled: Cell<bool>,
    /// The sheet of an `@import` rule (`CSSImportRule.styleSheet`), not a
    /// constructed one: its URL and the rule that imports it.
    import: Option<ImportInfo>,
    /// Explicit base URL for resolving relative `url(...)` values (e.g. CSS module's response URL).
    base_url: Option<String>,
}

pub struct ImportInfo {
    href: String,
    rule: RuleData,
    /// pyro: the sheet's response was CORS-cross-origin: not origin-clean (CSSOM).
    opaque: bool,
    /// pyro: its key under the sheet that imports it (`cssom::imported_sheet_key`): its own
    /// imports' parent identity.
    key: String,
}

impl Constructed {
    pub(crate) fn new(page: &Rc<PageDom>, media: String, disabled: bool) -> Rc<Constructed> {
        Self::new_with_base(page, media, disabled, None)
    }

    pub(crate) fn new_with_base(page: &Rc<PageDom>, media: String, disabled: bool, base_url: Option<String>) -> Rc<Constructed> {
        static NEXT_SHEET: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_SHEET.fetch_add(1, Ordering::Relaxed);
        Rc::new_cyclic(|this| Constructed {
            id,
            this: this.clone(),
            page: Rc::downgrade(page),
            document: page.document(),
            identity: IdentityKey((1 << 56) | (1 << 52), id),
            model: Rc::new(SheetModel {
                source: RefCell::default(),
                edited: Cell::new(false),
                dirty: Cell::new(false),
                list: RuleList::default(),
                namespaces: RefCell::default(),
                checked: Cell::new(0),
                margins: RefCell::default(),
                generation: Cell::new(None),
            }),
            media: RefCell::new(media_text(&media)),
            disabled: Cell::new(disabled),
            import: None,
            base_url,
        })
    }

    /// The sheet `rule` imports from `href`, with the rules of `text`. It
    /// applies nothing of its own: the style engine loads imports itself.
    fn imported(
        page: &Rc<PageDom>,
        href: String,
        text: &str,
        media: String,
        rule: RuleData,
        opaque: bool,
        key: String,
    ) -> Rc<Constructed> {
        static NEXT_SHEET: AtomicU64 = AtomicU64::new(1 << 40);
        let id = NEXT_SHEET.fetch_add(1, Ordering::Relaxed);
        let mut namespaces = Vec::new();
        let rules = parse_rules(text, &mut namespaces).into_iter().map(|r| RuleNode::new(r, Weak::new())).collect();
        let sheet = Rc::new_cyclic(|this| Constructed {
            id,
            this: this.clone(),
            page: Rc::downgrade(page),
            document: page.document(),
            identity: IdentityKey(rule.rule_node.identity.0 | (1 << 52), rule.rule_node.identity.1),
            model: Rc::new(SheetModel {
                source: RefCell::new(text.to_owned()),
                edited: Cell::new(false),
                dirty: Cell::new(false),
                list: RuleList::default(),
                namespaces: RefCell::new(namespaces),
                checked: Cell::new(0),
                margins: RefCell::default(),
                generation: Cell::new(None),
            }),
            media: RefCell::new(media),
            disabled: Cell::new(false),
            import: Some(ImportInfo { href, rule, opaque, key }),
            base_url: None,
        });
        sheet.model.list.replace(rules);
        sheet
    }

    /// The text the style engine applies: the rules (inside the sheet's
    /// `@media`), nothing while disabled.
    pub(crate) fn applied_text(&self) -> Rc<str> {
        if self.model.dirty.replace(false) {
            let text = self.model.list.rules.borrow().iter().map(|r| r.source_text()).collect::<Vec<_>>().join("\n");
            *self.model.source.borrow_mut() = text;
        }
        let source = self.model.source.borrow();
        let media = self.media.borrow();
        if self.disabled.get() || source.is_empty() {
            return "".into();
        }
        let resolved;
        let text: &str = match self.base_url.as_deref() {
            Some(base) => {
                resolved = resolve_css_urls(&source, base);
                &resolved
            }
            None => source.as_str(),
        };
        if media.is_empty() {
            text.into()
        } else {
            format!("@media {media} {{\n{text}\n}}").into()
        }
    }

    /// The rules changed: defer serialization/push until layout/render reads sheets.
    fn commit(&self) {
        if self.import.is_some() {
            return;
        }
        if !self.model.dirty.replace(true) {
            if let Some(page) = self.page.upgrade() {
                page.queue_dirty_constructed_sheet(self.this.clone());
            }
        }
    }

    fn push(&self) {
        if self.import.is_some() {
            return;
        }
        if let Some(page) = self.page.upgrade() {
            page.set_constructed_sheet_text(self.id, &self.applied_text());
        }
    }

    /// `replace(text)`/`replaceSync(text)`: the rules of `text`, but
    /// `@import`s, which constructed sheets do not load.
    pub(crate) fn replace(&self, text: &str) {
        let mut namespaces = Vec::new();
        let rules = parse_rules(text, &mut namespaces)
            .into_iter()
            .filter(|r| !matches!(r, ParsedRule::Other { rule_type: IMPORT_RULE, .. }))
            .map(|r| RuleNode::new(r, Weak::new()))
            .collect();
        self.model.list.replace(rules);
        self.model.margins.borrow_mut().clear();
        *self.model.namespaces.borrow_mut() = namespaces;
        self.commit();
    }
}

/// Whose sheet a CSSOM object belongs to.
pub enum SheetOwner {
    /// A `<style>`'s or `<link>`'s, for the response it was made for (`PageDom::sheet_response`:
    /// a link's next response is another sheet object).
    Node(NodeHold, SheetGeneration),
    Constructed(Rc<Constructed>),
}

impl SheetOwner {
    fn font_descriptors(&self, text: &str) -> pyro_dom::font_face::DescriptorBlock {
        let base = match self {
            SheetOwner::Node(hold, _) => {
                let dom = hold.page.dom.borrow();
                let base = dom.document_base_url(hold.page.document()).unwrap_or("about:blank");
                hold.page.layout().style().sheet_base_url(&dom, hold.id, base).unwrap_or_else(|| base.to_owned())
            }
            SheetOwner::Constructed(sheet) => sheet.import.as_ref().map(|import| import.href.clone()).or_else(|| {
                Some(sheet.page.upgrade()?.dom.borrow().document_data(sheet.document).ok()?.url.to_string())
            }).unwrap_or_else(|| "about:blank".into()),
        };
        pyro_dom::font_face::DescriptorBlock::parse(text, &base)
    }
    /// Another reference to the same sheet.
    fn hold(&self) -> JsResult<SheetOwner> {
        Ok(match self {
            SheetOwner::Node(h, generation) => SheetOwner::Node(NodeHold::new(&h.page, h.id)?, *generation),
            SheetOwner::Constructed(c) => SheetOwner::Constructed(c.clone()),
        })
    }
    /// pyro: the ONE way to a sheet's rules (CSSOM's rule lists, retained ones included, item,
    /// index and length, insertRule/deleteRule, an import rule's sheet, rule edits): a sheet
    /// object of a response that is no longer its node's (a link loaded another) is detached and
    /// has no rules; one whose response is not origin-clean throws a SecurityError.
    fn rules(&self) -> JsResult<Rc<SheetModel>> {
        match self {
            SheetOwner::Node(h, generation) => {
                let response = h.page.sheet_response(h.id);
                // (A `<style>` whose text was replaced, or a link that applied another response.)
                if *generation != SheetGeneration::now(&h.page, h.id) {
                    return Ok(detached_model());
                }
                if !response.origin_clean {
                    return Err(not_origin_clean());
                }
                Ok(sheet_model(&h.page, h.id))
            }
            SheetOwner::Constructed(c) if c.import.as_ref().is_some_and(|i| i.opaque) => Err(not_origin_clean()),
            SheetOwner::Constructed(c) => Ok(c.model.clone()),
        }
    }
    /// pyro: whether this sheet object may be read at all: a current object whose response is not
    /// origin-clean may not (a detached one holds only its own old content).
    fn access(&self) -> JsResult<()> {
        match self {
            SheetOwner::Node(h, generation) => {
                let current = *generation == SheetGeneration::now(&h.page, h.id);
                if current && !h.page.sheet_response(h.id).origin_clean {
                    return Err(not_origin_clean());
                }
                Ok(())
            }
            SheetOwner::Constructed(c) if c.import.as_ref().is_some_and(|i| i.opaque) => Err(not_origin_clean()),
            SheetOwner::Constructed(_) => Ok(()),
        }
    }
    /// pyro: whether this is its node's current sheet object.
    fn is_current(&self) -> bool {
        match self {
            SheetOwner::Node(h, generation) => *generation == SheetGeneration::now(&h.page, h.id),
            SheetOwner::Constructed(_) => true,
        }
    }
    /// A CSSOM edit of `model`'s rules (got from [`Self::rules`]); a detached sheet's go nowhere.
    fn commit(&self, model: &SheetModel) {
        match self {
            SheetOwner::Node(h, _) => {
                if self.is_current() {
                    commit_edit(&h.page, h.id, model)
                }
            }
            SheetOwner::Constructed(c) => c.commit(),
        }
    }
    fn key(&self) -> IdentityKey {
        match self {
            SheetOwner::Node(h, generation) => sheet_key_of(&h.page, h.id, *generation),
            SheetOwner::Constructed(c) => c.identity,
        }
    }
    fn is_constructed(&self) -> bool {
        matches!(self, SheetOwner::Constructed(c) if c.import.is_none())
    }
    fn wrapper<'s>(&self, s: &Scope<'s>) -> JsResult<Object<'s>> {
        match self {
            SheetOwner::Node(h, _) => sheet_wrapper(s, &h.page, h.id),
            SheetOwner::Constructed(c) => constructed_wrapper(s, c),
        }
    }
}

/// pyro: whether `node` is (still) one of `model`'s rules, at any depth: a grouping rule kept
/// from a sheet whose text has been replaced since lists none of the new text's rules.
fn is_attached(model: &SheetModel, node: &Rc<RuleNode>) -> bool {
    fn within(rules: &[Rc<RuleNode>], node: &Rc<RuleNode>) -> bool {
        rules.iter().any(|r| {
            Rc::ptr_eq(r, node)
                || r.kind.child_list().is_some_and(|list| within(&list.rules.borrow(), node))
        })
    }
    within(&model.list.rules.borrow(), node)
}

/// pyro: CSSOM: the rules of a sheet that is not origin-clean are not to be read or changed.
fn not_origin_clean() -> JsError {
    JsError::dom("SecurityError", "Cannot access rules")
}

/// pyro: the rules of a detached sheet object: none.
fn detached_model() -> Rc<SheetModel> {
    Rc::new(SheetModel {
        source: RefCell::new(String::new()),
        edited: Cell::new(false),
        dirty: Cell::new(false),
        list: RuleList::default(),
        namespaces: RefCell::default(),
        checked: Cell::new(0),
        margins: RefCell::default(),
        generation: Cell::new(None),
    })
}

use pyro_dom::cssom::media_queries;

/// A media list's text as `mediaText` serializes it.
fn media_text(text: &str) -> String {
    pyro_dom::cssom::serialize_media_list(text)
}

/// `CSSStyleSheet.media`: the `media` attribute of a sheet's owner, or a
/// constructed sheet's list.
pub struct MediaList;
/// Whose media list a `MediaList` is: a sheet's (its owner's `media`), an
/// `@media` rule's condition or an `@import` rule's media queries.
pub enum MediaOwner {
    Sheet(SheetOwner),
    Rule(RuleData),
}

/// The URL an `@import` rule names, as written.
fn import_href(r: &RuleData) -> String {
    // pyro: a `url()` with request URL modifiers too.
    pyro_dom::cssom::import_request(&rule_prelude(r)).map(|import| import.url).unwrap_or_default()
}

/// The page and absolute URL of the sheet an `@import` rule loads: its href
/// resolved against the importing sheet's location.
fn import_url(r: &RuleData) -> Option<(Rc<PageDom>, String)> {
    let href = import_href(r);
    match &r.owner {
        // pyro: a detached sheet object's import is of a response no longer there: no sheet.
        SheetOwner::Node(..) if !r.owner.is_current() => None,
        SheetOwner::Node(h, _) => {
            // pyro: the sheet's own base (`StyleEngine::sheet_base_url`) is its imports' base.
            let own = {
                let dom = h.page.dom.borrow();
                let document_base = dom.document_base_url(h.page.document()).ok().map(str::to_owned).unwrap_or_default();
                h.page.layout().style().sheet_base_url(&dom, h.id, &document_base)
            };
            let url = match own.and_then(|base| url::Url::parse(&base).ok()?.join(&href).ok()) {
                Some(url) => url.to_string(),
                None => crate::html::resolve_url(&h.page.dom.borrow(), h.id, &href),
            };
            Some((h.page.clone(), url))
        }
        SheetOwner::Constructed(c) => {
            let page = c.page.upgrade()?;
            let base = match &c.import {
                Some(i) => i.href.clone(),
                None => page.dom.borrow().document_data(c.document).ok()?.url.to_string(),
            };
            Some((page, url::Url::parse(&base).ok()?.join(&href).ok()?.to_string()))
        }
    }
}

/// The layer name (`Some("")` for an anonymous `layer`) and `supports()`
/// condition of an `@import` prelude, read from the tokens after its URL
/// (a `layer(...)` inside `supports()` or the media queries does not count).
fn import_parts(prelude: &str) -> (Option<String>, Option<String>) {
    let (head, _) = pyro_dom::cssom::import_split(prelude);
    let mut p = cssparser::Parser::new(&head);
    let (mut layer, mut supports) = (None, None);
    let _ = p.next();
    while let Ok(token) = p.next().cloned() {
        match token {
            cssparser::Token::Ident(i) if i.eq_ignore_ascii_case("layer") => layer = Some(String::new()),
            cssparser::Token::Function(f) => {
                let start = p.position();
                let _: Result<(), cssparser::ParseError<()>> = p.parse_nested_block(|n| {
                    while n.next().is_ok() {}
                    Ok(())
                });
                let inner = p.slice_from(start);
                let inner = inner.strip_suffix(')').unwrap_or(inner).trim().to_owned();
                if f.eq_ignore_ascii_case("layer") {
                    layer = Some(inner.split('.').map(str::trim).collect::<Vec<_>>().join("."));
                } else if f.eq_ignore_ascii_case("supports") {
                    supports = Some(inner);
                }
            }
            _ => {}
        }
    }
    (layer, supports)
}

impl MediaList {
    fn text(m: &MediaOwner) -> String {
        let sh = match m {
            MediaOwner::Sheet(sh) => sh,
            MediaOwner::Rule(r) => {
                let Ok(node) = r.node() else { return String::new() };
                return match &node.kind {
                    RuleKind::Group { condition, .. } | RuleKind::CustomMedia { query: condition, .. } => media_text(&condition.borrow()),
                    _ => media_text(&pyro_dom::cssom::import_split(&rule_prelude(r)).1),
                }
            }
        };
        match sh {
            // pyro: a detached sheet object's list is no longer its node's.
            SheetOwner::Node(..) if !sh.is_current() => String::new(),
            SheetOwner::Node(h, _) => {
                let dom = h.page.dom.borrow();
                match dom.pi_stylesheet(h.id) {
                    Some(pi) => media_text(&pi.media),
                    None => media_text(dom.get_attribute(h.id, "media").ok().flatten().unwrap_or("")),
                }
            }
            SheetOwner::Constructed(c) => c.media.borrow().clone(),
        }
    }
    fn set(m: &MediaOwner, text: &str) -> JsResult<()> {
        let text = media_text(text);
        let sh = match m {
            MediaOwner::Sheet(sh) => sh,
            MediaOwner::Rule(r) => {
                match &r.node()?.kind {
                    RuleKind::Group { condition, .. } | RuleKind::CustomMedia { query: condition, .. } => *condition.borrow_mut() = text,
                    RuleKind::Other { text: rule, .. } => {
                        let (head, _) = pyro_dom::cssom::import_split(&rule_prelude(r));
                        let media = if text.is_empty() { String::new() } else { format!(" {text}") };
                        *rule.borrow_mut() = format!("@import {head}{media};");
                    }
                    _ => return Ok(()),
                }
                r.owner.commit(&*r.owner.rules()?);
                return Ok(());
            }
        };
        match sh {
            // pyro: a detached sheet object's list writes nowhere (never the replacement's media).
            SheetOwner::Node(..) if !sh.is_current() => Ok(()),
            // An `xml-stylesheet` instruction's media is a pseudo-attribute of its data: not set here.
            SheetOwner::Node(h, _) if h.page.dom.borrow().pi_stylesheet(h.id).is_some() => Ok(()),
            SheetOwner::Node(h, _) => h.page.dom.borrow_mut().set_attribute(h.id, "media", &text).js(),
            SheetOwner::Constructed(c) => {
                if c.media.replace(text.clone()) != text {
                    c.push();
                }
                Ok(())
            }
        }
    }
}

impl JsClass for MediaList {
    const NAME: &'static str = "MediaList";
    type Data = MediaOwner;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.accessor(
            "mediaText",
            |s, sh| Ok(s.string(&MediaList::text(sh))),
            |_s, sh, v| MediaList::set(sh, &null_to_empty(v)?),
        );
        def.getter("length", |s, sh| Ok(s.number(media_queries(&MediaList::text(sh)).len() as f64)));
        def.pure_method("item", 1, |s, sh, a| {
            a.require(1, "MediaList.item")?;
            let i = to_u32(a.get(0))? as usize;
            Ok(media_queries(&MediaList::text(sh)).get(i).map_or(s.null(), |q| s.string(q)))
        });
        def.indexed(|s, sh, i| Ok(media_queries(&MediaList::text(sh)).get(i as usize).map(|q| s.string(q))));
        def.method("appendMedium", 1, |s, sh, a| {
            let parsed = media_queries(&arg_string(&a, 0, "MediaList.appendMedium")?);
            let [medium] = parsed.as_slice() else { return Ok(s.undefined()) };
            let mut queries = media_queries(&MediaList::text(sh));
            if !queries.contains(medium) {
                queries.push(medium.clone());
                MediaList::set(sh, &queries.join(", "))?;
            }
            Ok(s.undefined())
        });
        def.method("deleteMedium", 1, |s, sh, a| {
            let parsed = media_queries(&arg_string(&a, 0, "MediaList.deleteMedium")?);
            let [medium] = parsed.as_slice() else { return Ok(s.undefined()) };
            let mut queries = media_queries(&MediaList::text(sh));
            let before = queries.len();
            queries.retain(|q| q != medium);
            if queries.len() == before {
                return Err(JsError::dom("NotFoundError", "Failed to delete the medium: not in the list."));
            }
            MediaList::set(sh, &queries.join(", "))?;
            Ok(s.undefined())
        });
        def.pure_method("toString", 0, |s, sh, _a| Ok(s.string(&MediaList::text(sh))));
    }
}

/// The `default` export of a CSS module script (HTML "create a CSS module
/// script"): a constructed sheet of the realm's document holding `text`'s
/// rules, as `new CSSStyleSheet()` + `replaceSync(text)` makes it.
pub fn module_sheet<'s>(s: &Scope<'s>, text: &str, base_url: Option<&str>) -> JsResult<Object<'s>> {
    let page = crate::target::page_of(s)?;
    let sheet = Constructed::new_with_base(&page, String::new(), false, base_url.map(str::to_owned));
    sheet.replace(text);
    let key = sheet.identity;
    s.wrap::<CssStyleSheet>(SheetData { owner: SheetOwner::Constructed(sheet), flag: None }, Some(key))
}

/// Resolves relative `url(...)` values in `source` against `base` (for CSS modules and
/// constructed sheets with an explicit base URL).
fn resolve_css_urls(source: &str, base: &str) -> String {
    let Ok(base) = url::Url::parse(base) else { return source.to_owned() };
    let mut parser = cssparser::Parser::new(source);
    let mut out = String::with_capacity(source.len());
    let mut copied = 0usize;
    fn walk(
        parser: &mut cssparser::Parser<'_>,
        source: &str,
        base: &url::Url,
        out: &mut String,
        copied: &mut usize,
    ) {
        while !parser.is_exhausted() {
            let start = parser.position().byte_index();
            let Ok(tok) = parser.next_including_whitespace_and_comments().cloned() else { break };
            match tok {
                cssparser::Token::UnquotedUrl(u) => {
                    let end = parser.position().byte_index();
                    if let Ok(resolved) = base.join(u.as_ref()) {
                        out.push_str(&source[*copied..start]);
                        out.push_str("url(");
                        let mut quoted = String::new();
                        cssparser::serialize_string(resolved.as_str(), &mut quoted).unwrap();
                        out.push_str(&quoted);
                        out.push(')');
                        *copied = end;
                    }
                }
                cssparser::Token::Function(ref f) if f.eq_ignore_ascii_case("url") => {
                    let inner: Result<Option<String>, cssparser::ParseError<()>> = parser.parse_nested_block(|p| {
                        let s = p.expect_string().ok().map(|s| s.to_string());
                        while p.next_including_whitespace_and_comments().is_ok() {}
                        Ok(s)
                    });
                    let end = parser.position().byte_index();
                    if let Ok(Some(u)) = inner {
                        if let Ok(resolved) = base.join(&u) {
                            out.push_str(&source[*copied..start]);
                            out.push_str("url(");
                            let mut quoted = String::new();
                            cssparser::serialize_string(resolved.as_str(), &mut quoted).unwrap();
                            out.push_str(&quoted);
                            out.push(')');
                            *copied = end;
                        }
                    }
                }
                cssparser::Token::CurlyBracketBlock
                | cssparser::Token::SquareBracketBlock
                | cssparser::Token::ParenthesisBlock
                | cssparser::Token::Function(_) => {
                    let _: Result<(), cssparser::ParseError<()>> = parser.parse_nested_block(|p| {
                        walk(p, source, base, out, copied);
                        Ok(())
                    });
                }
                _ => {}
            }
        }
    }
    walk(&mut parser, source, &base, &mut out, &mut copied);
    out.push_str(&source[copied..]);
    out
}

pub(crate) fn constructed_wrapper<'s>(s: &Scope<'s>, c: &Rc<Constructed>) -> JsResult<Object<'s>> {
    if let Some(o) = s.lookup_identity(c.identity) {
        return Ok(o);
    }
    s.wrap::<CssStyleSheet>(SheetData { owner: SheetOwner::Constructed(c.clone()), flag: None }, Some(c.identity))
}

pub struct SheetData {
    owner: SheetOwner,
    /// pyro: a node's sheet object's `disabled` flag, shared by its wrappers in every realm and,
    /// while it is current, by its node's association (`sheet_flag`).
    flag: Option<Rc<Cell<bool>>>,
}

/// pyro: the `disabled` cell of `node`'s sheet object of `generation`: the association's while it
/// is the current one (made on first use, replacing a previous generation's, whose cell only its
/// wrappers keep); a fresh unset one for a detached generation nothing holds. The map keeps one
/// entry per live node.
pub(crate) fn sheet_flag(page: &PageDom, node: NodeId, generation: SheetGeneration) -> Rc<Cell<bool>> {
    let mut flags = page.sheet_flags.borrow_mut();
    if let Some((g, flag)) = flags.get(&node) {
        if *g == generation {
            return flag.clone();
        }
    }
    let flag = Rc::new(Cell::new(false));
    if generation == SheetGeneration::now(page, node) {
        if let Ok(dom) = page.dom.try_borrow() {
            flags.retain(|n, _| dom.is_alive(*n));
        }
        flags.insert(node, (generation, flag.clone()));
    }
    flag
}

/// pyro: how many sheet associations hold a `disabled` cell (one per live node at most).
pub fn sheet_flag_count(page: &PageDom) -> usize {
    page.sheet_flags.borrow().len()
}

/// pyro: applies `disabled` of `node`'s current sheet object in the style engine (that style block
/// generation's flag: an updated `<style>` block is enabled at once).
fn apply_sheet_disabled(page: &PageDom, node: NodeId, disabled: bool) {
    page.flush_dirty_cssom_sheets();
    let dom = page.dom.borrow();
    page.layout.borrow_mut().style_mut().set_sheet_disabled(&dom, node, disabled);
}

/// pyro: `disabled` of `node`'s current sheet object (`HTMLStyleElement.disabled`): the same cell
/// as its wrappers' `disabled`.
pub(crate) fn current_sheet_disabled(page: &PageDom, node: NodeId) -> bool {
    page.dom.borrow().is_connected(node).unwrap_or(false) && sheet_flag(page, node, SheetGeneration::now(page, node)).get()
}

/// pyro: sets `disabled` of `node`'s current sheet object (`HTMLStyleElement.disabled`).
pub(crate) fn set_current_sheet_disabled(page: &PageDom, node: NodeId, disabled: bool) {
    if !page.dom.borrow().is_connected(node).unwrap_or(false) {
        return;
    }
    sheet_flag(page, node, SheetGeneration::now(page, node)).set(disabled);
    apply_sheet_disabled(page, node, disabled);
}

/// pyro: a link applied another response (a new sheet object, enabled): the style engine's flag,
/// which was the previous object's, no longer applies. Called as the association changes.
pub(crate) fn new_link_sheet(page: &PageDom, node: NodeId) {
    let dom = page.dom.borrow();
    page.layout.borrow_mut().style_mut().set_sheet_disabled(&dom, node, false);
}

fn not_constructed(what: &str) -> JsError {
    JsError::dom(
        "NotAllowedError",
        format!("Failed to execute '{what}' on 'CSSStyleSheet': Can't call {what} on non-constructed CSSStyleSheets."),
    )
}

/// The `{baseURL, media, disabled}` of `new CSSStyleSheet(options)`.
fn sheet_options(a: Value<'_>, doc_base: Option<&url::Url>) -> JsResult<(Option<String>, String, bool)> {
    if a.is_undefined() || a.is_null() {
        return Ok((None, String::new(), false));
    }
    let Some(options) = a.as_object() else {
        return Err(JsError::Type(
            "Failed to construct 'CSSStyleSheet': The provided value is not of type 'CSSStyleSheetInit'.".into(),
        ));
    };
    let base_url = options.get("baseURL")?;
    let base_url = if base_url.is_undefined() {
        None
    } else {
        let raw = dom_string(base_url)?;
        let resolved = url::Url::options()
            .base_url(doc_base)
            .parse(&raw)
            .map_err(|_| JsError::dom("NotAllowedError", "Failed to construct 'CSSStyleSheet': Invalid baseURL."))?;
        Some(resolved.into())
    };
    let disabled = options.get("disabled")?.to_bool();
    let media = options.get("media")?;
    let media = if media.is_undefined() {
        String::new()
    } else if let Some(list) = media.as_object().filter(|o| !o.is_function()) {
        // A MediaList: its mediaText.
        let text = list.get("mediaText")?;
        if text.is_undefined() {
            dom_string(media)?
        } else {
            dom_string(text)?
        }
    } else {
        dom_string(media)?
    };
    Ok((base_url, media.trim().to_owned(), disabled))
}

/// `StyleSheet`, the base of `CSSStyleSheet`: type, href, owner node, title,
/// media and disabled.
pub struct StyleSheet;
impl JsClass for StyleSheet {
    const NAME: &'static str = "StyleSheet";
    type Data = SheetData;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("ownerNode", |s, sh| match &sh.owner {
            SheetOwner::Node(h, _) if sh.owner.is_current() && h.page.dom.borrow().is_connected(h.id).js()? => {
                Ok(crate::node::wrap_node(s, &h.page, h.id)?.value())
            }
            _ => Ok(s.null()),
        });
        def.getter("parentStyleSheet", |s, sh| match &sh.owner {
            SheetOwner::Constructed(c) => match &c.import {
                Some(i) if is_attached(&*i.rule.owner.rules()?, i.rule.node()?) => Ok(i.rule.owner.wrapper(s)?.value()),
                _ => Ok(s.null()),
            },
            SheetOwner::Node(..) => Ok(s.null()),
        });
        def.getter("title", |s, sh| match &sh.owner {
            SheetOwner::Node(h, _) => {
                let dom = h.page.dom.borrow();
                // HTML/CSSOM: `title` on a `<style>`/`<link>` not in a document tree (e.g. in a shadow tree) is ignored.
                if !dom.in_document_tree(h.id) {
                    return Ok(s.null());
                }
                // An `xml-stylesheet` instruction's title is a pseudo-attribute.
                if let Some(pi) = dom.pi_stylesheet(h.id) {
                    return Ok(if pi.title.is_empty() { s.null() } else { s.string(&pi.title) });
                }
                Ok(dom.get_attribute(h.id, "title").js()?.filter(|t| !t.is_empty()).map_or(s.null(), |t| s.string(t)))
            }
            SheetOwner::Constructed(_) => Ok(s.null()),
        });
        def.getter("type", |s, _sh| Ok(s.string("text/css")));
        // [SameObject, PutForwards=mediaText].
        def.accessor(
            "media",
            |s, sh| {
                let key = match &sh.owner {
                    // pyro: one media list per sheet object (its generation in the key, as the
                    // sheet's own): a replaced sheet's list is not the new sheet's.
                    SheetOwner::Node(h, generation) => sheet_object_key(&h.page, h.id, *generation, 25),
                    SheetOwner::Constructed(c) => match &c.import {
                        Some(import) => return rule_media_list(s, &import.rule),
                        None => IdentityKey((1 << 56) | (1 << 53), c.id),
                    },
                };
                if let Some(o) = s.lookup_identity(key) {
                    return Ok(o.value());
                }
                Ok(s.wrap::<MediaList>(MediaOwner::Sheet(sh.owner.hold()?), Some(key))?.value())
            },
            |_s, sh, v| {
                if let SheetOwner::Constructed(c) = &sh.owner {
                    if let Some(import) = &c.import {
                        return MediaList::set(&import.rule.media_owner()?, &dom_string(v)?);
                    }
                }
                MediaList::set(&MediaOwner::Sheet(sh.owner.hold()?), &dom_string(v)?)
            },
        );
        def.getter("href", |s, sh| match &sh.owner {
            SheetOwner::Node(h, _) => {
                // The sheet's own location: a link whose `href` was set to another URL keeps the
                // sheet it loaded until the next one arrives (WPT stylesheet-not-removed-until-next-
                // stylesheet-loads).
                if let Some(href) = h.page.sheet_hrefs.borrow().get(&h.id) {
                    return Ok(s.string(href));
                }
                let dom = h.page.dom.borrow();
                if let Some(pi) = dom.pi_stylesheet(h.id) {
                    return Ok(s.string(&crate::html::resolve_url(&dom, h.id, &pi.href)));
                }
                Ok(match dom.get_attribute(h.id, "href").js()? {
                    Some(href) => s.string(&crate::html::resolve_url(&dom, h.id, href)),
                    None => s.null(),
                })
            }
            // A constructed sheet's location is its document's URL.
            SheetOwner::Constructed(c) if c.import.is_some() => Ok(s.string(&c.import.as_ref().map(|i| i.href.clone()).unwrap_or_default())),
            SheetOwner::Constructed(c) => match c.page.upgrade() {
                Some(page) => {
                    let dom = page.dom.borrow();
                    Ok(s.string(&crate::html::resolve_url(&dom, c.document, "")))
                }
                None => Ok(s.null()),
            },
        });
        def.accessor(
            "disabled",
            |s, sh| {
                Ok(s.boolean(match &sh.owner {
                    SheetOwner::Constructed(c) => c.disabled.get(),
                    // pyro: the sheet object's own flag (`sheet_flag`), current or detached.
                    SheetOwner::Node(..) => sh.flag.as_ref().is_some_and(|f| f.get()),
                }))
            },
            |_s, sh, v| {
                match &sh.owner {
                    SheetOwner::Constructed(c) => {
                        if c.disabled.replace(v.to_bool()) != v.to_bool() {
                            c.push();
                        }
                    }
                    // A `<style>`'s or `<link>`'s sheet: it applies nothing while disabled.
                    // pyro: this sheet object's flag; only the current one's applies.
                    // pyro: only the current sheet object's applies; a detached one's toggles nothing.
                    SheetOwner::Node(h, generation) => {
                        if let Some(flag) = &sh.flag {
                            flag.set(v.to_bool());
                        }
                        if *generation == SheetGeneration::now(&h.page, h.id) {
                            apply_sheet_disabled(&h.page, h.id, v.to_bool());
                        }
                    }
                }
                Ok(())
            },
        );
    }
}

pub struct CssStyleSheet;
impl JsClass for CssStyleSheet {
    const NAME: &'static str = "CSSStyleSheet";
    type Data = SheetData;
    type Parent = StyleSheet;
    fn define(def: &mut ClassDef<Self>) {
        def.constructor(0, |s, nt, a| {
            let page = crate::target::page_of(s)?;
            let doc_base = page
                .dom
                .borrow()
                .document_base_url(page.document())
                .ok()
                .and_then(|u| url::Url::parse(u).ok());
            let (base_url, media, disabled) = sheet_options(a.get(0), doc_base.as_ref())?;
            let sheet = Constructed::new_with_base(&page, media, disabled, base_url);
            let key = sheet.identity;
            s.wrap_new::<CssStyleSheet>(SheetData { owner: SheetOwner::Constructed(sheet), flag: None }, nt, Some(key))
        });
        def.getter("ownerRule", |s, sh| match &sh.owner {
            SheetOwner::Constructed(c) => match &c.import {
                Some(i) => Ok(rule_wrapper(s, i.rule.node()?, &i.rule.owner)?.value()),
                None => Ok(s.null()),
            },
            SheetOwner::Node(..) => Ok(s.null()),
        });
        def.getter("cssRules", rules_value);
        def.getter("rules", rules_value);
        def.method("insertRule", 1, |s, sh, a| {
            let rule = arg_string(&a, 0, "CSSStyleSheet.insertRule")?;
                    let index = if a.get(1).is_undefined() { 0 } else { to_u32(a.get(1))? as usize };
            let model = sh.owner.rules()?;
            let namespaces = model.namespaces.borrow().clone();
            insert_into(&model.list, &namespaces, Weak::new(), &rule, index, sh.owner.is_constructed())?;
            sh.owner.commit(&model);
            Ok(s.number(index as f64))
        });
        def.method("addRule", 0, |s, sh, a| {
            // Legacy: `addRule(selector, style, index)` inserts
            // `selector { style }` at `index` (the end by default); -1.
            let selector = if a.get(0).is_undefined() { "undefined".to_owned() } else { dom_string(a.get(0))? };
                    let block = if a.get(1).is_undefined() { "undefined".to_owned() } else { dom_string(a.get(1))? };
            let model = sh.owner.rules()?;
            let index =
                if a.get(2).is_undefined() { model.list.rules.borrow().len() } else { to_u32(a.get(2))? as usize };
            let namespaces = model.namespaces.borrow().clone();
            let rule = format!("{selector} {{ {block} }}");
            insert_into(&model.list, &namespaces, Weak::new(), &rule, index, sh.owner.is_constructed())?;
            sh.owner.commit(&model);
            Ok(s.number(-1.0))
        });
        def.method("deleteRule", 1, |s, sh, a| {
            a.require(1, "CSSStyleSheet.deleteRule")?;
            let index = to_u32(a.get(0))? as usize;
                    let model = sh.owner.rules()?;
            delete_from(&model.list, index)?;
            sh.owner.commit(&model);
            Ok(s.undefined())
        });
        def.method("removeRule", 0, |s, sh, a| {
            let index = if a.get(0).is_undefined() { 0 } else { to_u32(a.get(0))? as usize };
                    let model = sh.owner.rules()?;
            delete_from(&model.list, index)?;
            sh.owner.commit(&model);
            Ok(s.undefined())
        });
        def.method("replaceSync", 1, |s, sh, a| {
            let text = arg_string(&a, 0, "CSSStyleSheet.replaceSync")?;
            let Some(c) = (match &sh.owner {
                SheetOwner::Constructed(c) if c.import.is_none() => Some(c),
                _ => None,
            }) else {
                return Err(not_constructed("replaceSync"));
            };
            c.replace(&text);
            Ok(s.undefined())
        });
        def.promise_method("replace", 1, |s, sh, a| {
            let deferred = s.deferred()?;
            let promise = deferred.promise.get(s);
            // A promise-returning operation: argument errors reject.
            let text = match arg_string(&a, 0, "CSSStyleSheet.replace") {
                Ok(text) => text,
                Err(e) => {
                    deferred.reject(s, e.to_value(s))?;
                    return Ok(promise);
                }
            };
            match &sh.owner {
                SheetOwner::Constructed(c) if c.import.is_none() => {
                    c.replace(&text);
                    deferred.resolve(s, constructed_wrapper(s, c)?.value())?;
                }
                _ => deferred.reject(s, not_constructed("replace").to_value(s))?,
            }
            Ok(promise)
        });
    }
}

fn rules_value<'s>(s: &Scope<'s>, sh: &SheetData) -> JsResult<Value<'s>> {
    // pyro: the getter throws too, not only the list's members (`SheetOwner::rules`).
    sh.owner.rules()?;
    rule_list(s, sh.owner.key(), &sh.owner, None)
}

/// pyro: the data of `owner`'s current sheet object's wrapper, with its `disabled` cell.
fn node_sheet_data(page: &Rc<PageDom>, owner: NodeId) -> JsResult<SheetData> {
    let generation = SheetGeneration::now(page, owner);
    Ok(SheetData { owner: SheetOwner::Node(NodeHold::new(page, owner)?, generation), flag: Some(sheet_flag(page, owner, generation)) })
}

fn sheet_wrapper<'s>(s: &Scope<'s>, page: &Rc<PageDom>, owner: NodeId) -> JsResult<Object<'s>> {
    let key = sheet_key(page, owner);
    if let Some(o) = s.lookup_identity(key) {
        return Ok(o);
    }
    s.wrap::<CssStyleSheet>(node_sheet_data(page, owner)?, Some(key))
}

pub(crate) fn element_sheet<'s>(s: &Scope<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    let connected = n.page().dom.borrow().is_connected(n.id).js()?;
    if !connected {
        return Ok(s.null());
    }
    // `ProcessingInstruction.sheet`: only an `xml-stylesheet` that links CSS has one, once it loaded.
    if n.page().dom.borrow().node_type(n.id).js()? == pyro_dom::NodeType::ProcessingInstruction {
        return if pi_sheet_loaded(n.page(), n.id) { sheet_object(s, n.page(), n.id) } else { Ok(s.null()) };
    }
    // pyro: a `<link>` only has a sheet when it has `rel="stylesheet"` (and if `alternate`, a
    // non-empty `title`), and is not disabled (disabled links have no sheet in Chrome).
    let no_link_sheet = {
        let dom = n.page().dom.borrow();
        dom.element(n.id).is_ok_and(|e| {
            e.is_html()
                && &*e.name.local == "link"
                && (e.attr("disabled").is_some() || !link_has_stylesheet_rel(e.attr("rel"), e.attr("title")))
        })
    };
    if no_link_sheet {
        return Ok(s.null());
    }
    // pyro: a `<style>` whose type is not CSS has no sheet (HTML "update a style block").
    if n.page().dom.borrow().style_type_not_css(n.id) {
        return Ok(s.null());
    }
    // pyro: nor one CSP blocked (`style-src-elem`, as Chrome).
    crate::csp::resolve_inline_styles(n.page());
    if n.page().dom.borrow().style_element_blocked(n.id) {
        return Ok(s.null());
    }
    sheet_object(s, n.page(), n.id)
}

/// Whether an HTML `<link>` element's `rel` (and `title` when `alternate`) makes it a stylesheet link.
fn link_has_stylesheet_rel(rel: Option<&str>, title: Option<&str>) -> bool {
    let Some(rel) = rel else { return false };
    let mut is_stylesheet = false;
    let mut is_alternate = false;
    for token in rel.split_ascii_whitespace() {
        if token.eq_ignore_ascii_case("stylesheet") {
            is_stylesheet = true;
        } else if token.eq_ignore_ascii_case("alternate") {
            is_alternate = true;
        }
    }
    is_stylesheet && (!is_alternate || title.is_some_and(|t| !t.is_empty()))
}

/// Whether `node`, an `xml-stylesheet` processing instruction linking CSS, has its sheet: the
/// response is in (`PageDom::set_sheet_response`) and was a style sheet (a failed or refused one
/// leaves the style engine no sheet of the node).
fn pi_sheet_loaded(page: &PageDom, node: NodeId) -> bool {
    pi_sheet_loaded_with(page, &page.dom.borrow(), node)
}

fn pi_sheet_loaded_with(page: &PageDom, dom: &pyro_dom::Dom, node: NodeId) -> bool {
    dom.pi_stylesheet(node).is_some()
        && page.sheet_responses.borrow().contains_key(&node)
        && page.layout().style().sheet_own_text(node).is_some()
}

/// The CSSStyleSheet of the connected `<style>` or `<link>` element `owner`.
fn sheet_object<'s>(s: &Scope<'s>, page: &Rc<PageDom>, owner: NodeId) -> JsResult<Value<'s>> {
    let key = sheet_key(page, owner);
    if let Some(o) = s.lookup_identity(key) {
        return Ok(o.value());
    }
    Ok(s.wrap::<CssStyleSheet>(node_sheet_data(page, owner)?, Some(key))?.value())
}

/// `document.styleSheets`: the sheets of the document's `<style>` elements
/// and stylesheet links, in tree order. Live: it reads the tree each time.
pub struct StyleSheetList;

impl StyleSheetList {
    fn owners(root: &NodeHold) -> Vec<NodeId> {
        // pyro: a `<style>` CSP blocks has no sheet, from the moment it was inserted or changed.
        crate::csp::resolve_inline_styles(&root.page);
        let dom = root.page.dom.borrow();
        // A disconnected shadow root's `<style>`s have no sheets.
        if !dom.is_connected(root.id).unwrap_or(false) {
            return Vec::new();
        }
        let Ok(nodes) = dom.descendants(root.id) else { return Vec::new() };
        nodes
            .filter(|&n| {
                // An `xml-stylesheet` processing instruction in the prolog, once its sheet is there.
                if dom.pi_stylesheet(n).is_some() {
                    return pi_sheet_loaded_with(&root.page, &dom, n);
                }
                dom.element(n).is_ok_and(|e| match &*e.name.local {
                    // pyro: a `<style>` whose type is not CSS has no sheet.
                    "style" => {
                        (e.is_html() || e.namespace() == &markup5ever::ns!(svg))
                            && pyro_dom::Dom::style_type_is_css(e.attr("type"))
                            // pyro: nor one CSP blocked (`style-src-elem`).
                            && !dom.style_element_blocked(n)
                    }
                    "link" => {
                        e.is_html()
                            && link_has_stylesheet_rel(e.attr("rel"), e.attr("title"))
                            // pyro: a disabled link has no sheet (Chrome).
                            && e.attr("disabled").is_none()
                    }
                    _ => false,
                })
            })
            .collect()
    }
}

impl JsClass for StyleSheetList {
    const NAME: &'static str = "StyleSheetList";
    type Data = NodeHold;
    type Parent = NoParent;
    fn define(def: &mut ClassDef<Self>) {
        def.getter("length", |s, root| Ok(s.number(StyleSheetList::owners(root).len() as f64)));
        def.pure_method("item", 1, |s, root, a| match StyleSheetList::owners(root).get({
            a.require(1, "StyleSheetList.item")?;
            to_u32(a.get(0))? as usize
        }) {
            Some(&owner) => sheet_object(s, &root.page, owner),
            None => Ok(s.null()),
        });
        def.indexed(|s, root, i| match StyleSheetList::owners(root).get(i as usize) {
            Some(&owner) => sheet_object(s, &root.page, owner).map(Some),
            None => Ok(None),
        });
        def.indexed_iterator();
    }
}

/// `document.styleSheets` / `shadowRoot.styleSheets` (one list object per
/// document or shadow root and realm).
pub(crate) fn style_sheets<'s>(s: &Scope<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    let base = n.page().node_identity(n.id);
    let key = IdentityKey(base.0 | (1 << 61) | (24 << 48), base.1);
    if let Some(o) = s.lookup_identity(key) {
        return Ok(o.value());
    }
    Ok(s.wrap::<StyleSheetList>(NodeHold::new(n.page(), n.id)?, Some(key))?.value())
}

// ----- adoptedStyleSheets -----------------------------------------------------

/// Hidden on a document's or shadow root's wrapper: its `adoptedStyleSheets`
/// array (a proxy) and the array behind it.
const ADOPTED: &str = "__lpAdoptedSheets";
pub(crate) const ADOPTED_TARGET: &str = "__lpAdoptedSheetsTarget";
/// Hidden on `navigator`: the realm's proxy factory, made on first use.
const ADOPTED_FACTORY: &str = "lpAdoptedSheetsArray";

/// The `ObservableArray<CSSStyleSheet>` behaviour of `adoptedStyleSheets`
/// over a plain array: writes are checked (`check`) and every change
/// adopts the array's sheets (`sync`).
const ADOPTED_JS: &str = r#"(function (target, check, sync) {
  'use strict';
  const create = Object.create;
  const defineProp = Reflect.defineProperty;
  const setProp = Reflect.set;
  const delProp = Reflect.deleteProperty;
  const defIndex = (t, k, v) => {
    const d = create(null);
    d.value = v;
    d.writable = true;
    d.enumerable = true;
    d.configurable = true;
    return defineProp(t, k, d);
  };
  const index = (k) => typeof k === 'string' && String(k >>> 0) === k && (k >>> 0) !== 4294967295;
  return new Proxy(target, Object.assign(create(null), {
    set(t, k, v, r) {
      if (index(k)) {
        if (+k > t.length) return false;
        check(v);
        defIndex(t, k, v);
        sync(t);
        return true;
      }
      if (k === 'length') {
        const ok = setProp(t, k, v);
        sync(t);
        return ok;
      }
      return setProp(t, k, v, r);
    },
    defineProperty(t, k, d) {
      if (index(k)) {
        if (+k > t.length || !('value' in d)) return false;
        check(d.value);
        defIndex(t, k, d.value);
        sync(t);
        return true;
      }
      const ok = defineProp(t, k, d);
      if (k === 'length') sync(t);
      return ok;
    },
    deleteProperty(t, k) {
      if (index(k)) {
        if (+k >= t.length) return true;
        if (+k !== t.length - 1) return false;
        t.length = t.length - 1;
        sync(t);
        return true;
      }
      return delProp(t, k);
    },
  }));
})"#;

const ADOPTED_SET_INDEX_JS: &str = r#"(function (t, i, v) {
  const d = Object.create(null);
  d.value = v;
  d.writable = true;
  d.enumerable = true;
  d.configurable = true;
  Reflect.defineProperty(t, String(i), d);
})"#;
const ADOPTED_SET_INDEX: &str = "lpAdoptedSheetsSetIndex";

pub(crate) fn define_adopted_index(s: &Scope<'_>, page: &Rc<PageDom>, target: Object<'_>, i: u32, v: Value<'_>) -> JsResult<()> {
    let navigator = crate::window::navigator(s, page)?
        .as_object()
        .ok_or_else(|| JsError::Type("adoptedStyleSheets is unavailable".into()))?;
    let setter = match s.get_hidden(navigator, ADOPTED_SET_INDEX)? {
        Some(f) => f,
        None => {
            let f = s.eval(ADOPTED_SET_INDEX_JS, Some("pyro://internal/adopted-style-sheets-set.js"), 1)?;
            s.set_hidden(navigator, ADOPTED_SET_INDEX, f)?;
            f
        }
    };
    let setter = setter.as_object().ok_or_else(|| JsError::Type("adoptedStyleSheets is unavailable".into()))?;
    setter.call(None, &[target.value(), s.number(i as f64), v])?;
    Ok(())
}

/// Clears `adoptedStyleSheets` of any shadow roots adopted into an unrelated document.
pub(crate) fn drain_cleared_adopted_sheets(s: &Scope<'_>, page: &Rc<PageDom>) {
    let roots = page.dom.borrow_mut().take_cleared_adopted_shadow_roots();
    for sr in roots {
        if page.adopted_sheets.borrow_mut().remove(&sr).is_some() {
            page.set_adopted_sheets(sr, Vec::new());
        }
        if let Ok(holder) = crate::node::wrap_node(s, page, sr) {
            if let Ok(Some(target)) = s.get_hidden(holder, ADOPTED_TARGET) {
                if let Some(target) = target.as_object() {
                    let _ = target.set_atom("length", s.number(0.0));
                }
            }
        }
    }
}

/// The constructed sheet `v` is, if `scope` (a document or shadow root) may
/// adopt it.
fn adoptable(s: &Scope<'_>, page: &PageDom, scope: NodeId, v: Value<'_>) -> JsResult<Rc<Constructed>> {
    let Some(sheet) = s.unwrap::<CssStyleSheet>(v) else {
        return Err(JsError::Type(
            "Failed to set the 'adoptedStyleSheets' property: Failed to convert value to 'CSSStyleSheet'.".into(),
        ));
    };
    // pyro: an `@import`ed sheet (`CSSImportRule.styleSheet`) is not a constructed one either.
    let c = match &sheet.owner {
        SheetOwner::Constructed(c) if c.import.is_none() => c,
        _ => return Err(JsError::dom("NotAllowedError", "Can't adopt non-constructed stylesheets.")),
    };
    let document = page.dom.borrow().node_document(scope).js()?;
    if c.document != document {
        return Err(JsError::dom(
            "NotAllowedError",
            "Sharing constructed stylesheets in multiple documents is not allowed",
        ));
    }
    Ok(c.clone())
}

/// `scope` adopts `sheets`, in order.
pub(crate) fn adopt(page: &PageDom, scope: NodeId, sheets: Vec<Rc<Constructed>>) {
    let texts = sheets.iter().map(|c| (c.id, c.applied_text())).collect();
    if sheets.is_empty() {
        page.adopted_sheets.borrow_mut().remove(&scope);
    } else {
        page.adopted_sheets.borrow_mut().insert(scope, sheets);
    }
    page.set_adopted_sheets(scope, texts);
}

/// The sheets of an array-like `list`, each checked.
fn adoptable_list(s: &Scope<'_>, page: &PageDom, scope: NodeId, list: Object<'_>) -> JsResult<Vec<Rc<Constructed>>> {
    let len = to_u32(list.get("length")?)?;
    (0..len).map(|i| adoptable(s, page, scope, list.get_index(i)?)).collect()
}

/// `adoptedStyleSheets` of the document or shadow root `n`: one array per
/// scope and realm, made on first read.
pub(crate) fn adopted_style_sheets<'s>(s: &Scope<'s>, n: &NodeData) -> JsResult<Value<'s>> {
    crate::css_modules::drain_shadow_adopted(n.page());
    drain_cleared_adopted_sheets(s, n.page());
    crate::css_modules::flush_adopted_js_sync(s, n.page());
    let holder = crate::node::wrap_node(s, n.page(), n.id)?;
    if let Some(array) = s.get_hidden(holder, ADOPTED)? {
        return Ok(array);
    }
    let target = s.array(&[])?;
    let sheets = n.page().adopted_sheets.borrow().get(&n.id).cloned().unwrap_or_default();
    for (i, c) in sheets.iter().enumerate() {
        define_adopted_index(s, n.page(), target, i as u32, constructed_wrapper(s, c)?.value())?;
    }
    let navigator = crate::window::navigator(s, n.page())?
        .as_object()
        .ok_or_else(|| JsError::Type("adoptedStyleSheets is unavailable".into()))?;
    let factory = match s.get_hidden(navigator, ADOPTED_FACTORY)? {
        Some(f) => f,
        None => {
            let f = s.eval(ADOPTED_JS, Some("pyro://internal/adopted-style-sheets.js"), 1)?;
            s.set_hidden(navigator, ADOPTED_FACTORY, f)?;
            f
        }
    };
    let scope = n.id;
    let check = s.function("check", move |s, _this, a| {
        let page = crate::target::page_of(s)?;
        adoptable(s, &page, scope, a.get(0))?;
        Ok(s.undefined())
    })?;
    let sync = s.function("sync", move |s, _this, a| {
        let page = crate::target::page_of(s)?;
        let list = a.get(0).as_object().ok_or_else(|| JsError::Type("not an array".into()))?;
        let sheets = adoptable_list(s, &page, scope, list)?;
        adopt(&page, scope, sheets);
        Ok(s.undefined())
    })?;
    let factory = factory.as_object().ok_or_else(|| JsError::Type("adoptedStyleSheets is unavailable".into()))?;
    let array = factory.call(None, &[target.value(), check.value(), sync.value()])?;
    s.set_hidden(holder, ADOPTED, array)?;
    s.set_hidden(holder, ADOPTED_TARGET, target.value())?;
    Ok(array)
}

/// `adoptedStyleSheets = value`: the sheets of the sequence `value`.
pub(crate) fn set_adopted_style_sheets(s: &Scope<'_>, n: &NodeData, value: Value<'_>) -> JsResult<()> {
    let list = value.as_object().filter(|o| !o.is_function()).ok_or_else(|| {
        JsError::Type(
            "Failed to set the 'adoptedStyleSheets' property: The provided value cannot be converted to a sequence."
                .into(),
        )
    })?;
    let sheets = adoptable_list(s, n.page(), n.id, list)?;
    // The array a script holds shows the new sheets.
    let holder = crate::node::wrap_node(s, n.page(), n.id)?;
    if let Some(target) = s.get_hidden(holder, ADOPTED_TARGET)?.and_then(|t| t.as_object()) {
        let values: Vec<Value<'_>> = (0..sheets.len() as u32).map(|i| list.get_index(i)).collect::<JsResult<_>>()?;
        target.set_atom("length", s.number(0.0))?;
        for (i, v) in values.into_iter().enumerate() {
            define_adopted_index(s, n.page(), target, i as u32, v)?;
        }
    }
    adopt(n.page(), n.id, sheets);
    Ok(())
}

pub(crate) fn register(engine: &pyro_js::Engine) {
    engine.register::<CssStyleDeclaration>();
    engine.register::<CssPositionTryDescriptors>();
    engine.register::<CssStyleProperties>();
    engine.register::<StyleSheet>();
    engine.register::<CssStyleSheet>();
    engine.register::<MediaList>();
    engine.register::<StyleSheetList>();
    engine.register::<CssRuleList>();
    engine.register::<CssRule>();
    engine.register::<CssStyleRule>();
    engine.register::<CssGroupRule>();
    engine.register::<CssConditionRule>();
    engine.register::<CssMediaRule>();
    engine.register::<CssCustomMediaRule>();
    engine.register::<CssSupportsRule>();
    engine.register::<CssSupportsConditionRule>();
    engine.register::<CssContainerRule>();
    engine.register::<CssNavigationRule>();
    engine.register::<CssImportRule>();
    engine.register::<CssFontFaceRule>();
    engine.register::<CssFontFaceDescriptors>();
    engine.register::<CssPageRule>();
    engine.register::<CssPageDescriptors>();
    engine.register::<CssMarginRule>();
    engine.register::<CssKeyframesRule>();
    engine.register::<CssKeyframeRule>();
    engine.register::<CssNamespaceRule>();
    engine.register::<CssFontFeatureValuesRule>();
    engine.register::<CssFontFeatureValuesMap>();
    engine.register::<CssLayerBlockRule>();
    engine.register::<CssLayerStatementRule>();
    engine.register::<CssPropertyRule>();
    engine.register::<CssNestedDeclarations>();
    engine.register::<CssFunctionDeclarations>();
    engine.register::<CssFunctionDescriptors>();
    engine.register::<CssFunctionRule>();
    engine.register::<CssMixinRule>();
    engine.register::<CssResultRule>();
    engine.register::<CssApplyBlockRule>();
    engine.register::<CssContentsRule>();
    engine.register::<CssPrivateRule>();
    engine.register::<CssFontPaletteValuesRule>();
    engine.register::<CssStartingStyleRule>();
    engine.register::<CssScopeRule>();
    engine.register::<CssPositionTryRule>();
    engine.register::<CssViewTransitionRule>();
    engine.register::<CssCounterStyleRule>();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn declaration_token_boundaries() {
        let declarations = parse_declarations(r#"CONTENT: "\"}/*;"; /* ; ' */ --Mixed: [a;b] ! /* ; */ important; color: blue;"#);
        assert_eq!(declarations.len(), 3);
        assert_eq!((&*declarations[0].name, &*declarations[0].value), ("content", r#""\"}/*;""#));
        assert_eq!((&*declarations[1].name, &*declarations[1].value, declarations[1].important), ("--Mixed", "[a;b]", true));
        assert_eq!(declarations[2].value, "blue");
        let escaped = parse_declarations(r"--a\,b: value;");
        assert_eq!(escaped[0].name, "--a,b");
        assert_eq!(parse_declarations(&serialize_declarations(&escaped)), escaped);
    }

    #[test]
    fn declarations() {
        let d = parse_declarations("color: red; background: url(\"a;b.png\") ; --x: 1 ;display:none !important");
        assert_eq!(d.len(), 4);
        assert_eq!(d[1].value, "url(\"a;b.png\")");
        assert!(d[3].important);
        assert_eq!(camel_to_css("backgroundColor"), "background-color");
        assert_eq!(camel_to_css("webkitTransform"), "-webkit-transform");
        assert_eq!(serialize_declarations(&d[..1]), "color: red;");
        assert!(UNPARSED.windows(2).all(|w| w[0] < w[1]), "UNPARSED is sorted");
    }
}
