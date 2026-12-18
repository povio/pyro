//! Stylesheet model and cascade for the property subset upstream's renderless
//! layout acts on. Port of `src/browser/StyleManager.zig` (lightpanda-io/browser
//! @ 2ad38773); line references below are to that file unless noted.
//!
//! Tracked properties (StyleManager.zig:1423-1660): `display`, `visibility`,
//! `opacity` (only `0` matters), `pointer-events`, `overflow-x/-y` (and the
//! `overflow` shorthand), `overscroll-behavior-x/-y` (and shorthand), `width`,
//! `height`, `touch-action`, `text-transform`, `position`, `float`, plus
//! custom properties (`--*`, StyleManager.zig:1706-1735, 1918-1990) and
//! `font-size` resolved from inline styles only (StyleManager.zig:1992-2089).
//!
//! Cascade (StyleManager.zig:963-1057, 1761-1781): per property the
//! declaration with the highest packed priority wins, where priority is
//! `important:1 | layer_rank:11 | specificity:30 | doc_order:22`. Normal inline
//! declarations sit above every normal rule, `!important` rules above those,
//! `!important` inline above everything. `@layer` ranks follow css-cascade-5
//! (StyleManager.zig:361-454); `@media` blocks apply when the query matches
//! the current [`Viewport`] (StyleManager.zig:162-175). Nesting of `@media` /
//! `@layer` is capped at 32 levels (StyleManager.zig:115). Rules whose
//! rightmost compound has a dynamic pseudo-class (`:hover`, `:active`,
//! `:focus`, `:focus-within`, `:focus-visible`, `:visited`, `:target`) or a
//! pseudo-element are skipped (StyleManager.zig:1198-1235).
//!
//! In pyro the cascade itself is the layout engine's (Stylo in
//! Blitz, [`StyleEngine::stylo_style`]): pseudo-element rules apply, and
//! [`StyleEngine::pseudo_style`] reads `::before` / `::after` styles
//! ([`StyleEngine::css_content`] for their generated text).
//!
//! The UA stylesheet subset (`display: none` for unrendered tags, `[hidden]`,
//! `input[type=hidden i]`, closed `<dialog>`, closed popovers, closed
//! `<details>` content) is applied only when no author rule set `display`
//! (StyleManager.zig:1061-1099, 1494-1504).
//!
//! Inheritance: `visibility`, `pointer-events` and the display:none/opacity:0
//! "in hidden subtree" bits inherit along the flat tree (shadow content from
//! its host); `touch-action` is the element's own (the ancestors' count at a touch);
//! `text-transform` inherits along `parentElement`. The others are the element's own value.
//!
//! Memoization: computed values are cached per element and dropped whenever
//! `Dom::version()`, the engine's own generation (sheets, viewport, popover
//! state, [`StyleEngine::invalidate`]) or the document's focused/hovered
//! element changes (upstream's `Page.style_version`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cssparser::{ParseError, Parser, Token};
use markup5ever::local_name;
use rustc_hash::FxHashSet;

use crate::dom::Dom;
use crate::media::{self, Viewport};
use crate::node::{NodeId, NodeKind, NIL};

/// The font-size an element inherits when nothing declares one
/// (StyleManager.zig:1998).
pub const DEFAULT_FONT_SIZE: f64 = 16.0;

/// The id of the sheet of script-added font faces among the document's adopted sheets.
const SCRIPT_FONTS_SHEET: u64 = u64::MAX;

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

/// Only the `display` values the layout acts on (StyleManager.zig:1307-1319).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum Display {
    None,
    Flex,
    Grid,
    #[default]
    Other,
}

/// The tree-abiding pseudo-elements the style engine computes styles for.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum PseudoElement {
    Before,
    After,
    Marker,
    PickerSelect,
    Backdrop,
    FirstLetter,
    FirstLine,
}

impl PseudoElement {
    /// `getComputedStyle`'s `pseudoElt` argument: `::before` / `::after`
    /// (and the legacy `:before` / `:after`), ASCII case-insensitively.
    pub fn parse(text: &str) -> Option<PseudoElement> {
        let name = text.strip_prefix("::").or_else(|| text.strip_prefix(':'))?;
        if name.eq_ignore_ascii_case("before") {
            Some(PseudoElement::Before)
        } else if name.eq_ignore_ascii_case("after") {
            Some(PseudoElement::After)
        } else if text.starts_with("::") && name.eq_ignore_ascii_case("marker") {
            Some(PseudoElement::Marker)
        } else if text.starts_with("::") && name.eq_ignore_ascii_case("picker(select)") {
            Some(PseudoElement::PickerSelect)
        } else if name.eq_ignore_ascii_case("first-letter") {
            Some(PseudoElement::FirstLetter)
        } else if name.eq_ignore_ascii_case("first-line") {
            Some(PseudoElement::FirstLine)
        } else {
            None
        }
    }
}

/// Case-changing component of `text-transform`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum TextTransformCase {
    #[default]
    None,
    Capitalize,
    Uppercase,
    Lowercase,
    MathAuto,
}

/// `text-transform` value (`inherit`/`unset`/undeclared vs none/case/width/kana).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TextTransform {
    pub inherit: bool,
    pub case: TextTransformCase,
    pub full_width: bool,
    pub full_size_kana: bool,
}

impl Default for TextTransform {
    fn default() -> Self {
        Self::Inherit
    }
}

#[allow(non_upper_case_globals)]
impl TextTransform {
    pub const Inherit: Self = Self { inherit: true, case: TextTransformCase::None, full_width: false, full_size_kana: false };
    pub const None: Self = Self { inherit: false, case: TextTransformCase::None, full_width: false, full_size_kana: false };
    pub const Capitalize: Self = Self { inherit: false, case: TextTransformCase::Capitalize, full_width: false, full_size_kana: false };
    pub const Uppercase: Self = Self { inherit: false, case: TextTransformCase::Uppercase, full_width: false, full_size_kana: false };
    pub const Lowercase: Self = Self { inherit: false, case: TextTransformCase::Lowercase, full_width: false, full_size_kana: false };
    pub const MathAuto: Self = Self { inherit: false, case: TextTransformCase::MathAuto, full_width: false, full_size_kana: false };

    /// `None` for an invalid value, which drops the declaration.
    #[allow(dead_code)]
    fn parse(value: &str) -> Option<TextTransform> {
        let t = value.trim();
        let ci = |k: &str| t.eq_ignore_ascii_case(k);
        if ci("inherit") || ci("unset") || ci("revert") || ci("revert-layer") {
            return Some(TextTransform::Inherit);
        }
        if ci("initial") || ci("none") {
            return Some(TextTransform::None);
        }
        let mut case = None;
        let mut full_width = false;
        let mut full_size_kana = false;
        let mut any = false;
        for token in t.split(is_ascii_ws_char).filter(|s| !s.is_empty()) {
            any = true;
            if token.eq_ignore_ascii_case("full-width") {
                if full_width || case == Some(TextTransformCase::MathAuto) {
                    return None;
                }
                full_width = true;
                continue;
            }
            if token.eq_ignore_ascii_case("full-size-kana") {
                if full_size_kana || case == Some(TextTransformCase::MathAuto) {
                    return None;
                }
                full_size_kana = true;
                continue;
            }
            let parsed_case = if token.eq_ignore_ascii_case("uppercase") {
                TextTransformCase::Uppercase
            } else if token.eq_ignore_ascii_case("lowercase") {
                TextTransformCase::Lowercase
            } else if token.eq_ignore_ascii_case("capitalize") {
                TextTransformCase::Capitalize
            } else if token.eq_ignore_ascii_case("math-auto") {
                if full_width || full_size_kana {
                    return None;
                }
                TextTransformCase::MathAuto
            } else {
                return None;
            };
            if case.is_some() {
                return None;
            }
            case = Some(parsed_case);
        }
        if !any {
            return None;
        }
        Some(TextTransform {
            inherit: false,
            case: case.unwrap_or(TextTransformCase::None),
            full_width,
            full_size_kana,
        })
    }

    /// The computed-value keyword, as getComputedStyle reports it.
    pub fn keyword(self) -> String {
        if self.inherit || self == Self::None {
            return "none".into();
        }
        let mut parts = Vec::new();
        match self.case {
            TextTransformCase::None => {}
            TextTransformCase::Capitalize => parts.push("capitalize"),
            TextTransformCase::Uppercase => parts.push("uppercase"),
            TextTransformCase::Lowercase => parts.push("lowercase"),
            TextTransformCase::MathAuto => parts.push("math-auto"),
        }
        if self.full_width {
            parts.push("full-width");
        }
        if self.full_size_kana {
            parts.push("full-size-kana");
        }
        if parts.is_empty() {
            "none".into()
        } else {
            parts.join(" ")
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum LengthUnit {
    /// Declared but unsupported (auto, em, ...), or undeclared.
    #[default]
    Auto,
    /// Intrinsic sizes (min-/max-/fit-content).
    Content,
    /// Percentage; requires a definite containing size from layout.
    Percentage,
    Px,
    Vw,
    Vh,
}

/// A declared `width` / `height` (StyleManager.zig:1378-1421). The value is
/// kept as `f32` like upstream's packed struct.
#[derive(Copy, Clone, Debug, PartialEq, Default)]
pub struct Length {
    pub value: f32,
    pub unit: LengthUnit,
}

impl Length {
    /// Pixels, or `None` when it needs layout to resolve.
    pub fn resolve(&self, viewport: &Viewport) -> Option<f64> {
        let v = self.value as f64;
        match self.unit {
            LengthUnit::Auto | LengthUnit::Content | LengthUnit::Percentage => None,
            LengthUnit::Px => Some(v),
            LengthUnit::Vw => Some(v * viewport.width as f64 / 100.0),
            LengthUnit::Vh => Some(v * viewport.height as f64 / 100.0),
        }
    }
}

fn is_ascii_ws_char(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// Options of `Element.checkVisibility()` (StyleManager.zig:1770-1773).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckVisibilityOptions {
    pub check_visibility: bool,
    pub check_opacity: bool,
}

/// StyleManager.zig:633.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Rendering {
    Visible,
    /// Hidden alone (visibility:hidden), a descendant can opt back in.
    Invisible,
    /// The element and its subtree are not rendered (display:none).
    None,
}

/// Scroll axes (upstream `Element.ScrollAxes`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrollAxes {
    pub x: bool,
    pub y: bool,
}

// ---------------------------------------------------------------------------
// Declarations
// ---------------------------------------------------------------------------

/// One `name: value [!important]` declaration, as written (value trimmed,
/// `!important` stripped).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declaration {
    pub name: String,
    pub value: String,
    pub important: bool,
}

/// Parses a declaration list (a style attribute or a rule body). Port of
/// upstream `css/Parser.zig` DeclarationsIterator (Parser.zig:131-240):
/// at-rules and invalid declarations are skipped, the value spans from its
/// first to its last significant token, and a trailing `! important` pair
/// sets `important`. Empty values are dropped.
pub fn parse_declarations(text: &str) -> Vec<Declaration> {
    let mut p = Parser::new(text);
    let mut out = Vec::new();
    parse_declaration_list(&mut p, text, &mut out);
    out
}

/// The next token (comments and whitespace included), detached from the
/// parser borrow.
fn next_tok<'i>(p: &mut Parser<'i>) -> Option<Token<'i>> {
    p.next_including_whitespace_and_comments().ok().cloned()
}

fn is_block_opener(t: &Token<'_>) -> bool {
    matches!(t, Token::Function(_) | Token::ParenthesisBlock | Token::SquareBracketBlock | Token::CurlyBracketBlock)
}

/// Consumes the contents of the block `t` opened, if it opened one.
fn consume_block_of(p: &mut Parser<'_>, t: &Token<'_>) {
    if is_block_opener(t) {
        let _: Result<(), ParseError<()>> = p.parse_nested_block(|n| {
            while n.next_including_whitespace_and_comments().is_ok() {}
            Ok(())
        });
    }
}

fn parse_declaration_list(p: &mut Parser<'_>, src: &str, out: &mut Vec<Declaration>) {
    while let Some(tok) = next_tok(p) {
        match tok {
            Token::WhiteSpace(_) | Token::Comment(_) | Token::Semicolon => {}
            Token::AtKeyword(_) => skip_at_rule(p),
            Token::Ident(ref name) => {
                if let Some(d) = consume_declaration(p, src, name) {
                    out.push(d);
                }
            }
            t => {
                consume_block_of(p, &t);
                skip_invalid_declaration(p);
            }
        }
    }
}

/// Up to `;` or past a `{}` block.
fn skip_at_rule(p: &mut Parser<'_>) {
    while let Some(t) = next_tok(p) {
        match t {
            Token::Semicolon => return,
            Token::CurlyBracketBlock => {
                consume_block_of(p, &t);
                return;
            }
            t => consume_block_of(p, &t),
        }
    }
}

/// Up to and including the next top-level `;`.
fn skip_invalid_declaration(p: &mut Parser<'_>) {
    while let Some(t) = next_tok(p) {
        if let Token::Semicolon = t {
            return;
        }
        consume_block_of(p, &t);
    }
}

#[derive(Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
    bang: bool,
    important_ident: bool,
}

/// Parser.zig:168-234.
fn consume_declaration(p: &mut Parser<'_>, src: &str, name: &str) -> Option<Declaration> {
    loop {
        match next_tok(p)? {
            Token::WhiteSpace(_) | Token::Comment(_) => continue,
            Token::Colon => break,
            Token::Semicolon => return None,
            t => {
                consume_block_of(p, &t);
                skip_invalid_declaration(p);
                return None;
            }
        }
    }
    let mut first: Option<usize> = None;
    let mut last: Option<Span> = None;
    let mut prev: Option<Span> = None;
    let mut saw_ws_or_comment = false;
    loop {
        let start = p.position().byte_index();
        let Some(tok) = next_tok(p) else { break };
        if let Token::Semicolon = tok {
            break;
        }
        consume_block_of(p, &tok);
        let end = p.position().byte_index();
        if matches!(tok, Token::WhiteSpace(_) | Token::Comment(_)) {
            saw_ws_or_comment = true;
            continue;
        }
        let span = Span {
            start,
            end,
            bang: matches!(tok, Token::Delim('!')),
            important_ident: matches!(&tok, Token::Ident(i) if i.eq_ignore_ascii_case("important")),
        };
        first.get_or_insert(start);
        prev = last;
        last = Some(span);
    }
    let Some(value_start) = first else {
        return (is_custom_property(name) && saw_ws_or_comment)
            .then(|| Declaration { name: name.to_owned(), value: " ".to_owned(), important: false });
    };
    let last = last?;
    let mut end = last.end;
    let mut important = false;
    if last.important_ident {
        if let Some(bang) = prev.filter(|s| s.bang) {
            important = true;
            if value_start >= bang.start {
                return None;
            }
            end = bang.start;
        }
    }
    let value = src.get(value_start..end)?.trim_matches(CSS_WS_ASCII);
    if value.is_empty() {
        return None;
    }
    Some(Declaration { name: name.to_owned(), value: value.to_owned(), important })
}

const CSS_WS_ASCII: &[char] = &[' ', '\t', '\r', '\n', '\x0b', '\x0c'];

/// The `<x> [<y>]` shorthands the cascade tracks expanded
/// (`css/Parser.zig:36-41`).
const AXIS_SHORTHANDS: &[(&str, &str, &str)] = &[
    ("overflow", "overflow-x", "overflow-y"),
    ("overscroll-behavior", "overscroll-behavior-x", "overscroll-behavior-y"),
];

fn axis_shorthand(name: &str) -> Option<(&'static str, &'static str)> {
    AXIS_SHORTHANDS.iter().find(|(n, _, _)| n.eq_ignore_ascii_case(name)).map(|&(_, x, y)| (x, y))
}

/// `css/Parser.zig:80-88`.
fn split_axis_pair(value: &str) -> Option<(&str, &str)> {
    let mut it = value.split(is_ascii_ws_char).filter(|s| !s.is_empty());
    let x = it.next()?;
    let y = it.next().unwrap_or(x);
    if it.next().is_some() {
        return None;
    }
    Some((x, y))
}

fn is_custom_property(name: &str) -> bool {
    name.starts_with("--")
}

/// The scroll directions `touch-action` can deny a touch pan along (Pointer Events 3, "the
/// touch-action CSS property"): a bit per direction the content would scroll toward, so a finger
/// moving right scrolls left (`pan-left`) and a finger moving up scrolls down (`pan-down`).
pub const TOUCH_PAN_LEFT: u8 = 1;
pub const TOUCH_PAN_RIGHT: u8 = 2;
pub const TOUCH_PAN_UP: u8 = 4;
pub const TOUCH_PAN_DOWN: u8 = 8;
pub const TOUCH_PINCH_ZOOM_DENIED: u8 = 16;

/// StyleManager.zig:1536-1540 (`overlay` is Chrome's legacy alias of auto).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Overflow {
    #[default]
    Visible,
    Clip,
    Hidden,
    Scroll,
}

/// The computed `overflow-x`/`overflow-y` keyword of one declared value
/// after the per-axis coercion (`visible` → `auto` when
/// the other axis scrolls); `overlay` computes to `auto`.
pub(crate) fn computed_overflow_keywords(x: Option<&str>, y: Option<&str>) -> (String, String) {
    let norm = |v: Option<&str>| -> String {
        match v.map(|v| v.trim().to_ascii_lowercase()) {
            Some(v) if matches!(v.as_str(), "visible" | "hidden" | "clip" | "scroll" | "auto") => v,
            Some(v) if v == "overlay" => "auto".into(),
            _ => "visible".into(),
        }
    };
    let (x, y) = (norm(x), norm(y));
    let scroller = |v: &str| matches!(v, "hidden" | "scroll" | "auto");
    if !(scroller(&x) || scroller(&y)) {
        return (x, y);
    }
    let fix = |v: String| match v.as_str() {
        "visible" => "auto".to_owned(),
        _ => v,
    };
    (fix(x), fix(y))
}

/// An element's inline `style` attribute as the CSSOM declaration would hold
/// it: names lowercased (custom properties keep their case), axis shorthands
/// stored as their longhands, a normal declaration never overriding an
/// earlier `!important` one, an empty value removing the property
/// (upstream CSSStyleDeclaration.applyDeclarations).
#[derive(Clone, Debug, Default)]
pub struct InlineStyle {
    pub props: Vec<Declaration>,
}

impl InlineStyle {
    pub fn parse(text: &str) -> InlineStyle {
        let mut s = InlineStyle::default();
        for d in parse_declarations(text) {
            s.set(&d.name, &d.value, d.important);
        }
        s
    }

    fn set(&mut self, name: &str, value: &str, important: bool) {
        if let Some((x, y)) = axis_shorthand(name) {
            let Some((vx, vy)) = split_axis_pair(value) else { return };
            let (vx, vy) = (vx.to_owned(), vy.to_owned());
            self.set(x, &vx, important);
            self.set(y, &vy, important);
            return;
        }
        let name = if is_custom_property(name) { name.to_owned() } else { name.to_ascii_lowercase() };
        let pos = self.props.iter().position(|p| p.name == name);
        if let Some(i) = pos {
            if self.props[i].important && !important {
                return;
            }
            if value.is_empty() {
                self.props.remove(i);
                return;
            }
            self.props[i].value = value.to_owned();
            self.props[i].important = important;
        } else if !value.is_empty() {
            self.props.push(Declaration { name, value: value.to_owned(), important });
        }
    }

    /// `declaredValue` + `declaredImportant` (CSSStyleDeclaration.zig:156-228):
    /// an axis shorthand reads as its longhands when both are present with
    /// the same priority.
    pub fn get(&self, name: &str) -> Option<(String, bool)> {
        let find = |n: &str| self.props.iter().find(|p| p.name == n);
        if let Some((x, y)) = axis_shorthand(name) {
            let px = find(x)?;
            let py = find(y)?;
            if px.important != py.important {
                return None;
            }
            let v = if px.value == py.value { px.value.clone() } else { format!("{} {}", px.value, py.value) };
            return Some((v, px.important));
        }
        let key = if is_custom_property(name) { name.to_owned() } else { name.to_ascii_lowercase() };
        find(&key).map(|p| (p.value.clone(), p.important))
    }
}

/// The memoized computed style of one element. Inherited fields are
/// resolved against the flat-tree parent; the rest are the element's own.
#[derive(Clone, Copy, Debug, Default)]
pub struct ComputedStyle {
    /// Own display (author value, else the UA display:none fallback).
    pub display: Display,
    pub block_flex_or_grid: bool,
    /// Whether an author (inline or sheet) declaration set `display`.
    pub author_display: bool,
    /// Inherited `visibility: hidden | collapse`.
    pub visibility_hidden: bool,
    /// Inherited `pointer-events: none`.
    pub pointer_events_none: bool,
    /// Inert for hit testing, focus and find, including computed CSS interactivity.
    pub inert: bool,
    /// Host-language inertness propagated independently of CSS inheritance.
    host_inert: bool,
    /// This element or a flat-tree ancestor has display:none, or an ancestor has
    /// `content-visibility: hidden` (its contents are skipped: not rendered, not focusable,
    /// not visible to checkVisibility; `[hidden=until-found]` is one).
    pub in_display_none: bool,
    /// Own `content-visibility: hidden`: the descendants are skipped content.
    content_hidden: bool,
    /// Own `content-visibility: hidden` on a box that skips its contents (containment applies to
    /// it: not `display: contents`, an inline box, a table or a form control).
    pub skips_contents: bool,
    /// An ancestor skips its contents so: this element is in skipped contents (it is displayed,
    /// unlike under `display: none`, but its text is not rendered text).
    pub in_hidden_contents: bool,
    /// This element or a flat-tree ancestor has opacity:0.
    pub in_opacity_zero: bool,
    pub overflow_x_scrolls: bool,
    pub overflow_x_clips: bool,
    pub overflow_y_scrolls: bool,
    pub overflow_y_clips: bool,
    /// A scroll container: `overflow` is `hidden`, `scroll` or `auto` in an
    /// axis (`clip` clips without one).
    pub scroll_container: bool,
    pub overscroll_x_contains: bool,
    pub overscroll_y_contains: bool,
    pub width: Length,
    pub height: Length,
    /// The scroll directions (`TOUCH_PAN_*`) this element's own `touch-action` denies; 0 when it
    /// is `auto` or does not apply to the element. Not intersected with the ancestors': the
    /// effective value depends on the scroll containers between them and the touch target (see
    /// `touch_pan_denied` in pyro-webapi's input.rs).
    pub pan_denied: u8,
    /// Own cascaded text-transform (`Inherit` takes the parent's).
    pub text_transform: TextTransform,
    pub white_space: WhiteSpace,
    pub absolutely_positioned: bool,
    pub floated: bool,
    /// Own computed `position`.
    pub position: Position,
    /// Own computed `display` is `contents` (the element generates no box).
    pub display_contents: bool,
    /// Own computed `display` is an atomic inline (`inline-block`,
    /// `inline-flex`, `inline-grid`, `inline-table`).
    pub atomic_inline: bool,
    /// Own computed `display` is a table row or row group.
    pub table_row_or_group: bool,
    /// The box kind of the own computed (blockified) `display`.
    pub box_kind: BoxKind,
    /// Own computed `z-index` (`None`: `auto`).
    pub z_index: Option<i32>,
    /// A `transform` other than `none`.
    pub transformed: bool,
    /// `opacity` below 1.
    pub translucent: bool,
    /// `isolation: isolate`.
    pub isolated: bool,
    /// The element is the containing block of its `position: absolute`
    /// descendants: positioned, or [`Self::contains_fixed`], or
    /// `will-change: position` (as Blitz lays them out:
    /// `stylo_taffy::convert::containing_block_claims`).
    pub contains_absolute: bool,
    /// The element is the containing block of its `position: fixed` (and
    /// absolute) descendants without being positioned: a transform,
    /// perspective, filter, backdrop filter, `contain: layout | paint`, a
    /// size container, or `will-change` of those. A non-atomic inline box
    /// only through a filter or `will-change`.
    pub contains_fixed: bool,
    /// Own computed `user-select`.
    pub user_select: UserSelect,
}

/// The kind of box an element's computed `display` generates, after
/// Stylo's blockification of flex/grid items, floats and absolutely
/// positioned boxes (what `innerText` breaks lines at).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum BoxKind {
    /// `display: none`.
    None,
    /// `display: contents`: no box of its own.
    Contents,
    /// An inline-level box (`inline`, `inline-block`, `inline-flex`,
    /// `inline-table`, ...).
    #[default]
    Inline,
    /// A block-level box (`block`, `flow-root`, `flex`, `grid`,
    /// `list-item`, `table`) or `table-caption`.
    Block,
    TableCell,
    TableRow,
    /// A table row group (`table-row-group`, `-header-group`, `-footer-group`).
    TableRowGroup,
    /// `table-column` / `table-column-group`.
    TableColumn,
}

/// Computed `position`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Position {
    #[default]
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

impl Position {
    /// Anything but `static`.
    pub fn is_positioned(self) -> bool {
        self != Position::Static
    }

    /// The computed-value keyword.
    pub fn keyword(self) -> &'static str {
        match self {
            Position::Static => "static",
            Position::Relative => "relative",
            Position::Absolute => "absolute",
            Position::Fixed => "fixed",
            Position::Sticky => "sticky",
        }
    }
}

/// Computed `user-select`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum UserSelect {
    #[default]
    Auto,
    Text,
    None,
    Contain,
    All,
}

/// What computed `white-space-collapse` does to rendered text.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum WhiteSpace {
    /// Spaces and newlines collapse.
    #[default]
    Collapse,
    /// `pre-line`: spaces collapse, newlines stay.
    PreserveBreaks,
    /// `pre`, `pre-wrap`, `break-spaces`.
    Preserve,
}

impl ComputedStyle {
    /// StyleManager.zig:1487-1491.
    pub fn is_hidden(&self, opts: CheckVisibilityOptions) -> bool {
        self.in_display_none
            || (opts.check_visibility && self.visibility_hidden)
            || (opts.check_opacity && self.in_opacity_zero)
    }
}

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

/// Where a sheet's text comes from.
#[derive(Clone, Debug)]
pub enum SheetSource {
    /// A `<style>` element: its text content is re-read whenever the DOM
    /// changes (upstream reads it at every rebuild, StyleManager.zig:133-136).
    StyleElement,
    /// Text supplied by the loader (`<link rel=stylesheet>`, CSSOM edits).
    Text(String),
    EditedStyleElement { text: String, generation: u32 },
}

struct Sheet {
    owner: NodeId,
    source: SheetSource,
    /// Bumped whenever `source` is set (a loader or CSSOM text, or the
    /// `<style>` element's sheet read again).
    revision: u64,
    /// `CSSStyleSheet.disabled`: the sheet applies nothing (its text is empty
    /// to the renderer). Kept when the sheet is read again (a `<style>`'s
    /// registration can come after a script disabled its sheet) or edited.
    disabled: bool,
    /// pyro: the owner's style block generation (`Dom::style_sheet_generation`) the flag was set
    /// at: it is that sheet object's, so an updated `<style>` block (a new sheet object) is enabled
    /// at once, without waiting for anything to clear it ([`StyleEngine::is_off`]).
    disabled_at: u32,
}

impl Sheet {
    fn supplied_text(&self, dom: &Dom) -> Option<&str> {
        match &self.source {
            SheetSource::Text(text) => Some(text),
            SheetSource::EditedStyleElement { text, generation } if *generation == dom.style_sheet_generation(self.owner) => Some(text),
            _ => None,
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
struct Stamp {
    version: u64,
    generation: u64,
    focused: u32,
    hovered: u32,
}

/// The style engine of one document (upstream: one StyleManager per frame).
pub struct StyleEngine {
    doc: NodeId,
    viewport: Viewport,
    media_device: std::cell::RefCell<Option<style::device::Device>>,
    page_color_scheme: std::cell::Cell<style::values::specified::color::ColorSchemeFlags>,
    color_scheme_dom_version: std::cell::Cell<Option<u64>>,
    sheets: Vec<Sheet>,
    /// pyro: the URL of the response each `<link>`'s sheet text came from (after redirects):
    /// its URLs resolve against it, in the renderer too ([`StyleEngine::sheet_url`]).
    sheet_urls: rustc_hash::FxHashMap<NodeId, String>,
    popover_open: FxHashSet<NodeId>,
    generation: u64,
    /// Generation bumps by [`StyleEngine::invalidate`] (anything but a sheet
    /// being added, filled or removed).
    invalidations: u64,
    /// `computed()` answers, for the observation stamp in `memo_at`.
    memo: RefCell<StyleMemo>,
    memo_at: Cell<Option<ObservationStamp>>,
    /// The layout engine, which computed styles come from, and the
    /// observation stamp its styles were last synced at.
    external: RefCell<Option<Engine>>,
    /// Set while the engine syncs (it reads the sheets here, not styles).
    external_syncing: Cell<bool>,
    /// Whether a style rule of the engine's sheets depends on `:active`, as
    /// of its last sync (true until one tells otherwise).
    active_styled: Cell<bool>,
    /// The rules declaring properties the engine's Stylo does not parse
    /// ([`crate::gecko_only`]), for an observation stamp.
    /// for the [`StyleEngine::author_sheets_key`] they were parsed at.
    gecko_rules: RefCell<Option<(AuthorSheetsKey, Rc<Vec<crate::gecko_only::Rule>>)>>,
    /// Cached result of [`StyleEngine::any_author_sheet_has_layout_resource`].
    layout_resources_cache: RefCell<Option<(AuthorSheetsKey, bool)>>,
    /// The animation and transition rules of the sheets ([`crate::timing`]),
    /// for the [`StyleEngine::author_sheets_key`] (and the unregistered
    /// `<style>` elements, with their text revisions) they were read at.
    timing_rules: RefCell<Option<(AuthorSheetsKey, Vec<(NodeId, u64)>, Rc<crate::timing::TimingRules>)>>,
    timing_sheet_cache: RefCell<
        Option<(
            Viewport,
            rustc_hash::FxHashMap<(NodeId, u64), Rc<crate::timing::ParsedSheetRules>>,
            rustc_hash::FxHashMap<(NodeId, NodeId, u64), Rc<crate::timing::ParsedSheetRules>>,
        )>,
    >,
    /// [`StyleEngine::unregistered_style_elements`] as of a DOM version and sheet generation.
    unregistered: RefCell<Option<(u64, (u64, usize), Vec<NodeId>)>>,
    /// Sheet revisions handed out so far.
    revisions: u64,
    /// Called before the layout engine computes styles anew (CSS rule
    /// usage tracking, `CSS.startRuleUsageTracking`), with the stamp it last
    /// ran for.
    recalc_hook: RefCell<Option<RecalcHook>>,
    recalc_hooked_at: Cell<Option<ObservationStamp>>,
    /// [`Self::set_track_style_changes`].
    track_style_changes: Cell<bool>,
    /// The page's animated values ([`Self::set_animation_source`]), the
    /// stamp of those the engine's styles have, and of those its layout has
    /// (a style-only sync restyles without laying out).
    animation_source: RefCell<Option<crate::animation::SharedAnimationSource>>,
    /// A style `stylo_style` answers for one element instead of the engine's while
    /// `getComputedStyle` serializes a transition's value ([`Self::with_style_override`]).
    style_override: RefCell<Option<(NodeId, style::servo_arc::Arc<style::properties::ComputedValues>)>>,
    animation_synced: Cell<Option<u64>>,
    animation_laid_out: Cell<Option<u64>>,
    /// Debug builds: the last [`StyleEngine::author_sheets_key`] and a hash
    /// of the sheet texts it stood for, to check the key moves whenever the
    /// texts do.
    #[cfg(debug_assertions)]
    checked_key: RefCell<Option<(AuthorSheetsKey, u64)>>,
    /// The constructed sheets each document or shadow root adopts
    /// (`adoptedStyleSheets`), by sheet id, in order; empty unless a
    /// script adopted one.
    adopted: std::collections::BTreeMap<NodeId, Vec<u64>>,
    /// The text of each adopted constructed sheet.
    constructed: rustc_hash::FxHashMap<u64, Rc<str>>,
    /// The `@font-face` rules of the faces scripts added to `document.fonts` (CSS Font Loading),
    /// applied as a sheet the document adopts ahead of its own adopted sheets.
    script_fonts: Option<Rc<str>>,
    /// Bumped whenever `adopted`, `constructed`, or `script_fonts` changes.
    adopted_version: u64,
    /// The document's `CSS.registerProperty()` registrations, in order.
    registered_properties: Vec<RegisteredProperty>,
}

/// One `CSS.registerProperty()` registration (validated by
/// [`crate::stylo::validate_property_registration`]).
#[derive(Clone, Debug)]
pub struct RegisteredProperty {
    pub name: String,
    pub syntax: String,
    pub inherits: bool,
    pub initial_value: Option<String>,
}

/// [`StyleEngine::author_sheets_key`]: equal keys, equal author sheet texts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorSheetsKey {
    /// The sheet generation: sheets added, removed or given text, viewport
    /// and other invalidations.
    generation: u64,
    /// [`Dom::style_text_revision`]: a `<style>`'s child text changed.
    text_revision: u64,
    /// Which sheets (in cascade order) have a connected owner: bits 0-63,
    /// then the rest 64 per word (empty for at most 64 sheets).
    connected: u64,
    connected_rest: Vec<u64>,
}

/// [`StyleEngine::set_recalc_hook`].
pub type RecalcHook = Rc<dyn Fn(&Dom, &StyleEngine)>;

/// [`StyleEngine::observation_stamp`]: DOM version, sheet generation,
/// focused and hovered elements.
type ObservationStamp = (u64, u64, u32, u32);

/// The layout engine and the stamp its styles were last synced at.
type Engine = (Rc<dyn crate::geometry::GeometrySource>, Option<ObservationStamp>);

impl StyleEngine {
    pub fn new(doc: NodeId) -> Self {
        Self::with_viewport(doc, Viewport::default())
    }

    pub fn with_viewport(doc: NodeId, viewport: Viewport) -> Self {
        StyleEngine {
            doc,
            viewport,
            media_device: Default::default(),
            page_color_scheme: std::cell::Cell::new(style::values::specified::color::ColorSchemeFlags::empty()),
            color_scheme_dom_version: std::cell::Cell::new(None),
            sheets: Vec::new(),
            popover_open: FxHashSet::default(),
            sheet_urls: rustc_hash::FxHashMap::default(),
            generation: 0,
            invalidations: 0,
            memo: RefCell::default(),
            memo_at: Cell::new(None),
            external: RefCell::new(None),
            external_syncing: Cell::new(false),
            active_styled: Cell::new(true),
            gecko_rules: RefCell::new(None),
            layout_resources_cache: RefCell::new(None),
            timing_rules: RefCell::new(None),
            timing_sheet_cache: RefCell::new(None),
            unregistered: RefCell::new(None),
            revisions: 0,
            track_style_changes: Cell::new(false),
            animation_source: RefCell::new(None),
            style_override: RefCell::new(None),
            animation_synced: Cell::new(None),
            animation_laid_out: Cell::new(None),
            #[cfg(debug_assertions)]
            checked_key: RefCell::new(None),
            registered_properties: Vec::new(),
            adopted: Default::default(),
            constructed: Default::default(),
            script_fonts: None,
            adopted_version: 0,
            recalc_hook: RefCell::new(None),
            recalc_hooked_at: Cell::new(None),
        }
    }

    /// Calls `hook` before each style recalculation of the layout engine
    /// (a style or layout query after the document changed); `None`: no more.
    pub fn set_recalc_hook(&self, hook: Option<RecalcHook>) {
        *self.recalc_hook.borrow_mut() = hook;
        self.recalc_hooked_at.set(None);
    }

    pub fn has_recalc_hook(&self) -> bool {
        self.recalc_hook.borrow().is_some()
    }

    /// Runs the recalc hook, once per observation stamp.
    pub(crate) fn before_recalc(&self, dom: &Dom) {
        let Some(hook) = self.recalc_hook.borrow().clone() else { return };
        let stamp = self.observation_stamp(dom);
        if self.recalc_hooked_at.replace(Some(stamp)) != Some(stamp) {
            hook(dom, self);
        }
    }

    /// The computed style of `el`, from the layout engine; `None` for stale
    /// ids, non-elements, elements of other documents and without an engine.
    pub fn stylo_style(
        &self,
        dom: &Dom,
        el: NodeId,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        self.owns(dom, el)?;
        let style = self.external_style(dom, el)?;
        // A visited link and its contents report their unvisited colours, as Chromium (the
        // engine paints the visited ones; stylo `ComputedValues::pyro_unvisited_view`).
        Some(match style.pyro_unvisited_view() {
            Some(view) => style::servo_arc::Arc::new(view),
            None => style,
        })
    }

    /// Zero-allocation check for whether `el`'s own box paints a background color/image
    /// or visible border (used by `perf/shift.rs` instead of serializing 6+ CSS properties).
    pub fn paints_own_box(&self, dom: &Dom, el: NodeId) -> Option<bool> {
        let s = self.stylo_style(dom, el)?;
        let color = s.slow_clone_color();
        let bg = s.get_background();
        if bg.background_color.resolve_to_absolute(&color).alpha > 0.0 {
            return Some(true);
        }
        if bg.background_image.0.iter().any(|img| !matches!(img, style::values::computed::Image::None)) {
            return Some(true);
        }
        let b = s.get_border();
        let vis = |st: style::values::computed::BorderStyle, w: f32, c: &style::values::computed::Color| {
            !matches!(st, style::values::computed::BorderStyle::None | style::values::computed::BorderStyle::Hidden)
                && w > 0.0
                && c.resolve_to_absolute(&color).alpha > 0.0
        };
        Some(
            vis(b.border_top_style, b.border_top_width.0.to_f32_px(), &b.border_top_color)
                || vis(b.border_right_style, b.border_right_width.0.to_f32_px(), &b.border_right_color)
                || vis(b.border_bottom_style, b.border_bottom_width.0.to_f32_px(), &b.border_bottom_color)
                || vis(b.border_left_style, b.border_left_width.0.to_f32_px(), &b.border_left_color),
        )
    }

    /// Zero-allocation check for `direction: rtl` on `el`.
    pub fn is_rtl(&self, dom: &Dom, el: NodeId) -> Option<bool> {
        self.owns(dom, el)?;
        let s = self.external_style(dom, el)?;
        Some(s.get_inherited_box().direction == style::computed_values::direction::T::Rtl)
    }

    pub fn registered_value_components(&self, dom: &Dom, el: NodeId, name: &str) -> Option<Vec<(&'static str, String)>> {
        use style::properties::PropertyId;
        use style::properties_and_values::value::ComputedValueComponent as C;
        use style::values::resolved::{Context, ToResolvedValue};
        use style_traits::ToCss;

        let name = style::Atom::from(style::custom_properties::parse_name(name).ok()?);
        let style = self.stylo_style(dom, el)?;
        let properties = style.custom_properties();
        let value = properties.inherited.get(&name).or_else(|| properties.non_inherited.get(&name))?;
        let context = Context { style: &style, for_property: PropertyId::Custom(name), current_longhand: None };
        Some(value.components()?.iter().map(|component| {
            let kind = match component {
                C::CustomIdent(_) => "keyword",
                C::Image(_) => "image",
                C::TransformFunction(_) => "transform-function",
                C::TransformList(_) => "transform",
                C::Url(_) | C::Color(_) | C::String(_) => "plain",
                C::Length(_) | C::LengthPercentage(_) | C::Number(_) | C::Integer(_) | C::Percentage(_) |
                C::Angle(_) | C::Time(_) | C::Resolution(_) => "numeric",
            };
            (kind, component.clone().to_resolved_value(&context).to_css_string())
        }).collect())
    }

    pub fn computed_custom_names(&self, dom: &Dom, el: NodeId, pseudo: &crate::stylo::PseudoArg) -> Vec<String> {
        use crate::stylo::PseudoArg;
        let computed = match pseudo {
            PseudoArg::Element => self.stylo_style(dom, el),
            PseudoArg::Pseudo(pseudo) => self.stylo_pseudo_style(dom, el, pseudo, false),
            PseudoArg::NestedPseudo(outer, inner) => self.stylo_nested_pseudo_style(dom, el, outer, inner, false),
            PseudoArg::Invalid => None,
        };
        let Some(computed) = computed else { return Vec::new() };
        let properties = computed.custom_properties();
        let mut names: Vec<_> = properties.inherited.iter().chain(properties.non_inherited.iter())
            .filter(|(_, value)| value.is_some()).map(|(name, _)| format!("--{name}")).collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    /// Whether the layout engine records the elements whose computed style a
    /// restyle replaces, for [`Self::take_style_changes`] (told to the engine
    /// before every sync).
    pub fn set_track_style_changes(&self, on: bool) {
        self.track_style_changes.set(on);
    }

    pub fn track_style_changes(&self) -> bool {
        self.track_style_changes.get()
    }

    /// Makes `source` (the page's animations) what the layout engine samples
    /// into its cascade at each sync; `None`: nothing is animated.
    pub fn set_animation_source(&self, source: Option<crate::animation::SharedAnimationSource>) {
        *self.animation_source.borrow_mut() = source;
        self.animation_synced.set(None);
        self.animation_laid_out.set(None);
    }

    pub fn has_animation_source(&self) -> bool {
        self.animation_source.try_borrow().is_ok_and(|s| s.is_some())
    }

    /// The animated values' stamp now (`None`: no animation source).
    pub fn animation_stamp(&self) -> Option<u64> {
        let source = self.animation_source.try_borrow().ok()?;
        Some(source.as_ref()?.stamp())
    }

    /// The geometry/layout-affecting animated values' stamp now (`None`: no
    /// animation source). Paint-only animations (e.g. `opacity`, colors) keep
    /// this stamp constant while they tick so layout syncs are not repeated
    /// every frame.
    pub fn animation_layout_stamp(&self) -> Option<u64> {
        let source = self.animation_source.try_borrow().ok()?;
        Some(source.as_ref()?.layout_stamp())
    }

    /// Whether the animated values changed since the engine's styles last
    /// sampled them ([`Self::take_animation_frame`]): it must sync again
    /// although the document did not change.
    pub fn animations_changed(&self) -> bool {
        self.animation_stamp().is_some_and(|stamp| Some(stamp) != self.animation_synced.get())
    }

    /// [`Self::animations_changed`] for the engine's layout, which a
    /// style-only sync leaves behind. Ignores paint-only ticks (e.g. `opacity`)
    /// that cannot affect layout, bounding boxes, or hit-testing.
    pub fn animations_changed_for_layout(&self) -> bool {
        self.animation_layout_stamp().is_some_and(|stamp| Some(stamp) != self.animation_laid_out.get())
    }

    /// The engine laid the document out with the animated values now.
    pub fn animations_laid_out(&self) {
        self.animation_synced.set(self.animation_stamp());
        self.animation_laid_out.set(self.animation_layout_stamp());
    }

    fn to_stylo_pseudo(p: PseudoElement) -> style::selector_parser::PseudoElement {
        match p {
            PseudoElement::Before => style::selector_parser::PseudoElement::Before,
            PseudoElement::After => style::selector_parser::PseudoElement::After,
            PseudoElement::Marker => style::selector_parser::PseudoElement::Marker,
            PseudoElement::PickerSelect => style::selector_parser::PseudoElement::PickerSelect,
            PseudoElement::Backdrop => style::selector_parser::PseudoElement::Backdrop,
            PseudoElement::FirstLetter => style::selector_parser::PseudoElement::FirstLetter,
            PseudoElement::FirstLine => style::selector_parser::PseudoElement::FirstLine,
        }
    }

    /// A read-only cascade for CSSOM consumers of font units on a transitioning target.
    pub fn sampled_font_style(
        &self, dom: &Dom, el: NodeId, pseudo: Option<PseudoElement>, property: &str,
        size: Option<&style::properties::ComputedValues>, line_height: Option<&style::properties::ComputedValues>,
        root_size: Option<&style::properties::ComputedValues>,
    ) -> Option<crate::timing::StyleSnapshot> {
        let base = match pseudo {
            Some(p) => self.pseudo_style(dom, el, p, true)?,
            None => self.stylo_style(dom, el)?,
        };
        let sampled = self.resampled_font_style(dom, el, pseudo, size, line_height, root_size)?;
        // An unrelated property must keep its normal used-value path (e.g. a flex
        // item's used width). Apply the transient style only for a changed value.
        (crate::stylo::serialize(&base, property)? != crate::stylo::serialize(&sampled, property)?).then_some(sampled)
    }

    /// Read-only cascade for standard properties that depend on transitioning custom properties
    /// (on `el` or its flat-tree ancestors) and/or transitioning font-relative metrics.
    pub fn sampled_transition_style(
        &self,
        dom: &Dom,
        el: NodeId,
        pseudo: Option<PseudoElement>,
        property: &str,
        custom_chain: &[(NodeId, Option<PseudoElement>, Vec<(String, String, bool)>)],
        size: Option<&style::properties::ComputedValues>,
        line_height: Option<&style::properties::ComputedValues>,
        root_size: Option<&style::properties::ComputedValues>,
    ) -> Option<crate::timing::StyleSnapshot> {
        let base = match pseudo {
            Some(p) => self.pseudo_style(dom, el, p, true)?,
            None => self.stylo_style(dom, el)?,
        };
        let stylo_pseudo = pseudo.map(Self::to_stylo_pseudo);
        let chain: Vec<(u64, Option<style::selector_parser::PseudoElement>, Vec<(String, String, bool)>)> = custom_chain
            .iter()
            .map(|(nid, p, vars)| (crate::snapshot::render_key(*nid), p.map(Self::to_stylo_pseudo), vars.clone()))
            .collect();
        let sampled = self.external.borrow().as_ref()?.0.sampled_transition_style(
            crate::snapshot::render_key(el),
            stylo_pseudo.as_ref(),
            &chain,
            size,
            line_height,
            root_size,
        )?;
        (crate::stylo::serialize(&base, property)? != crate::stylo::serialize(&sampled, property)?).then_some(sampled)
    }

    /// Cascades `effects` at the transitions origin on top of `base` (without mutating cached
    /// document styles).
    pub fn cascade_transition_effects(
        &self,
        el: NodeId,
        pseudo: Option<PseudoElement>,
        base: &style::properties::ComputedValues,
        effects: &[crate::animation::Effect],
    ) -> Option<crate::timing::StyleSnapshot> {
        let stylo_pseudo = pseudo.map(Self::to_stylo_pseudo);
        self.external.borrow().as_ref()?.0.cascade_transition_effects(
            crate::snapshot::render_key(el),
            stylo_pseudo.as_ref(),
            base,
            effects,
        )
    }

    /// Re-cascades `el`'s current style with overridden `font-size` / `line-height` / root
    /// `font-size` when `el` uses font-relative units.
    pub fn resampled_font_style(
        &self, dom: &Dom, el: NodeId, pseudo: Option<PseudoElement>,
        size: Option<&style::properties::ComputedValues>, line_height: Option<&style::properties::ComputedValues>,
        root_size: Option<&style::properties::ComputedValues>,
    ) -> Option<crate::timing::StyleSnapshot> {
        let base = match pseudo {
            Some(p) => self.pseudo_style(dom, el, p, true)?,
            None => self.stylo_style(dom, el)?,
        };
        if !base.flags.contains(style::computed_value_flags::ComputedValueFlags::USES_FONT_OR_WM_RELATIVE_UNITS) {
            return None;
        }
        let pseudo = pseudo.map(Self::to_stylo_pseudo);
        self.external.borrow().as_ref()?.0.sampled_font_style(
            crate::snapshot::render_key(el), pseudo.as_ref(), size, line_height, root_size,
        )
    }

    /// The value a running CSS transition of `longhand` gives `el` now
    /// ([`crate::animation::AnimationSource::transition_value`]).
    pub fn transition_value(&self, el: NodeId, longhand: &str) -> Option<crate::animation::TransitionValue> {
        let source = self.animation_source.try_borrow().ok()?.clone()?;
        source.transition_value(el, longhand)
    }

    /// [`Self::transition_value`] of `el`'s `::before`/`::after`.
    pub fn pseudo_transition_value(
        &self,
        el: NodeId,
        pseudo: PseudoElement,
        longhand: &str,
    ) -> Option<crate::animation::TransitionValue> {
        let source = self.animation_source.try_borrow().ok()?.clone()?;
        source.pseudo_transition_value(el, pseudo, longhand)
    }

    /// Runs `f` with `style` standing for `el`'s computed style (`stylo_style`); `None` while
    /// another override runs.
    pub fn with_style_override<R>(
        &self,
        el: NodeId,
        style: style::servo_arc::Arc<style::properties::ComputedValues>,
        f: impl FnOnce() -> R,
    ) -> Option<R> {
        if self.style_override.borrow().is_some() {
            return None;
        }
        *self.style_override.borrow_mut() = Some((el, style));
        let out = f();
        *self.style_override.borrow_mut() = None;
        Some(out)
    }

    /// Whether a style override runs ([`Self::with_style_override`]).
    pub fn style_overridden(&self) -> bool {
        self.style_override.borrow().is_some()
    }

    /// A script scroll or view progress timeline's state as of the layout engine's last sync (no sync
    /// now: the animated values of a sync read it): scroll offset, start and end offsets.
    pub fn timeline_state(
        &self,
        source: Option<NodeId>,
        subject: Option<NodeId>,
        pseudo: u8,
        axis: u8,
        inset: [(u8, f64); 2],
    ) -> Option<(f64, f64, f64, f64)> {
        let external = self.external.borrow();
        let (engine, _) = external.as_ref()?;
        let key = crate::snapshot::render_key;
        engine.timeline_state(source.map(key), subject.map(key), pseudo, axis, inset).map(|(o, s, e, _, _, _, m)| (o, s, e, m))
    }

    pub fn named_timeline(
        &self,
        target: NodeId,
        pseudo: u8,
        name: &str,
    ) -> Option<(u64, u8, bool, String, String)> {
        let external = self.external.borrow();
        let (engine, _) = external.as_ref()?;
        engine.named_timeline(crate::snapshot::render_key(target), pseudo, name)
    }

    /// The animated values for a sync of the layout engine, now; `None`
    /// without an animation source.
    pub fn take_animation_frame(&self) -> Option<crate::animation::AnimationFrame> {
        let source = self.animation_source.try_borrow().ok()?.clone()?;
        let stamp = source.stamp();
        let frame = source.frame();
        // The engine's styles now carry other animated values than the memoized `computed()`
        // answers were derived from (the stamp they are keyed by is the document's: a sampled
        // `display` stayed `none` for `getComputedStyle` after its first sample).
        if self.animation_synced.replace(Some(stamp)) != Some(stamp) {
            self.memo_at.set(None);
        }
        Some(frame)
    }

    /// The elements of this document whose computed style the engine
    /// replaced since the last call (while tracked), with the style before
    /// and after: a transition's before-change and after-change styles.
    /// Elements gone from `dom` are left out.
    /// pyro: the elements whose `::scroll-marker-group` scrolled to keep its active marker in view
    /// since the last call ([`crate::geometry::GeometrySource::take_scroll_group_moves`]).
    pub fn take_scroll_group_moves(&self, dom: &Dom) -> Vec<NodeId> {
        let external = self.external.borrow();
        let Some((source, _)) = &*external else { return Vec::new() };
        source
            .take_scroll_group_moves()
            .into_iter()
            .filter_map(|key| crate::geometry::node_of(dom, key))
            .filter(|&el| self.owns(dom, el).is_some())
            .collect()
    }

    /// pyro: the used px of `el`'s `anchor()`/`anchor-size()` values as of the last sync
    /// ([`crate::geometry::GeometrySource::anchor_used`]).
    pub fn anchor_used(&self, el: NodeId) -> Option<[Option<f32>; 10]> {
        let external = self.external.borrow();
        external.as_ref()?.0.anchor_used(crate::snapshot::render_key(el))
    }

    pub fn rendered_try_style(&self, el: NodeId) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        let external = self.external.borrow();
        external.as_ref()?.0.rendered_try_style(crate::snapshot::render_key(el))
    }

    pub fn position_try_nodes(&self, dom: &Dom) -> Vec<NodeId> {
        let external = self.external.borrow();
        let Some((source, _)) = &*external else { return Vec::new() };
        source
            .position_try_keys()
            .into_iter()
            .filter_map(|key| {
                let el = crate::geometry::node_of(dom, key)?;
                self.owns(dom, el)?;
                Some(el)
            })
            .collect()
    }

    /// pyro: the elements of this document whose used `anchor()`/`anchor-size()` px changed since
    /// the last call, with their px then and now
    /// ([`crate::geometry::GeometrySource::take_anchor_evals`]). Elements gone from `dom` are left
    /// out.
    pub fn take_anchor_evals(&self, dom: &Dom) -> Vec<(NodeId, [Option<f32>; 10], [Option<f32>; 10])> {
        let external = self.external.borrow();
        let Some((source, _)) = &*external else { return Vec::new() };
        source
            .take_anchor_evals()
            .into_iter()
            .filter_map(|(key, before, after)| {
                let el = crate::geometry::node_of(dom, key)?;
                self.owns(dom, el)?;
                Some((el, before, after))
            })
            .collect()
    }

    pub fn take_style_changes(
        &self,
        dom: &Dom,
    ) -> Vec<(NodeId, Option<PseudoElement>, crate::timing::StyleSnapshot, crate::timing::StyleSnapshot)> {
        let external = self.external.borrow();
        let Some((source, _)) = &*external else { return Vec::new() };
        source
            .take_style_changes()
            .into_iter()
            .filter_map(|(key, pseudo, before, after)| {
                let el = crate::geometry::node_of(dom, key)?;
                self.owns(dom, el)?;
                let pseudo = match pseudo {
                    1 => Some(PseudoElement::Before),
                    2 => Some(PseudoElement::After),
                    3 => Some(PseudoElement::Marker),
                    4 => Some(PseudoElement::PickerSelect),
                    _ => None,
                };
                Some((el, pseudo, before, after))
            })
            .collect()
    }

    /// Records a `CSS.registerProperty()` registration; `false` (and nothing
    /// changes) when the name is registered already.
    pub fn register_property(&mut self, property: RegisteredProperty) -> bool {
        if self.registered_property(&property.name).is_some() {
            return false;
        }
        self.registered_properties.push(property);
        self.invalidate();
        true
    }

    /// The document's `CSS.registerProperty()` registrations, in order.
    pub fn registered_properties(&self) -> &[RegisteredProperty] {
        &self.registered_properties
    }

    /// The registration of custom property `name`, if script made one.
    pub fn registered_property(&self, name: &str) -> Option<&RegisteredProperty> {
        self.registered_properties.iter().find(|p| p.name == name)
    }

    /// The layout engine's style of `el`'s pseudo-element `pseudo` (see
    /// [`crate::geometry::GeometrySource::element_pseudo_style`]).
    pub fn stylo_pseudo_style(
        &self,
        dom: &Dom,
        el: NodeId,
        pseudo: &style::selector_parser::PseudoElement,
        generated_only: bool,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        self.owns(dom, el)?;
        self.engine_styled(dom)?;
        let external = self.external.borrow();
        let style = external.as_ref()?.0.element_pseudo_style(crate::snapshot::render_key(el), pseudo, generated_only)?;
        // The pseudo-element of a visited link (`a:visited::selection`) reports its unvisited
        // colours, as the element itself does (`stylo_style`; WPT css-pseudo highlight-cascade
        // `highlight-pseudos-visited-computed-001`).
        Some(match style.pyro_unvisited_view() {
            Some(view) => style::servo_arc::Arc::new(view),
            None => style,
        })
    }

    /// The layout engine's style of `el`'s nested pseudo-element `outer::inner`
    /// (e.g. `::before::marker`), resolved via `outer`'s pseudo render key.
    pub fn stylo_nested_pseudo_style(
        &self,
        dom: &Dom,
        el: NodeId,
        outer: &style::selector_parser::PseudoElement,
        inner: &style::selector_parser::PseudoElement,
        generated_only: bool,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        self.owns(dom, el)?;
        self.engine_styled(dom)?;
        let key = match outer {
            style::selector_parser::PseudoElement::Before => crate::snapshot::pseudo_render_key(el, 1),
            style::selector_parser::PseudoElement::After => crate::snapshot::pseudo_render_key(el, 2),
            _ => return None,
        };
        let external = self.external.borrow();
        let style = external.as_ref()?.0.element_pseudo_style(key, inner, generated_only)?;
        Some(match style.pyro_unvisited_view() {
            Some(view) => style::servo_arc::Arc::new(view),
            None => style,
        })
    }

    /// Byte length of `el`'s first laid-out inline line, if it has inline layout.
    pub fn first_line_text_len(&self, dom: &Dom, el: NodeId) -> Option<usize> {
        self.owns(dom, el)?;
        let external = self.external.borrow();
        external.as_ref()?.0.first_line_text_len(crate::snapshot::render_key(el))
    }

    fn text_transform_from_computed(style: &style::properties::ComputedValues) -> TextTransform {
        let tt = style.get_inherited_text().text_transform;
        if tt.is_empty() {
            TextTransform::None
        } else {
            use style::values::specified::text::TextTransformCase as StyloCase;
            let case = match tt.case() {
                StyloCase::None => TextTransformCase::None,
                StyloCase::Capitalize => TextTransformCase::Capitalize,
                StyloCase::Uppercase => TextTransformCase::Uppercase,
                StyloCase::Lowercase => TextTransformCase::Lowercase,
                StyloCase::MathAuto => TextTransformCase::MathAuto,
            };
            TextTransform {
                inherit: false,
                case,
                full_width: tt.contains(style::values::computed::TextTransform::FULL_WIDTH),
                full_size_kana: tt.contains(style::values::computed::TextTransform::FULL_SIZE_KANA),
            }
        }
    }

    /// `text-transform` declared on `el`'s `::first-line` or `::first-letter` pseudo-element.
    pub fn pseudo_text_transform(&self, dom: &Dom, el: NodeId, pseudo: PseudoElement) -> Option<TextTransform> {
        let stylo_pseudo = match pseudo {
            PseudoElement::FirstLetter => style::selector_parser::PseudoElement::FirstLetter,
            PseudoElement::FirstLine => style::selector_parser::PseudoElement::FirstLine,
            _ => return None,
        };
        let style = self.stylo_pseudo_style(dom, el, &stylo_pseudo, false)?;
        Some(Self::text_transform_from_computed(&style))
    }

    pub fn stylo_unforced_style(
        &self,
        dom: &Dom,
        el: NodeId,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        self.owns(dom, el)?;
        self.engine_styled(dom)?;
        let external = self.external.borrow();
        let style = external.as_ref()?.0.element_unforced_style(crate::snapshot::render_key(el))?;
        Some(match style.pyro_unvisited_view() {
            Some(view) => style::servo_arc::Arc::new(view),
            None => style,
        })
    }

    /// `false` when no element of the document has a generated `::before` /
    /// `::after` (styles brought up to `dom` first): then
    /// [`Self::stylo_pseudo_style`] with `generated_only` answers `None` for
    /// both of every element. One flag read on the layout engine.
    pub fn may_have_generated_before_after(&self, dom: &Dom) -> bool {
        if self.engine_styled(dom).is_none() {
            return false;
        }
        let external = self.external.borrow();
        external.as_ref().is_some_and(|(source, _)| source.may_have_generated_before_after())
    }

    /// Whether `el` currently has generated `::before` or `::after` pseudo-element styles.
    pub fn element_has_generated_before_after(&self, dom: &Dom, el: NodeId) -> bool {
        if self.owns(dom, el).is_none() || self.engine_styled(dom).is_none() {
            return false;
        }
        let external = self.external.borrow();
        external
            .as_ref()
            .is_some_and(|(source, _)| source.element_has_generated_before_after(crate::snapshot::render_key(el)))
    }

    /// The layout engine's style of `el` (its styles brought up to `dom`).
    fn external_style(
        &self,
        dom: &Dom,
        el: NodeId,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        if let Some((at, style)) = &*self.style_override.borrow() {
            if *at == el {
                return Some(style.clone());
            }
        }
        self.engine_styled(dom)?;
        let external = self.external.borrow();
        external.as_ref()?.0.element_style(crate::snapshot::render_key(el))
    }

    /// Whether `filter_el` or any descendant has a `:visited` style whose resolved
    /// `flood-color` or `lighting-color` differs from its unvisited value
    /// (Filter Effects: tainted filter primitives).
    pub fn svg_filter_visited_differs(&self, dom: &Dom, filter_el: NodeId) -> bool {
        if self.owns(dom, filter_el).is_some() && self.engine_styled(dom).is_some() {
            if let Some(res) = self
                .external
                .borrow()
                .as_ref()
                .and_then(|(source, _)| source.svg_filter_visited_differs(crate::snapshot::render_key(filter_el)))
            {
                return res;
            }
        }
        let mut stack = vec![filter_el];
        let mut steps = 0usize;
        while let Some(id) = stack.pop() {
            steps += 1;
            if steps > 4096 {
                break;
            }
            if let Some(cv) = self.external_style(dom, id) {
                if let Some(vs) = cv.visited_style() {
                    let unvisited_view = cv.pyro_unvisited_view();
                    let u_cv: &style::properties::ComputedValues = unvisited_view.as_ref().unwrap_or(&cv);
                    let u_fg = u_cv.slow_clone_color();
                    let v_fg = vs.slow_clone_color();
                    if u_cv.get_svg().flood_color.resolve_to_absolute(&u_fg)
                        != vs.get_svg().flood_color.resolve_to_absolute(&v_fg)
                        || u_cv.get_svg().lighting_color.resolve_to_absolute(&u_fg)
                            != vs.get_svg().lighting_color.resolve_to_absolute(&v_fg)
                    {
                        return true;
                    }
                }
            }
            if let Ok(children) = dom.children(id) {
                stack.extend(children);
            }
        }
        false
    }

    /// `el`'s starting style (`@starting-style`) from the layout engine (`None`: none applies).
    pub fn starting_style(
        &self,
        dom: &Dom,
        el: NodeId,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        self.owns(dom, el)?;
        self.engine_styled(dom)?;
        let external = self.external.borrow();
        external.as_ref()?.0.element_starting_style(crate::snapshot::render_key(el))
    }

    /// [`Self::starting_style`] of `el`'s `::before` / `::after` (`None` for any other pseudo-element).
    pub fn pseudo_starting_style(
        &self,
        dom: &Dom,
        el: NodeId,
        pseudo: PseudoElement,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        let which = match pseudo {
            PseudoElement::Before => 1,
            PseudoElement::After => 2,
            PseudoElement::Backdrop => 4,
            PseudoElement::PickerSelect => 5,
            PseudoElement::Marker
            | PseudoElement::FirstLetter
            | PseudoElement::FirstLine => return None,
        };
        self.owns(dom, el)?;
        self.engine_styled(dom)?;
        let external = self.external.borrow();
        external.as_ref()?.0.element_pseudo_starting_style(crate::snapshot::render_key(el), which)
    }

    /// Makes `source` (the document's layout engine) the source of computed
    /// styles; `None`: elements have none.
    pub fn set_style_engine(&self, source: Option<std::rc::Rc<dyn crate::geometry::GeometrySource>>) {
        *self.external.borrow_mut() = source.map(|s| (s, None));
        self.timing_rules.borrow_mut().take();
    }

    pub fn container_matches(&self, el: NodeId, condition: &str) -> bool {
        let ext = self.external.borrow();
        let Some((source, _)) = ext.as_ref() else { return false };
        source.container_matches(crate::snapshot::render_key(el), condition).unwrap_or(false)
    }

    /// The layout engine synced `dom` (styles and layout).
    pub fn engine_synced(&self, dom: &Dom) {
        // An engine that samples no animations is not asked again for them.
        if let Some(stamp) = self.animation_stamp() {
            self.animation_synced.set(Some(stamp));
        }
        let stamp = self.observation_stamp(dom);
        if let Some((source, at)) = self.external.borrow_mut().as_mut() {
            *at = Some(stamp);
            self.active_styled.set(source.styles_depend_on_active());
        }
    }

    /// Whether which element is `:active` can change a computed style: some
    /// sheet depends on it, or no layout engine answers for the sheets (see
    /// [`crate::Dom::set_activated`]). Sheets change only with the DOM
    /// version or the sheet generation, both in the observation stamp, so
    /// the engine syncs for a change before styles are read again.
    pub fn active_styled(&self) -> bool {
        match self.external.borrow().as_ref() {
            Some((source, _)) if source.active() => self.active_styled.get(),
            _ => true,
        }
    }

    /// Whether the layout engine's last sync answers for `dom` as it is now: a style or geometry
    /// query then syncs nothing.
    pub fn engine_current(&self, dom: &Dom) -> bool {
        if self.external_syncing.get() {
            return false;
        }
        let stamp = self.observation_stamp(dom);
        let external = self.external.borrow();
        external.as_ref().is_some_and(|(source, at)| *at == Some(stamp) && !source.stale() && !self.animations_changed())
    }

    /// The stamp of the layout engine's last sync (`None` before the first).
    pub fn engine_sync_stamp(&self) -> Option<(u64, u64, u32, u32)> {
        self.external.borrow().as_ref()?.1
    }

    /// [`Self::engine_displayed`] as of the engine's last sync, never syncing: `None` when the
    /// engine has not seen `el` (inserted since), or cannot tell.
    pub fn displayed_as_synced(&self, dom: &Dom, el: NodeId) -> Option<bool> {
        self.owns(dom, el)?;
        if self.external_syncing.get() {
            return None;
        }
        let external = self.external.borrow();
        let (source, at) = external.as_ref()?;
        at.as_ref()?;
        source.element_displayed(crate::snapshot::render_key(el))
    }

    /// Brings the layout engine's styles up to `dom` (layout is left to the
    /// next geometry query); the stamp they answer for, `None` when
    /// there are no computed styles (no engine, or it is inactive or syncing).
    pub fn engine_styled(&self, dom: &Dom) -> Option<(u64, u64, u32, u32)> {
        self.engine_styled_inner(dom, self.animations_changed())
    }

    /// [`Self::engine_styled`], ignoring paint-only animation ticks (e.g.
    /// `opacity` / `animate-pulse`) that cannot affect layout or `position: sticky`.
    pub fn engine_styled_for_layout(&self, dom: &Dom) -> Option<(u64, u64, u32, u32)> {
        self.engine_styled_inner(dom, self.animations_changed_for_layout())
    }

    fn engine_styled_inner(&self, dom: &Dom, animations_changed: bool) -> Option<(u64, u64, u32, u32)> {
        if self.external_syncing.get() {
            return None;
        }
        let stamp = self.observation_stamp(dom);
        let mut skip = false;
        let source = {
            let external = self.external.borrow();
            let (source, at) = external.as_ref()?;
            if *at == Some(stamp) && !source.stale() && !animations_changed {
                return Some(stamp);
            }
            if !source.active() {
                return None;
            }
            // pyro: only nodes outside the document changed (`Dom::only_detached_changes_since`):
            // their styles and boxes are not the engine's, nothing to sync.
            if let Some((v0, g0, f0, h0)) = *at {
                skip = v0 != stamp.0
                    && (g0, f0, h0) == (stamp.1, stamp.2, stamp.3)
                    && !source.stale()
                    && !animations_changed
                    && dom.only_detached_changes_since(v0);
            }
            source.clone()
        };
        if skip {
            if let Some((_, at)) = self.external.borrow_mut().as_mut() {
                *at = Some(stamp);
            }
            return Some(stamp);
        }
        self.before_recalc(dom);
        self.external_syncing.set(true);
        let started = std::time::Instant::now();
        source.sync_styles(dom, self);
        let elapsed_us = started.elapsed().as_micros() as u64;
        crate::layout::record_sync_style_micros(elapsed_us);
        self.external_syncing.set(false);
        self.engine_synced(dom);
        Some(stamp)
    }

    /// `getComputedStyle(el).getPropertyValue(name)` as Stylo serializes the
    /// computed value (layout-dependent values are the layout's business).
    pub fn stylo_value(&self, dom: &Dom, el: NodeId, name: &str) -> Option<String> {
        let style = self.stylo_style(dom, el)?;
        crate::stylo::serialize(&style, name)
    }

    /// The computed style of `el`'s `::before` / `::after` from the layout
    /// engine: `None` when it generates no box of a rendered element, unless
    /// `synthesize`, which then answers as `getComputedStyle(el, '::before')`
    /// does ([`Self::stylo_pseudo_style`]).
    pub fn pseudo_style(
        &self,
        dom: &Dom,
        el: NodeId,
        pseudo: PseudoElement,
        synthesize: bool,
    ) -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
        let pseudo = match pseudo {
            PseudoElement::Before => style::selector_parser::PseudoElement::Before,
            PseudoElement::After => style::selector_parser::PseudoElement::After,
            PseudoElement::Marker => style::selector_parser::PseudoElement::Marker,
            PseudoElement::PickerSelect => style::selector_parser::PseudoElement::PickerSelect,
            PseudoElement::Backdrop => style::selector_parser::PseudoElement::Backdrop,
            PseudoElement::FirstLetter => style::selector_parser::PseudoElement::FirstLetter,
            PseudoElement::FirstLine => style::selector_parser::PseudoElement::FirstLine,
        };
        self.stylo_pseudo_style(dom, el, &pseudo, !synthesize)
    }

    /// Playwright's `getCSSContent`: the text CSS `content` puts in
    /// `pseudo` (`None`: the element's own `content`, which counts only
    /// for its alternative text after `/`). `None` when there is none:
    /// `content: none | normal`, a `display: none` or `visibility: hidden`
    /// box, or content that is not all strings and `attr()` (counters,
    /// quotes and images give nothing, as Playwright's parser rejects
    /// them). A `::before` / `::after` that is not `display: inline` is
    /// padded with a space on each side.
    pub fn css_content(&self, dom: &Dom, el: NodeId, pseudo: Option<PseudoElement>) -> Option<String> {
        self.css_content_in(dom, el, pseudo, false)
    }

    /// [`Self::css_content`]; `chrome_alt`: the alternative text of a pseudo-element is padded
    /// with a space on each side whatever its `display`, as Chrome's accessible name has it
    /// (`::before { content: "" / "S" }` names a button "S label", also when the text has no
    /// space of its own), where Playwright's does not.
    pub fn css_content_in(&self, dom: &Dom, el: NodeId, pseudo: Option<PseudoElement>, chrome_alt: bool) -> Option<String> {
        use style::values::generics::counters::{Content, ContentItem};
        use style::values::specified::box_::Display as D;
        let style = match pseudo {
            Some(p) => self.pseudo_style(dom, el, p, false)?,
            None => self.stylo_style(dom, el)?,
        };
        let Content::Items(items) = &style.get_counters().content else {
            if pseudo == Some(PseudoElement::Marker)
                && matches!(style.get_counters().content, Content::Normal)
                && style.get_box().display != D::None
                && style.get_inherited_box().visibility == style::computed_values::visibility::T::Visible
                && self.stylo_style(dom, el).is_some_and(|s| s.get_box().display.is_list_item())
            {
                let text = self.external.borrow().as_ref()?.0.generated_marker_text(crate::snapshot::render_key(el))?;
                return Some(format!(" {text} "));
            }
            return None;
        };
        let b = style.get_box();
        if b.display == D::None || style.get_inherited_box().visibility == style::computed_values::visibility::T::Hidden
        {
            return None;
        }
        let (main, alt) = items.items.split_at(items.alt_start.min(items.items.len()));
        let chosen = if !alt.is_empty() {
            alt
        } else if pseudo.is_some() {
            main
        } else {
            return None;
        };
        let mut text = String::new();
        if !alt.is_empty() && alt.iter().any(|i| matches!(i, ContentItem::Counter(..) | ContentItem::Counters(..))) {
            // CSS Content 3 § 2.1: the alternative text may read counters, which the layout
            // engine's counter walk evaluated at the pseudo-element (the style holds the items).
            let before = match pseudo {
                Some(PseudoElement::Before) => true,
                Some(PseudoElement::After) => false,
                _ => return None,
            };
            let external = self.external.borrow();
            text = external.as_ref()?.0.generated_alt_text(crate::snapshot::render_key(el), before)?;
        } else {
            for item in chosen {
                match item {
                    ContentItem::String(s) => text.push_str(s),
                    _ => return None,
                }
            }
        }
        let padded = pseudo.is_some() && (b.display.without_ruby() != D::Inline || (chrome_alt && !alt.is_empty()));
        Some(if padded { format!(" {text} ") } else { text })
    }

    /// [`ComputedStyle`] from Stylo's computed values, memoized per style
    /// stamp.
    fn computed_stylo(&self, dom: &Dom, el: NodeId) -> Option<ComputedStyle> {
        let idx = self.owns(dom, el)?;
        // Answers hold for the engine's stamp only.
        let stamp = self.engine_styled(dom)?;
        if self.memo_at.replace(Some(stamp)) != Some(stamp) {
            self.memo.borrow_mut().reset();
        }
        if let Some(c) = self.memo.borrow().get(el) {
            return Some(c);
        }
        let external = self.external.borrow();
        let (source, _) = external.as_ref()?;
        let override_active = self.style_overridden();
        let fetch_style = |node: NodeId| -> Option<style::servo_arc::Arc<style::properties::ComputedValues>> {
            if override_active {
                self.stylo_style(dom, node)
            } else {
                source.element_style(crate::snapshot::render_key(node))
            }
        };
        let style = fetch_style(el)?;
        let parent = flat_tree_parent_element(dom, idx).map(|p| dom.id_of(p));
        let blocking = dom.topmost_blocking_for(self.doc);
        // Fast path: parent already memoized (or root element) — avoid Vec allocation.
        if let Some(p) = parent {
            let cached = self.memo.borrow().get(p);
            if let Some(above) = cached {
                return Some(self.derive_and_memoize(dom, el, idx, &style, parent, &above, blocking));
            }
        } else {
            let above = ComputedStyle::default();
            return Some(self.derive_and_memoize(dom, el, idx, &style, None, &above, blocking));
        }
        // The ancestors not memoized yet, nearest first, up to the first that is memoized or has
        // no computed style (its descendants derive from the default, as for the root). A loop,
        // not a call per level: a tree thousands of levels deep needs no stack for it.
        let mut chain = Vec::new();
        let mut above = ComputedStyle::default();
        let mut next = parent;
        while let Some(p) = next {
            if let Some(c) = self.memo.borrow().get(p) {
                above = c;
                break;
            }
            let Some(p_idx) = self.owns(dom, p) else { break };
            let Some(p_style) = fetch_style(p) else { break };
            next = flat_tree_parent_element(dom, p_idx).map(|pp| dom.id_of(pp));
            chain.push((p, p_idx, p_style, next));
        }
        for (p, p_idx, p_style, p_parent) in chain.into_iter().rev() {
            above = self.derive_and_memoize(dom, p, p_idx, &p_style, p_parent, &above, blocking);
        }
        Some(self.derive_and_memoize(dom, el, idx, &style, parent, &above, blocking))
    }

    /// `computed_stylo` for one element whose parent's computed style is `above`: derives it,
    /// applies the menu-list and modal-dialog rules and memoizes it.
    #[allow(clippy::too_many_arguments)]
    fn derive_and_memoize(
        &self,
        dom: &Dom,
        el: NodeId,
        idx: u32,
        style: &style::servo_arc::Arc<style::properties::ComputedValues>,
        parent: Option<NodeId>,
        above: &ComputedStyle,
        blocking: Option<NodeId>,
    ) -> ComputedStyle {
        let e = dom.n(idx).element().expect("element");
        let mut c = derive_computed(style, e, above);
        // A drop-down select's children (its options) keep their computed
        // `display` but generate no box, as in Chromium's menu list; those of a customizable
        // select whose picker is open are rendered (laid out in the picker: the renderer's
        // `element_displayed` agrees), so they are focusable areas (`option.focus()`).
        if dom.select_seen && parent.is_some_and(|p| dom.element(p).is_ok_and(is_menu_list) && !dom.is_select_picker_open(p)) {
            c.in_display_none = true;
        }
        // A modal dialog or fullscreen element blocks its document: the root is inert and the
        // topmost blocking element's subtree escapes ancestor inertness.
        if let Some(blocking) = blocking {
            if blocking == el {
                c.host_inert = e.is_html() && e.attr("inert").is_some();
            } else if parent.is_none() {
                c.host_inert = true;
            }
        }
        c.inert |= c.host_inert;
        self.memo.borrow_mut().insert(el, c);
        c
    }

    pub fn document(&self) -> NodeId {
        self.doc
    }

    pub fn viewport(&self) -> &Viewport {
        &self.viewport
    }

    /// Changes the emulated viewport; `@media` rules are re-evaluated on the
    /// next query (CDP `Emulation.setDeviceMetricsOverride`).
    pub fn set_viewport(&mut self, viewport: Viewport) {
        if viewport != self.viewport {
            self.media_device.borrow_mut().take();
            self.viewport = viewport;
            self.invalidate();
        }
    }

    pub fn sync_page_color_scheme(&self, dom: &Dom) -> bool {
        let ver = dom.version();
        if self.color_scheme_dom_version.get() == Some(ver) {
            return false;
        }
        self.color_scheme_dom_version.set(Some(ver));
        let flags = dom.page_color_scheme(self.doc);
        if flags != self.page_color_scheme.get() {
            self.page_color_scheme.set(flags);
            self.media_device.borrow_mut().take();
            return true;
        }
        false
    }

    /// The app units per device pixel of this viewport's Stylo device (the unit a border-like
    /// width snaps to, `snap_as_border_width`).
    pub fn app_units_per_device_pixel(&self) -> i32 {
        self.device().app_units_per_device_pixel()
    }

    pub fn matches_media_list(&self, list: &crate::cssom::MediaQueryList) -> bool {
        list.matches(&*self.device())
    }

    pub fn device(&self) -> std::cell::Ref<'_, style::device::Device> {
        if self.media_device.borrow().is_none() {
            let mut device = crate::picture::sizes_device(&self.viewport);
            device.set_page_color_scheme(self.page_color_scheme.get());
            *self.media_device.borrow_mut() = Some(device);
        }
        std::cell::Ref::map(self.media_device.borrow(), |opt| opt.as_ref().unwrap())
    }

    pub fn match_media(&self, query: &str) -> bool {
        media::matches(query, &self.viewport)
    }

    /// Drops every memoized answer. Call after state changes the DOM version
    /// doesn't cover (form state written through `control_state_mut`, ...).
    pub fn invalidate(&mut self) {
        self.generation += 1;
        self.invalidations += 1;
    }

    /// How many generation bumps were not a sheet being added, filled or
    /// removed (viewport, popovers, state the DOM version does not cover):
    /// while it is unchanged, the sheets are all that changed.
    pub fn invalidations(&self) -> u64 {
        self.invalidations
    }

    /// A sheet was added, or an empty one got its text: the rule set must be
    /// rebuilt, but only elements the new rules match can style differently.
    fn sheets_added(&mut self) {
        self.generation += 1;
    }

    /// Adds (or replaces, keeping its position) the sheet owned by `owner`.
    /// Sheets cascade in insertion order, like upstream's StyleSheetList
    /// (`webapi/css/StyleSheetList.zig:28-30`). A sheet applies while its
    /// owner is connected.
    pub fn add_sheet(&mut self, owner: NodeId, source: SheetSource) {
        self.revisions += 1;
        let revision = self.revisions;
        if let Some(s) = self.sheets.iter_mut().find(|s| s.owner == owner) {
            // The same text again is the same revision.
            let same = matches!((&s.source, &source), (SheetSource::Text(a), SheetSource::Text(b)) if a == b);
            if !same {
                s.revision = revision;
            }
            s.source = source;
        } else {
            self.sheets.push(Sheet { owner, source, revision, disabled: false, disabled_at: 0 });
        }
        self.sheets_added();
    }

    /// Replaces the text of a loader-supplied sheet (or adds it).
    pub fn set_sheet_text(&mut self, owner: NodeId, text: &str) {
        self.add_sheet(owner, SheetSource::Text(text.to_owned()));
    }

    /// pyro: `owner`'s sheet text is the response at `url` (its URL after redirects); `None`: not
    /// a response's (a reserved slot, CSSOM text).
    pub fn set_sheet_url(&mut self, owner: NodeId, url: Option<&str>) {
        match url {
            Some(url) => self.sheet_urls.insert(owner, url.to_owned()),
            None => self.sheet_urls.remove(&owner),
        };
    }

    /// pyro: the URL of the response `owner`'s sheet text came from ([`Self::set_sheet_url`]):
    /// the sheet's location, which its relative URLs resolve against.
    pub fn sheet_url(&self, owner: NodeId) -> Option<&str> {
        self.sheet_urls.get(&owner).map(String::as_str)
    }

    /// pyro: THE base URL of `owner`'s sheet, which its URLs resolve against everywhere (layout,
    /// the renderer, fonts, CSSOM): a linked sheet's response URL after redirects, else its href
    /// resolved against `document_base`; a `<style>`'s, the document's base.
    pub fn sheet_base_url(&self, dom: &Dom, owner: NodeId, document_base: &str) -> Option<String> {
        if let Some(url) = self.sheet_url(owner) {
            return Some(url.to_owned());
        }
        let link = dom.element(owner).is_ok_and(|e| &*e.name.local == "link");
        if !link {
            return Some(document_base.to_owned());
        }
        let href = dom.get_attribute(owner, "href").ok().flatten()?;
        url::Url::parse(document_base).ok()?.join(href.trim()).ok().map(|u| u.to_string())
    }

    pub fn remove_sheet(&mut self, owner: NodeId) -> bool {
        let before = self.sheets.len();
        self.sheets.retain(|s| s.owner != owner);
        let removed = self.sheets.len() != before;
        if removed {
            // A change of the sheets (not an `invalidations` one): its owner
            // leaving the document says what changed.
            self.generation += 1;
        }
        removed
    }

    /// Text the loader or CSSOM gave `owner`'s sheet; `None` for a
    /// `<style>` element read from the DOM, or no sheet.
    pub fn sheet_text(&self, dom: &Dom, owner: NodeId) -> Option<&str> {
        match self.sheets.iter().find(|sheet| sheet.owner == owner) {
            Some(sheet) if Self::inactive(sheet, dom) => Some(""),
            Some(sheet) => sheet.supplied_text(dom),
            None if dom.element(owner).is_ok_and(|el| el.name.local == local_name!("style"))
                && (dom.sheet_outside_preferred_set(owner) || dom.style_element_blocked(owner)) => Some(""),
            None => None,
        }
    }

    /// pyro: the text the loader or CSSOM gave `owner`'s sheet, disabled or not (a disabled sheet
    /// keeps its rules; it only applies nothing, which [`Self::sheet_text`] says): the CSSOM's.
    pub fn sheet_own_text(&self, owner: NodeId) -> Option<&str> {
        self.sheets.iter().find(|s| s.owner == owner).and_then(|s| match &s.source {
            SheetSource::Text(t) | SheetSource::EditedStyleElement { text: t, .. } => Some(t.as_str()),
            SheetSource::StyleElement => None,
        })
    }

    /// `CSSStyleSheet.disabled` of the sheet `owner` (a `<style>` or `<link>`) owns.
    pub fn sheet_disabled(&self, dom: &Dom, owner: NodeId) -> bool {
        self.sheets.iter().any(|s| s.owner == owner && Self::is_off(s, dom))
    }

    /// pyro: whether `sheet` applies nothing: disabled, by its current sheet object (the flag of
    /// another style block generation of the owner is not this one's).
    fn is_off(sheet: &Sheet, dom: &Dom) -> bool {
        sheet.disabled && dom.style_sheet_generation(sheet.owner) == sheet.disabled_at
    }

    fn inactive(sheet: &Sheet, dom: &Dom) -> bool {
        Self::is_off(sheet, dom)
            || link_not_stylesheet(dom, sheet.owner)
            || dom.sheet_outside_preferred_set(sheet.owner)
            // pyro: a `<style>` whose type is not CSS has no sheet (HTML "update a style block").
            || dom.style_type_not_css(sheet.owner)
            // pyro: nor one CSP blocked (`style-src-elem`).
            || dom.style_element_blocked(sheet.owner)
    }

    /// Sets `CSSStyleSheet.disabled` of the sheet of `owner`: a disabled sheet applies nothing.
    /// A `<style>` element not registered yet (a shadow tree's) is registered.
    pub fn set_sheet_disabled(&mut self, dom: &Dom, owner: NodeId, disabled: bool) {
        self.revisions += 1;
        let revision = self.revisions;
        let at = dom.style_sheet_generation(owner);
        match self.sheets.iter_mut().find(|s| s.owner == owner) {
            Some(s) if Self::is_off(s, dom) == disabled => return,
            Some(s) => {
                s.disabled = disabled;
                s.disabled_at = at;
                s.revision = revision;
            }
            None if !disabled => return,
            None => self.sheets.push(Sheet { owner, source: SheetSource::StyleElement, revision, disabled, disabled_at: at }),
        }
        self.sheets_added();
    }

    /// Invalidates cached styles after the document's preferred stylesheet set changes
    /// (e.g. `<meta http-equiv="default-style">`).
    pub fn invalidate_preferred_sheets(&mut self) {
        self.revisions += 1;
        self.sheets_added();
    }

    /// Calls `f` with the text of each author sheet whose owner is connected,
    /// in cascade order (CSSOM edits included), then of the constructed
    /// sheets connected documents and shadow roots adopt. A `<style>`'s text
    /// is its child text content (HTML: "the child text content of the style
    /// element"), not the text of deeper descendants.
    pub fn for_each_author_sheet(&self, dom: &Dom, f: &mut dyn FnMut(&str)) {
        self.for_each_author_sheet_owned(dom, &mut |_, text| f(text));
    }

    /// [`StyleEngine::for_each_author_sheet`] with each sheet's owner node (`None`: an adopted or
    /// script-font sheet).
    pub fn for_each_author_sheet_owned(&self, dom: &Dom, f: &mut dyn FnMut(Option<NodeId>, &str)) {
        for sheet in &self.sheets {
            if !dom.is_connected(sheet.owner).unwrap_or(false) || Self::inactive(sheet, dom) {
                continue;
            }
            match sheet.supplied_text(dom) {
                Some(text) => f(Some(sheet.owner), text),
                None => f(Some(sheet.owner), &dom.child_text_content(sheet.owner)),
            }
        }
        if let Some(text) = &self.script_fonts {
            f(None, text);
        }
        for (scope, ids) in &self.adopted {
            if !dom.is_alive(*scope) || !dom.is_connected(*scope).unwrap_or(false) {
                continue;
            }
            for text in ids.iter().filter_map(|id| self.constructed.get(id)) {
                f(None, text);
            }
        }
    }

    /// [`StyleEngine::for_each_author_sheet`] with the root of the tree each sheet belongs to (the
    /// document or a shadow root).
    pub fn for_each_scoped_author_sheet(&self, dom: &Dom, f: &mut dyn FnMut(NodeId, &str)) {
        for sheet in &self.sheets {
            if !dom.is_connected(sheet.owner).unwrap_or(false) || Self::inactive(sheet, dom) {
                continue;
            }
            let Ok(owner) = dom.check(sheet.owner) else { continue };
            let scope = dom.id_of(dom.root_idx(owner));
            match sheet.supplied_text(dom) {
                Some(text) => f(scope, text),
                None => f(scope, &dom.child_text_content(sheet.owner)),
            }
        }
        if let Some(text) = &self.script_fonts {
            f(self.doc, text);
        }
        for (scope, ids) in &self.adopted {
            if !dom.is_alive(*scope) || !dom.is_connected(*scope).unwrap_or(false) {
                continue;
            }
            for text in ids.iter().filter_map(|id| self.constructed.get(id)) {
                f(*scope, text);
            }
        }
    }

    /// The `@font-face` rules of the faces scripts added to `document.fonts` (`None`: none).
    pub fn set_script_fonts(&mut self, text: Option<Rc<str>>) {
        if self.script_fonts != text {
            self.script_fonts = text;
            self.adopted_version = self.adopted_version.wrapping_add(1);
            // Rendered as an adopted sheet, which the render delta does not track: a whole sync.
            self.invalidate();
        }
    }

    /// `scope.adoptedStyleSheets = sheets` (a document or shadow root):
    /// each constructed sheet's id and text, in order.
    pub fn set_adopted(&mut self, scope: NodeId, sheets: Vec<(u64, Rc<str>)>) {
        if sheets.is_empty() && !self.adopted.contains_key(&scope) {
            return;
        }
        let ids: Vec<u64> = sheets.iter().map(|(id, _)| *id).collect();
        for (id, text) in sheets {
            self.constructed.insert(id, text);
        }
        let old = if ids.is_empty() { self.adopted.remove(&scope) } else { self.adopted.insert(scope, ids) };
        // Texts no scope adopts any more are dropped.
        for id in old.unwrap_or_default() {
            if !self.adopted.values().any(|ids| ids.contains(&id)) {
                self.constructed.remove(&id);
            }
        }
        // Rendered as elements the render delta does not track: a whole sync.
        self.adopted_version = self.adopted_version.wrapping_add(1);
        self.invalidate();
    }

    /// A constructed sheet's text changed (`replaceSync`, `insertRule`, ...).
    pub fn set_constructed_text(&mut self, id: u64, text: &str) {
        let Some(old) = self.constructed.get_mut(&id) else { return };
        if **old != *text {
            *old = text.into();
            self.adopted_version = self.adopted_version.wrapping_add(1);
            self.invalidate();
        }
    }

    /// Revision bumped whenever adopted stylesheets or script-added fonts change.
    pub fn adopted_version(&self) -> u64 {
        self.adopted_version
    }

    /// The constructed sheets (id and text) `scope` adopts, in order.
    pub fn adopted_sheets(&self, scope: NodeId) -> Vec<(u64, Rc<str>)> {
        let fonts = self.script_fonts.as_ref().filter(|_| scope == self.doc).map(|t| (SCRIPT_FONTS_SHEET, t.clone()));
        let Some(ids) = self.adopted.get(&scope) else { return fonts.into_iter().collect() };
        fonts.into_iter().chain(ids.iter().filter_map(|id| Some((*id, self.constructed.get(id)?.clone())))).collect()
    }

    /// Whether any document or shadow root adopts a constructed sheet (or the document has
    /// script-added font faces).
    pub fn has_adopted(&self) -> bool {
        !self.adopted.is_empty() || self.script_fonts.is_some()
    }

    /// A key that changes when the author sheets' texts may have: the sheet
    /// generation (a sheet added, removed or given text), the DOM's
    /// [`Dom::style_text_revision`] (a `<style>`'s child text changed) and
    /// which sheets have a connected owner. Nothing is hashed or read from
    /// the sheets' texts.
    pub fn author_sheets_key(&self, dom: &Dom) -> AuthorSheetsKey {
        let mut connected = 0u64;
        let mut connected_rest = Vec::new();
        for (i, sheet) in self.sheets.iter().enumerate() {
            // (A link whose `rel` lost `stylesheet` applies nothing, as one that left the document.)
            let on = dom.is_alive(sheet.owner)
                && dom.is_connected(sheet.owner).unwrap_or(false)
                && !dom.sheet_outside_preferred_set(sheet.owner)
                && !(matches!(sheet.source, SheetSource::Text(_)) && link_not_stylesheet(dom, sheet.owner));
            if i < 64 {
                connected |= u64::from(on) << i;
            } else {
                let (word, bit) = ((i - 64) / 64, (i - 64) % 64);
                if word == connected_rest.len() {
                    connected_rest.push(0);
                }
                connected_rest[word] |= u64::from(on) << bit;
            }
        }
        let key = AuthorSheetsKey {
            generation: self.generation,
            text_revision: dom.style_text_revision(),
            connected,
            connected_rest,
        };
        #[cfg(debug_assertions)]
        self.check_sheets_key(dom, &key);
        key
    }

    /// Debug builds: the sheet texts are the same while the key is.
    #[cfg(debug_assertions)]
    fn check_sheets_key(&self, dom: &Dom, key: &AuthorSheetsKey) {
        use std::hash::Hasher;
        let mut hasher = rustc_hash::FxHasher::default();
        self.for_each_author_sheet(dom, &mut |text| {
            hasher.write(text.as_bytes());
            hasher.write_u8(0xff);
        });
        let hash = hasher.finish();
        let mut last = self.checked_key.borrow_mut();
        if let Some((k, h)) = &*last {
            debug_assert!(k != key || *h == hash, "author sheet texts changed under the same key {key:?}");
        }
        *last = Some((key.clone(), hash));
    }

    /// An identity of `owner`'s sheet text as it is now: its revision for a
    /// loader or CSSOM text (set only through this engine), the element's
    /// [`Dom::style_element_text_revision`] for a `<style>` read from the
    /// DOM (the low bit tells the two apart). `None`: no sheet.
    pub fn sheet_revision(&self, dom: &Dom, owner: NodeId) -> Option<u64> {
        let sheet = self.sheets.iter().find(|s| s.owner == owner)?;
        // A disabled sheet's text is empty: its own identity, its revision of the toggle.
        if Self::inactive(sheet, dom) {
            return Some((sheet.revision << 2) | 2);
        }
        Some(match sheet.supplied_text(dom) {
            Some(_) => sheet.revision << 2,
            None => (dom.style_element_text_revision(owner).unwrap_or_default() << 2) | 1,
        })
    }

    pub fn sheet_owners(&self) -> Vec<NodeId> {
        self.sheets.iter().map(|s| s.owner).collect()
    }

    /// Whether `owner` is already registered in the sheet list.
    pub fn has_sheet(&self, owner: NodeId) -> bool {
        self.sheets.iter().any(|s| s.owner == owner)
    }

    /// Registers every connected HTML `<style>` element of the document not
    /// registered yet, in tree order, as a [`SheetSource::StyleElement`].
    pub fn discover_style_elements(&mut self, dom: &Dom) {
        let Ok(desc) = dom.descendants(self.doc) else { return };
        let found: Vec<NodeId> = desc
            .filter(|&n| {
                dom.node(n)
                    .ok()
                    .and_then(|n| n.element())
                    .is_some_and(|e| (e.is_html() || e.name.ns == markup5ever::ns!(svg)) && e.name.local == local_name!("style"))
            })
            .collect();
        let mut added = false;
        for n in found {
            if !self.sheets.iter().any(|s| s.owner == n) {
                self.revisions += 1;
                self.sheets.push(Sheet {
                    owner: n,
                    source: SheetSource::StyleElement,
                    revision: self.revisions,
                    disabled: false,
                    disabled_at: 0,
                });
                added = true;
            }
        }
        if added {
            self.sheets_added();
        }
    }

    /// Opens or closes a popover (`:popover-open`), which the UA rules read.
    pub fn set_popover_open(&mut self, el: NodeId, open: bool) {
        let changed = if open { self.popover_open.insert(el) } else { self.popover_open.remove(&el) };
        if changed {
            self.invalidate();
        }
    }

    pub fn is_popover_open(&self, el: NodeId) -> bool {
        self.popover_open.contains(&el)
    }

    // ----- cache -----------------------------------------------------------

    fn stamp(&self, dom: &Dom) -> Stamp {
        let (focused, hovered) = match dom.check(self.doc) {
            Ok(d) => (dom.focused_idx(d), dom.hovered_idx(d)),
            Err(_) => (NIL, NIL),
        };
        Stamp { version: dom.version(), generation: self.generation, focused, hovered }
    }

    /// Layout-observer invalidation key, including dynamic selector state.
    pub fn observation_stamp(&self, dom: &Dom) -> (u64, u64, u32, u32) {
        let stamp = self.stamp(dom);
        (stamp.version, stamp.generation, stamp.focused, stamp.hovered)
    }

    // ----- cascade ---------------------------------------------------------

    fn owns(&self, dom: &Dom, el: NodeId) -> Option<u32> {
        let idx = dom.check(el).ok()?;
        let n = dom.n(idx);
        (n.is_element() && n.owner_doc == self.doc.idx).then_some(idx)
    }

    /// The memoized computed style of `el`; `None` for stale ids, non-elements
    /// and elements of other documents (upstream: no owner frame).
    pub fn computed(&self, dom: &Dom, el: NodeId) -> Option<ComputedStyle> {
        self.computed_stylo(dom, el)
    }

    // ----- queries (StyleManager.zig public API) ---------------------------

    /// isHidden (StyleManager.zig:627-631). Elements without a style (stale,
    /// other document) are hidden.
    ///
    /// The `display: none` part comes from the layout engine's styles on
    /// the rendered tree ([`StyleEngine::engine_displayed`]) when it can
    /// tell, so the common query (no visibility or opacity check) derives
    /// no [`ComputedStyle`] up the ancestor chain.
    pub fn is_hidden(&self, dom: &Dom, el: NodeId, opts: CheckVisibilityOptions) -> bool {
        match self.engine_displayed(dom, el) {
            Some(false) => return true,
            Some(true) if !opts.check_visibility && !opts.check_opacity => return false,
            _ => {}
        }
        self.computed(dom, el).is_none_or(|c| c.is_hidden(opts))
    }

    /// Whether the layout engine has `el` outside every `display: none`
    /// subtree of the rendered (flat) tree, as of its styles brought up to
    /// `dom`; `None` when there is no engine or it cannot tell.
    pub fn engine_displayed(&self, dom: &Dom, el: NodeId) -> Option<bool> {
        self.owns(dom, el)?;
        self.engine_styled_for_layout(dom)?;
        let external = self.external.borrow();
        external.as_ref()?.0.element_displayed(crate::snapshot::render_key(el))
    }

    /// Whether the layout engine currently tracks any `content-visibility: auto` elements.
    pub fn has_content_visibility_auto(&self) -> bool {
        self.external.borrow().as_ref().is_some_and(|(source, _)| source.has_content_visibility_auto())
    }

    /// Whether the layout engine's document has anchor positioning in use (as of its last sync).
    pub fn has_anchor_sources(&self) -> bool {
        self.external.try_borrow().ok().is_some_and(|external| external.as_ref().is_some_and(|(source, _)| source.has_anchor_sources()))
    }

    /// pyro: whether `el` skips its own contents (CSS Contain 2 § 4.1): `content-visibility: hidden`
    /// on it, or `auto` while the layout engine finds it not relevant to the user.
    pub fn skips_own_contents(&self, dom: &Dom, el: NodeId) -> bool {
        self.computed(dom, el).is_some_and(|c| c.skips_contents) || self.engine_skips_contents(dom, el, false)
    }

    /// pyro: whether `el` is in contents an ancestor skips (`content-visibility: hidden`, or `auto`
    /// while not relevant to the user), not counting its own: such an element is not rendered, so
    /// an IntersectionObserver finds it not intersecting and a ResizeObserver does not observe it
    /// (CSS Contain 2 § 4.1; WPT css-contain `content-visibility-030`, `-031`). The element that
    /// skips its contents is rendered itself.
    pub fn in_ancestors_skipped_contents(&self, dom: &Dom, el: NodeId) -> bool {
        if self.computed(dom, el).is_some_and(|c| c.in_hidden_contents) {
            return true;
        }
        // `auto`: without such an element in the document nothing is skipped (O(1): the walk up
        // below is made for none of an observer's many targets); nothing skips `el` or its
        // ancestors; or `el` is not the one skipping, so an ancestor is; or `el` skips its own
        // contents and an ancestor skips it too.
        if !self.has_content_visibility_auto() {
            return false;
        }
        if !self.engine_skips_contents(dom, el, true) {
            return false;
        }
        if !self.engine_skips_contents(dom, el, false) {
            return true;
        }
        self.owns(dom, el)
            .and_then(|idx| flat_tree_parent_element(dom, idx))
            .is_some_and(|parent| self.engine_skips_contents(dom, dom.id_of(parent), true))
    }

    /// pyro: whether `el` is in contents an ancestor skips, or skips its own
    /// ([`Self::skips_own_contents`]).
    pub fn in_skipped_contents(&self, dom: &Dom, el: NodeId) -> bool {
        self.computed(dom, el).is_some_and(|c| c.skips_contents || c.in_hidden_contents)
            || self.engine_skips_contents(dom, el, true)
    }

    /// Whether the layout engine's `content-visibility: auto` state, as of its last sync, has `el`
    /// skipping its contents (`ancestors`: or one of its ancestors).
    fn engine_skips_contents(&self, dom: &Dom, el: NodeId, ancestors: bool) -> bool {
        if self.owns(dom, el).is_none() {
            return false;
        }
        let external = self.external.borrow();
        external.as_ref().is_some_and(|(source, _)| source.content_visibility_skipped(crate::snapshot::render_key(el), ancestors))
    }

    /// StyleManager.zig:638-644.
    pub fn rendering(&self, dom: &Dom, el: NodeId) -> Rendering {
        match self.computed(dom, el) {
            None => Rendering::Visible,
            Some(_) if self.is_hidden(dom, el, CheckVisibilityOptions::default()) => Rendering::None,
            Some(c) if c.visibility_hidden => Rendering::Invisible,
            Some(_) => Rendering::Visible,
        }
    }

    /// Own display, honoring the UA hidden-element rules (StyleManager.zig:653-657).
    pub fn display(&self, dom: &Dom, el: NodeId) -> Display {
        self.computed(dom, el).map_or(Display::Other, |c| c.display)
    }

    /// `true` when the document has no author stylesheets (neither registered,
    /// adopted, unregistered `<style>` elements, nor an active style override).
    pub fn has_no_author_sheets(&self, dom: &Dom) -> bool {
        self.sheets.is_empty()
            && self.adopted.is_empty()
            && self.style_override.borrow().is_none()
            && self.animation_stamp().is_none_or(|s| s == 0)
            && (!dom.has_resource_events() || self.unregistered_style_elements(dom).is_empty())
    }

    /// StyleManager.zig:648-650.
    pub fn has_display_none(&self, dom: &Dom, el: NodeId) -> bool {
        // Fast path when no author stylesheets exist and Blitz layout isn't already
        // materialized: avoid booting Blitz/Stylo/Parley just to check `display: none`
        // during semantic locator queries (`getByRole`, `getByLabel`, `getByTestId`).
        if self.has_no_author_sheets(dom) && !self.engine_current(dom) {
            if let Ok(e) = dom.element(el) {
                if e.is_html() {
                    if let Some(inline) = e.attr("style") {
                        if inline.as_bytes().windows(7).any(|w| w.eq_ignore_ascii_case(b"display"))
                            || inline.contains('\\')
                        {
                            let parsed = InlineStyle::parse(inline);
                            if let Some((val, _)) = parsed.get("display") {
                                let v = val.trim();
                                if v.eq_ignore_ascii_case("none") {
                                    return true;
                                }
                                if !v.eq_ignore_ascii_case("revert") && !v.eq_ignore_ascii_case("revert-layer") && !v.eq_ignore_ascii_case("unset") && !v.eq_ignore_ascii_case("initial") && !v.eq_ignore_ascii_case("inherit") {
                                    return false;
                                }
                            }
                        }
                    }
                    let local = &*e.name.local;
                    if matches!(
                        local,
                        "head" | "style" | "script" | "noscript" | "template" | "title" | "meta" | "link" | "base" | "param" | "area"
                    ) {
                        return true;
                    }
                    if local == "datalist" && !dom.is_popover_showing(el) {
                        return true;
                    }
                    if local == "option" && dom.is_option_filtered(el) {
                        return true;
                    }
                    if local == "dialog" && e.attr("open").is_none() {
                        return true;
                    }
                    if local == "input" && e.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("hidden")) {
                        return true;
                    }
                    if let Some(h) = e.attr("hidden") {
                        if !h.eq_ignore_ascii_case("until-found")
                            && !matches!(
                                local,
                                "embed" | "colgroup" | "col" | "thead" | "tbody" | "tfoot" | "tr"
                            )
                        {
                            return true;
                        }
                    }
                    if e.attr("popover").is_none()
                        && !dom
                            .parent(el)
                            .ok()
                            .flatten()
                            .and_then(|p| dom.element(p).ok())
                            .is_some_and(|pe| pe.is_html() && &*pe.name.local == "details" && pe.attr("open").is_none())
                    {
                        return false;
                    }
                }
            }
        }
        self.display(dom, el) == Display::None
    }

    /// display:none from inline style or an author rule only (StyleManager.zig:663-668).
    pub fn has_author_display_none(&self, dom: &Dom, el: NodeId) -> bool {
        self.computed(dom, el).is_some_and(|c| c.author_display && c.display == Display::None)
    }

    /// StyleManager.zig:673-677.
    pub fn has_visibility_hidden_inherited(&self, dom: &Dom, el: NodeId) -> bool {
        self.computed(dom, el).is_some_and(|c| c.visibility_hidden)
    }

    /// StyleManager.zig:679-683.
    pub fn has_pointer_events_none(&self, dom: &Dom, el: NodeId) -> bool {
        self.computed(dom, el).is_some_and(|c| c.pointer_events_none)
    }

    /// Combined host and CSS inertness, falling back to the DOM rule without a styled box.
    pub fn is_inert(&self, dom: &Dom, el: NodeId) -> bool {
        self.computed(dom, el).map_or_else(|| dom.is_inert(el), |c| c.inert)
    }

    /// Blink's VisibleToHitTestRequest, ignoring display:none (StyleManager.zig:687-692).
    /// Inert content is not hit-testable (Blink's UsedPointerEvents).
    pub fn is_hit_testable(&self, dom: &Dom, el: NodeId) -> bool {
        self.computed(dom, el).is_none_or(|c| !c.visibility_hidden && !c.pointer_events_none && !c.inert)
    }

    /// Computed text-transform: the nearest own value up `parentElement`
    /// (StyleManager.zig:680-690).
    pub fn text_transform(&self, dom: &Dom, el: NodeId) -> TextTransform {
        let mut cur = Some(el);
        while let Some(e) = cur {
            if let Some(c) = self.computed(dom, e) {
                if c.text_transform != TextTransform::Inherit {
                    return c.text_transform;
                }
            }
            cur = dom.parent_element(e).ok().flatten();
        }
        TextTransform::None
    }

    /// StyleManager.zig:705-709.
    pub fn overflow_axes(&self, dom: &Dom, el: NodeId) -> ScrollAxes {
        self.computed(dom, el)
            .map_or(ScrollAxes::default(), |c| ScrollAxes { x: c.overflow_x_scrolls, y: c.overflow_y_scrolls })
    }

    /// Axes clipped by the cascaded overflow declaration, including hidden/clip.
    pub fn overflow_clip_axes(&self, dom: &Dom, el: NodeId) -> ScrollAxes {
        self.computed(dom, el)
            .map_or(ScrollAxes::default(), |c| ScrollAxes { x: c.overflow_x_clips, y: c.overflow_y_clips })
    }

    /// StyleManager.zig:714-718.
    pub fn overscroll_contain_axes(&self, dom: &Dom, el: NodeId) -> ScrollAxes {
        self.computed(dom, el)
            .map_or(ScrollAxes::default(), |c| ScrollAxes { x: c.overscroll_x_contains, y: c.overscroll_y_contains })
    }

    /// The element's inline declaration of `name` (the `el.style` view),
    /// without the cascade check.
    pub fn inline_declared_value(&self, dom: &Dom, el: NodeId, name: &str) -> Option<(String, bool)> {
        if dom.style_attribute_blocked(el) {
            return None;
        }
        let style = dom.element(el).ok()?.attr("style")?;
        InlineStyle::parse(style).get(name)
    }

    /// inlineStyleValue (StyleManager.zig:1892-1901): the inline declaration
    /// of `name`, unless it is normal and an `!important` rule beats it.
    pub fn inline_style_value(&self, dom: &Dom, el: NodeId, name: &str) -> Option<String> {
        self.inline_declared_value(dom, el, name).map(|(value, _)| value)
    }

    /// Returns `(is_display_none, image_animation)` for `el`, where `image_animation` is
    /// `0 = normal | running`, `1 = paused`, `2 = stopped`.
    pub fn image_animation_state(&self, dom: &Dom, el: NodeId) -> Option<(bool, u8)> {
        use style::computed_values::display::T as D;
        use style::values::computed::ImageAnimation as IA;
        let style = self.stylo_style(dom, el)?;
        let hidden = style.get_box().display == D::None;
        let anim = match style.get_inherited_box().image_animation {
            IA::Normal | IA::Running => 0,
            IA::Paused => 1,
            IA::Stopped => 2,
        };
        Some((hidden, anim))
    }

    /// customPropertyValue (StyleManager.zig:1920-1957): the value of `--x`
    /// on `el` or its nearest flat-tree ancestor declaring it, as written.
    pub fn custom_property_value(&self, dom: &Dom, el: NodeId, name: &str) -> Option<String> {
        self.stylo_value(dom, el, name).filter(|v| !v.is_empty())
    }

    /// The computed value of a property the layout does not track: the
    /// element's winning declaration (inline or rule), `inherit`/`unset`
    /// and inheritance for inherited properties, `var()` substitution, then
    /// Chromium-style serialization (`computed.rs`). `None` when nothing
    /// applies, so the caller reports the initial value.
    pub fn computed_value(&self, dom: &Dom, el: NodeId, name: &str) -> Option<String> {
        self.value_with(dom, el, name, false)
    }

    pub fn typed_om_computed_value(&self, dom: &Dom, el: NodeId, name: &str) -> Option<String> {
        let style = if self.viewport.forced_colors
            && !matches!(name, "accent-color" | "color-scheme" | "font-variant-emoji" | "forced-color-adjust")
        {
            self.stylo_unforced_style(dom, el).or_else(|| self.stylo_style(dom, el))?
        } else {
            self.stylo_style(dom, el)?
        };
        crate::stylo::serialize_typed_computed(&style, name)
    }

    /// A CSSOM value and the zoom at which its layout lengths were computed.
    pub(crate) fn computed_value_with_zoom(&self, dom: &Dom, el: NodeId, name: &str) -> Option<(String, f32)> {
        if crate::gecko_only::handles(name) {
            return self.gecko_only_value(dom, el, name).map(|value| (value, 1.0));
        }
        let style = self.stylo_style(dom, el)?;
        if name == "position" && dom.drawable_canvas_seen() {
            // HTML-in-Canvas: a direct layout child of `<canvas content=drawable>` (skipping
            // `display: contents` ancestors) has its position forced to `static`.
            let mut cur = dom.parent(el).ok().flatten();
            while let Some(p) = cur {
                if let Ok(pe) = dom.element(p) {
                    if pe.is_html()
                        && &*pe.name.local == "canvas"
                        && dom
                            .get_attribute(p, "content")
                            .ok()
                            .flatten()
                            .is_some_and(|v| v.eq_ignore_ascii_case("drawable"))
                    {
                        return Some(("static".to_string(), style.effective_zoom.value()));
                    }
                    if self.computed_display(dom, p).as_deref() == Some("contents") {
                        cur = dom.parent(p).ok().flatten();
                        continue;
                    }
                }
                break;
            }
        }
        Some((crate::stylo::serialize(&style, name)?, style.effective_zoom.value()))
    }

    /// Computed `display`: the author value or the UA default, blockified
    /// (css-display-3 §2.7) for the root, floats, absolutely positioned
    /// boxes and flex/grid items, so a `<span>` in a flex `<label>` reports
    /// `block` as in Chromium. `None` as for [`Self::computed_value`].
    pub fn computed_display(&self, dom: &Dom, el: NodeId) -> Option<String> {
        if self.has_no_author_sheets(dom) {
            if let Ok(e) = dom.element(el) {
                if e.is_html()
                    && e.attr("style").is_none()
                    && e.attr("hidden").is_none()
                    && e.attr("popover").is_none()
                {
                    let parent_plain = match dom.parent(el).ok().flatten() {
                        Some(p) => match dom.element(p) {
                            Ok(pe) => {
                                pe.is_html()
                                    && pe.attr("style").is_none()
                                    && !(&*pe.name.local == "details" && pe.attr("open").is_none())
                            }
                            Err(_) => true, // Document parent (<html> root)
                        },
                        None => false,
                    };
                    if parent_plain {
                        let ua = match &*e.name.local {
                            "html" | "body" | "div" | "p" | "section" | "main" | "header" | "footer" | "nav"
                            | "article" | "aside" | "form" | "ul" | "ol" | "dl" | "dt" | "dd" | "h1" | "h2"
                            | "h3" | "h4" | "h5" | "h6" | "pre" | "blockquote" | "figure" | "figcaption"
                            | "fieldset" | "hr" | "address" | "hgroup" | "search" => Some("block"),
                            "span" | "a" | "label" | "strong" | "em" | "b" | "i" | "u" | "s" | "small"
                            | "code" | "abbr" | "cite" | "dfn" | "kbd" | "mark" | "q" | "samp" | "sub"
                            | "sup" | "time" | "var" | "bdi" | "bdo" | "data" | "wbr" => Some("inline"),
                            "button" => Some("inline-block"),
                            "table" => Some("table"),
                            "tbody" => Some("table-row-group"),
                            "thead" => Some("table-header-group"),
                            "tfoot" => Some("table-footer-group"),
                            "tr" => Some("table-row"),
                            "td" | "th" => Some("table-cell"),
                            "li" => Some("list-item"),
                            "caption" => Some("table-caption"),
                            "colgroup" => Some("table-column-group"),
                            "col" => Some("table-column"),
                            _ => None,
                        };
                        if let Some(val) = ua {
                            return Some(val.into());
                        }
                    }
                }
            }
        }
        // Stylo blockifies as it computes; match common Display values directly
        // to avoid PropertyId parsing and computed_value_to_string formatting.
        let style = self.stylo_style(dom, el)?;
        use style::values::specified::box_::{Display as D, DisplayInside};
        let box_style = style.get_box();
        let fast = if box_style.original_display.inside() == DisplayInside::WebkitBox {
            None
        } else {
            match box_style.display {
                D::Block => Some("block"),
                D::Inline => Some("inline"),
                D::InlineBlock => Some("inline-block"),
                D::None => Some("none"),
                D::Flex => Some("flex"),
                D::InlineFlex => Some("inline-flex"),
                D::Grid => Some("grid"),
                D::InlineGrid => Some("inline-grid"),
                D::Table => Some("table"),
                D::TableRowGroup => Some("table-row-group"),
                D::TableHeaderGroup => Some("table-header-group"),
                D::TableFooterGroup => Some("table-footer-group"),
                D::TableRow => Some("table-row"),
                D::TableCell => Some("table-cell"),
                D::TableColumn => Some("table-column"),
                D::TableColumnGroup => Some("table-column-group"),
                D::TableCaption => Some("table-caption"),
                D::Contents => Some("contents"),
                D::FlowRoot => Some("flow-root"),
                _ => None,
            }
        };
        match fast {
            Some(s) => Some(s.into()),
            None => crate::stylo::serialize(&style, "display"),
        }
    }

    /// Zero-allocation check for whether `el`'s computed `display` is `inline`
    /// (matching `computed_style_value(dom, el, "display")` being `"inline"` or empty).
    pub fn is_inline_display(&self, dom: &Dom, el: NodeId) -> bool {
        if self.has_no_author_sheets(dom) {
            if let Ok(e) = dom.element(el) {
                if e.is_html()
                    && e.attr("style").is_none()
                    && e.attr("hidden").is_none()
                    && e.attr("popover").is_none()
                {
                    let parent_plain = match dom.parent(el).ok().flatten() {
                        Some(p) => match dom.element(p) {
                            Ok(pe) => {
                                pe.is_html()
                                    && pe.attr("style").is_none()
                                    && !(&*pe.name.local == "details" && pe.attr("open").is_none())
                            }
                            Err(_) => true,
                        },
                        None => false,
                    };
                    if parent_plain {
                        match &*e.name.local {
                            "span" | "a" | "label" | "strong" | "em" | "b" | "i" | "u" | "s" | "small"
                            | "code" | "abbr" | "cite" | "dfn" | "kbd" | "mark" | "q" | "samp" | "sub"
                            | "sup" | "time" | "var" | "bdi" | "bdo" | "data" | "wbr" => return true,
                            "html" | "body" | "div" | "p" | "section" | "main" | "header" | "footer" | "nav"
                            | "article" | "aside" | "form" | "ul" | "ol" | "dl" | "dt" | "dd" | "h1" | "h2"
                            | "h3" | "h4" | "h5" | "h6" | "pre" | "blockquote" | "figure" | "figcaption"
                            | "fieldset" | "hr" | "address" | "hgroup" | "search" | "button" | "table"
                            | "tbody" | "thead" | "tfoot" | "tr" | "td" | "th" | "li" | "caption"
                            | "colgroup" | "col" => return false,
                            _ => {}
                        }
                    }
                }
            }
        }
        let Some(style) = self.stylo_style(dom, el) else {
            return true;
        };
        use style::values::specified::box_::{Display as D, DisplayInside};
        let box_style = style.get_box();
        box_style.original_display.inside() != DisplayInside::WebkitBox && box_style.display == D::Inline
    }

    /// Whether `grid-template-columns` or `grid-template-rows` uses an intrinsic auto-repeat
    /// (`repeat(auto-fill|auto-fit, ...)` with a non-fixed track size), which resolves to `none`
    /// on non-`grid-lanes` elements (CSS Grid 3).
    pub fn is_intrinsic_auto_repeat_template(&self, dom: &Dom, el: NodeId, name: &str) -> bool {
        use style::values::generics::grid::{GenericGridTemplateComponent, TrackListValue};
        let Some(style) = self.stylo_style(dom, el) else { return false };
        let pos = style.get_position();
        let template = match name {
            "grid-template-columns" => &pos.grid_template_columns,
            "grid-template-rows" => &pos.grid_template_rows,
            _ => return false,
        };
        let GenericGridTemplateComponent::TrackList(list) = template else { return false };
        list.auto_repeat_index < list.values.len()
            && matches!(
                list.values.get(list.auto_repeat_index),
                Some(TrackListValue::TrackRepeat(repeat))
                    if repeat.track_sizes.iter().any(|ts| !ts.is_fixed())
            )
    }

    /// Computed `color`: direct sRGB formatting for opaque legacy colors
    /// (bypassing `PropertyId` parsing and `stylo::serialize`), falling back to
    /// `stylo::serialize` for translucent or wide-gamut colors.
    pub fn computed_color(&self, dom: &Dom, el: NodeId) -> Option<String> {
        let style = self.stylo_style(dom, el)?;
        let c = style.get_inherited_text().color;
        if c.color_space == style::color::ColorSpace::Srgb
            && c.is_legacy_syntax()
            && c.alpha() == Some(1.0)
        {
            if let (Some(c0), Some(c1), Some(c2)) = (c.c0(), c.c1(), c.c2()) {
                let r = (c0.clamp(0.0, 1.0) * 255.0).round() as u8;
                let g = (c1.clamp(0.0, 1.0) * 255.0).round() as u8;
                let b = (c2.clamp(0.0, 1.0) * 255.0).round() as u8;
                return Some(format!("rgb({r}, {g}, {b})"));
            }
        }
        crate::stylo::serialize(&style, "color")
    }

    /// Computed `visibility`: direct enum read (bypassing `stylo::serialize`)
    /// with a zero-Blitz fast path when no author stylesheets or inline styles
    /// exist on the element or its flat-tree ancestors.
    pub fn computed_visibility(&self, dom: &Dom, el: NodeId) -> Option<&'static str> {
        if self.has_no_author_sheets(dom) {
            let mut cur = dom.check(el).ok();
            let mut plain = cur.is_some();
            while let Some(idx) = cur {
                if dom.n(idx).element().is_some_and(|e| {
                    e.attr("style").is_some()
                        || (!e.is_html() && e.attr("visibility").is_some())
                        || (e.is_html()
                            && e.attr("hidden").is_some()
                            && matches!(&*e.name.local, "colgroup" | "col" | "thead" | "tbody" | "tfoot" | "tr"))
                }) {
                    plain = false;
                    break;
                }
                cur = flat_tree_parent_element(dom, idx);
            }
            if plain {
                return Some("visible");
            }
        }
        let style = self.stylo_style(dom, el)?;
        use style::computed_values::visibility::T as V;
        Some(match style.get_inherited_box().visibility {
            V::Visible => "visible",
            V::Hidden => "hidden",
            V::Collapse => "collapse",
        })
    }

    /// Like [`Self::computed_value`], but numbers and px lengths keep full
    /// precision (Rust's shortest round-trip form) instead of Chromium's
    /// six-digit serialization. Layout inputs use this: rounded
    /// `getComputedStyle` text (e.g. a line-height of 1.42857 x 14px) adds up
    /// to visible sub-pixel drift.
    pub fn used_value(&self, dom: &Dom, el: NodeId, name: &str) -> Option<String> {
        self.value_with(dom, el, name, true)
    }

    fn value_with(&self, dom: &Dom, el: NodeId, name: &str, precise: bool) -> Option<String> {
        if precise && name == "line-height" {
            // The computed value (a number stays a number), not the
            // resolved length getComputedStyle reports.
            use style::values::generics::font::GenericLineHeight as L;
            let style = self.stylo_style(dom, el)?;
            return Some(match style.get_font().line_height {
                L::Normal => "normal".into(),
                L::Number(n) => format!("{}", n.0),
                L::Length(l) => format!("{}px", style.effective_zoom.unzoom(l.0.px())),
                #[allow(unreachable_patterns)]
                _ => "normal".into(),
            });
        }
        self.computed_value_with_zoom(dom, el, name).map(|(value, _)| value)
    }

    /// The animation and transition rules of the document's sheets
    /// ([`crate::timing`]), read again only when the sheets changed.
    pub fn timing_rules(&self, dom: &Dom) -> Rc<crate::timing::TimingRules> {
        let key = self.author_sheets_key(dom);
        // A `<style>` inserted in this task is registered once the loader
        // handles the DOM's resource events (after the task); the layout
        // engine styles with it already, so its rules count now, after the
        // registered sheets.
        let unregistered: Vec<(NodeId, u64)> = if dom.has_resource_events() {
            self.unregistered_style_elements(dom)
                .into_iter()
                .filter(|owner| !dom.sheet_outside_preferred_set(*owner))
                .map(|n| (n, dom.style_element_text_revision(n).unwrap_or_default()))
                .collect()
        } else {
            Vec::new()
        };
        if let Some((at, pending, rules)) = &*self.timing_rules.borrow() {
            if *at == key && *pending == unregistered {
                return rules.clone();
            }
        }
        // Each sheet's rules match the elements of its own tree (a shadow root's, or the document's).
        let mut parsed_sheets: Vec<Rc<crate::timing::ParsedSheetRules>> =
            Vec::with_capacity(self.sheets.len() + unregistered.len() + 2);
        {
            use std::hash::Hasher;
            let mut cache_guard = self.timing_sheet_cache.borrow_mut();
            if cache_guard.as_ref().is_none_or(|(vp, _, _)| *vp != self.viewport) {
                *cache_guard = Some((
                    self.viewport.clone(),
                    rustc_hash::FxHashMap::default(),
                    rustc_hash::FxHashMap::default(),
                ));
            }
            let (_, by_hash, by_owner) = cache_guard.as_mut().expect("timing_sheet_cache");
            if by_hash.len() > 256 {
                by_hash.clear();
            }
            if by_owner.len() > 256 {
                by_owner.clear();
            }
            let viewport = &self.viewport;
            let mut get_text = |scope: NodeId, text: &str| -> Rc<crate::timing::ParsedSheetRules> {
                let mut h = rustc_hash::FxHasher::default();
                h.write_usize(text.len());
                h.write(text.as_bytes());
                let key_hash = h.finish();
                by_hash
                    .entry((scope, key_hash))
                    .or_insert_with(|| Rc::new(crate::timing::TimingRules::parse_sheet_scoped(scope, text, viewport)))
                    .clone()
            };
            for sheet in &self.sheets {
                if !dom.is_connected(sheet.owner).unwrap_or(false) || Self::inactive(sheet, dom) {
                    continue;
                }
                let Ok(owner_idx) = dom.check(sheet.owner) else { continue };
                let scope = dom.id_of(dom.root_idx(owner_idx));
                match sheet.supplied_text(dom) {
                    Some(text) => parsed_sheets.push(get_text(scope, text)),
                    None => {
                        if let Some(rev) = dom.style_element_text_revision(sheet.owner) {
                            let entry = by_owner.entry((scope, sheet.owner, rev)).or_insert_with(|| {
                                let text = dom.child_text_content(sheet.owner);
                                Rc::new(crate::timing::TimingRules::parse_sheet_scoped(scope, &text, viewport))
                            });
                            parsed_sheets.push(entry.clone());
                        } else {
                            let text = dom.child_text_content(sheet.owner);
                            parsed_sheets.push(get_text(scope, &text));
                        }
                    }
                }
            }
            if let Some(text) = &self.script_fonts {
                parsed_sheets.push(get_text(self.doc, text));
            }
            for (scope, ids) in &self.adopted {
                if !dom.is_alive(*scope) || !dom.is_connected(*scope).unwrap_or(false) {
                    continue;
                }
                for text in ids.iter().filter_map(|id| self.constructed.get(id)) {
                    parsed_sheets.push(get_text(*scope, text));
                }
            }
            for &(n, rev) in &unregistered {
                let Ok(idx) = dom.check(n) else { continue };
                let scope = dom.id_of(dom.root_idx(idx));
                let entry = by_owner.entry((scope, n, rev)).or_insert_with(|| {
                    let text = dom.child_text_content(n);
                    Rc::new(crate::timing::TimingRules::parse_sheet_scoped(scope, &text, viewport))
                });
                parsed_sheets.push(entry.clone());
            }
        }
        let mut rules = crate::timing::TimingRules::from_rc_sheets(parsed_sheets);
        rules.geometry = self.external.borrow().as_ref().map(|(source, _)| Rc::downgrade(source));
        let rules = Rc::new(rules);
        *self.timing_rules.borrow_mut() = Some((key, unregistered, rules.clone()));
        rules
    }

    /// The document's HTML `<style>` elements no sheet is registered for yet, in tree order.
    fn unregistered_style_elements(&self, dom: &Dom) -> Vec<NodeId> {
        // pyro: asked on every transition/animation property read (`timing_value`) while resource
        // events wait; the walk over the document is kept per DOM version and sheet generation,
        // and across changes made only outside the document (a screenshot library styling clones).
        let (version, generation) = (dom.version(), (self.generation, self.sheets.len()));
        if let Some((v, g, list)) = self.unregistered.borrow_mut().as_mut() {
            if *g == generation && (*v == version || dom.only_detached_changes_since(*v)) {
                *v = version;
                return list.clone();
            }
        }
        if !dom.tracked_styles_overflow {
            let mut fast = Vec::new();
            let len = dom.slot_count();
            for &idx in &dom.tracked_styles {
                if idx < len && dom.slot_live(idx) {
                    let n = dom.n(idx);
                    if n.owner_doc == self.doc.idx
                        && n.is_connected()
                        && n.element().is_some_and(|e| {
                            (e.is_html() || e.name.ns == markup5ever::ns!(svg)) && e.name.local == local_name!("style")
                        })
                    {
                        let id = dom.id_of(idx);
                        if !self.sheets.iter().any(|s| s.owner == id) {
                            fast.push(id);
                            if fast.len() > 1 {
                                break;
                            }
                        }
                    }
                }
            }
            if fast.len() <= 1 {
                *self.unregistered.borrow_mut() = Some((version, generation, fast.clone()));
                return fast;
            }
        }
        // pyro: the shadow trees' `<style>` elements too (a shadow tree's `@keyframes` and rules
        // count for the same task they were inserted in, as the layout engine's styles do): the
        // plain walk does not enter shadow roots, so it is the walk only while there are none.
        let nodes: Vec<NodeId> = if dom.shadow_root_count() == 0 {
            let Ok(desc) = dom.descendants(self.doc) else { return Vec::new() };
            desc.collect()
        } else {
            let Ok(all) = dom.shadow_including_nodes(self.doc) else { return Vec::new() };
            all
        };
        let list: Vec<NodeId> = nodes
            .into_iter()
            .filter(|&n| {
                dom.node(n)
                    .ok()
                    .and_then(|n| n.element())
                    .is_some_and(|e| (e.is_html() || e.name.ns == markup5ever::ns!(svg)) && e.name.local == local_name!("style"))
                    && !self.sheets.iter().any(|s| s.owner == n)
            })
            .collect();
        *self.unregistered.borrow_mut() = Some((version, generation, list.clone()));
        list
    }

    /// `getComputedStyle` of the transition and animation properties the
    /// page's own timing reads ([`crate::timing::TimingRules::computed_value`]):
    /// the layout engine's cascade has them all `none` (its animation engine
    /// stays off). `None` for other properties.
    pub fn timing_value(&self, dom: &Dom, el: NodeId, name: &str) -> Option<String> {
        self.timing_value_for(dom, el, None, name)
    }

    /// [`Self::timing_value`] of `el`'s `pseudo` (`getComputedStyle(el, '::before')`; `None`: of
    /// `el`).
    pub fn timing_value_for(&self, dom: &Dom, el: NodeId, pseudo: Option<PseudoElement>, name: &str) -> Option<String> {
        if !(name.contains("transition") || name.contains("animation")) {
            return None;
        }
        self.owns(dom, el)?;
        // A style flush first: it registers the `<style>` sheets inserted since.
        self.engine_styled(dom)?;
        let style_of = |e: NodeId| self.stylo_style(dom, e);
        let rules = self.timing_rules(dom);
        if rules.has_containers() {
            rules.computed_value_for_in(dom, el, pseudo, name, &style_of, Some(&|id, cond| self.container_matches(id, cond)))
        } else {
            rules.computed_value_for(dom, el, pseudo, name, &style_of)
        }
    }

    /// A property the engine's Stylo does not parse ([`crate::gecko_only`]),
    /// for a connected element of this document.
    fn gecko_only_value(&self, dom: &Dom, el: NodeId, name: &str) -> Option<String> {
        self.owns(dom, el)?;
        self.engine_styled(dom)?;
        // The rules change with the sheets (or the viewport, which bumps
        // the generation the key includes), not with every DOM change.
        let key = self.author_sheets_key(dom);
        let rules = match &*self.gecko_rules.borrow() {
            Some((at, rules)) if *at == key => Some(rules.clone()),
            _ => None,
        };
        let rules = rules.unwrap_or_else(|| {
            let mut texts = Vec::new();
            self.for_each_author_sheet(dom, &mut |text| texts.push(text.to_owned()));
            let rules = crate::gecko_only::rules(texts.iter().map(String::as_str), &self.viewport);
            *self.gecko_rules.borrow_mut() = Some((key, rules.clone()));
            rules
        });
        let inline = |e: NodeId| self.inline_declared_value(dom, e, name);
        Some(crate::gecko_only::value(dom, &rules, el, name, &inline))
    }

    /// Whether any active author or constructed sheet references layout-dependent resources
    /// (`url(`, `image-set(`, `@import`, `@font-face`, `sticky`, `scroll-`, or `transition`),
    /// cached per [`StyleEngine::author_sheets_key`].
    pub fn any_author_sheet_has_layout_resource(&self, dom: &Dom) -> bool {
        let key = self.author_sheets_key(dom);
        if let Some((at, has)) = &*self.layout_resources_cache.borrow() {
            if *at == key {
                return *has;
            }
        }
        let mut found = false;
        self.for_each_author_sheet(dom, &mut |css| {
            if !found && sheet_has_layout_resource(css) {
                found = true;
            }
        });
        *self.layout_resources_cache.borrow_mut() = Some((key, found));
        found
    }

    /// Resolve an SVG DOM font or viewport unit from the element's current computed
    /// font and writing mode. A detached SVGLength uses the initial style.
    pub fn svg_relative_unit(&self, dom: &Dom, el: Option<NodeId>, unit: &str) -> f64 {
        use style::context::TreeCountingCaches;
        use style::dom::DummyElementContext;
        use style::properties::StyleBuilder;
        use style::rule_cache::RuleCacheConditions;
        use style::stylesheets::container_rule::ContainerSizeQuery;
        use style::values::computed::Context;
        use style::values::specified::length::{FontBaseSize, LengthUnit, LineHeightBase, NoCalcLength};

        let unit = LengthUnit::from_str(unit).expect("validated SVG relative length unit");
        let computed = el.and_then(|el| self.stylo_style(dom, el));
        let device = self.device();
        let style = computed.as_deref().unwrap_or_else(|| device.default_computed_values());
        let builder = StyleBuilder::for_derived_style(&device, None, style, None);
        let mut conditions = RuleCacheConditions::default();
        let mut caches = TreeCountingCaches::default();
        let context = Context::new_for_animation(
            builder, false, device.quirks_mode(), &mut conditions,
            ContainerSizeQuery::none(), &DummyElementContext, &mut caches,
        );
        let px = NoCalcLength::new(unit, 1.0).to_computed_value_with_base_size(
            &context, FontBaseSize::CurrentStyle, LineHeightBase::CurrentStyle,
        );
        f64::from(style.effective_zoom.unzoom(px.px()))
    }

    /// computedFontSize (StyleManager.zig:2002-2089): inline `font-size`
    /// declarations and `font-size` attributes up the flat tree.
    pub fn computed_font_size(&self, dom: &Dom, el: Option<NodeId>) -> f64 {
        let style = el.and_then(|e| self.stylo_style(dom, e));
        style.map_or(DEFAULT_FONT_SIZE, |s| s.get_font().font_size.computed_size().px() as f64)
    }
}

/// Whether `style` makes its element the containing block of `position:
/// fixed` descendants (and so of absolute ones), and whether it makes it one
/// of absolute descendants without that (`will-change: position`), whatever
/// its `position`: the rules Blitz lays out by
/// (`stylo_taffy::convert::containing_block_claims` and
/// `inline_containing_block_claims`, for a non-atomic inline box, to which
/// transforms and containment do not apply).
fn containing_block_claims(
    style: &style::properties::ComputedValues,
    display: style::values::specified::box_::Display,
) -> (bool, bool) {
    use style::values::computed::{Perspective, Rotate, Scale, Translate};
    use style::values::specified::box_::{Contain, WillChangeBits};
    let b = style.get_box();
    let effects = style.get_effects();
    let filtered = !effects.filter.0.is_empty() || !effects.backdrop_filter.0.is_empty();
    let absolute_only = b.will_change.bits.intersects(WillChangeBits::POSITION);
    if display.is_inline_flow() {
        return (filtered || b.will_change.bits.intersects(WillChangeBits::FIXPOS_CB_NON_SVG), absolute_only);
    }
    let fixed = !b.transform.0.is_empty()
        || !matches!(b.translate, Translate::None)
        || !matches!(b.rotate, Rotate::None)
        || !matches!(b.scale, Scale::None)
        || !matches!(b.perspective, Perspective::None)
        // (A computed `preserve-3d` too, as `stylo_taffy::convert::establishes_fixed_containing_block`.)
        || b.transform_style == style::computed_values::transform_style::T::Preserve3d
        || b.will_change.bits.intersects(
            WillChangeBits::TRANSFORM
                | WillChangeBits::PERSPECTIVE
                | WillChangeBits::FIXPOS_CB_NON_SVG
                | WillChangeBits::CONTAIN,
        )
        || b.used_containment().intersects(Contain::LAYOUT | Contain::PAINT)
        || filtered;
    (fixed, absolute_only)
}

/// The [`ComputedStyle`] of an element whose Stylo computed values are
/// `style`, below a flat-tree parent computed as `above`. Values read
/// typed; only non-initial values of the rarely set properties go through
/// their serialization.
fn derive_computed(
    style: &style::properties::ComputedValues,
    e: &crate::node::ElementData,
    above: &ComputedStyle,
) -> ComputedStyle {
    use style::values::specified::box_::{
        Display as D, Float as SFloat, Overflow as SOverflow, OverscrollBehavior, PositionProperty, TouchAction,
    };
    let b = style.get_box();
    let d = b.display;
    let display = if d == D::None {
        Display::None
    } else if d == D::Flex || d == D::InlineFlex {
        Display::Flex
    } else if d == D::Grid || d == D::InlineGrid {
        Display::Grid
    } else {
        Display::Other
    };
    let overflow = |o: SOverflow| match o {
        SOverflow::Visible => Overflow::Visible,
        SOverflow::Hidden => Overflow::Hidden,
        SOverflow::Clip => Overflow::Clip,
        _ => Overflow::Scroll,
    };
    let (ox, oy) = (overflow(b.overflow_x), overflow(b.overflow_y));
    // touch-action applies to every element but non-replaced inline boxes, table rows, columns
    // and their groups (Pointer Events 3), and to none that has no box (Chrome's StyleAdjuster).
    // The SVG elements' own `display: inline` is not such a box.
    let touch_action_applies = !(d == D::Contents
        || d == D::TableRow
        || d == D::TableRowGroup
        || d == D::TableHeaderGroup
        || d == D::TableFooterGroup
        || d == D::TableColumn
        || d == D::TableColumnGroup
        || (d == D::Inline
            && e.is_html()
            && !matches!(&*e.name.local, "img" | "video" | "audio" | "canvas" | "iframe" | "embed" | "object")));
    // A direction is denied unless a keyword of its axis allows it (`pan-x` both ways, `pan-left`
    // one way); `auto` and `manipulation` allow every pan, `none` and `pinch-zoom` none.
    let pan_denied = {
        let ta = b.touch_action;
        if !touch_action_applies || ta.intersects(TouchAction::AUTO | TouchAction::MANIPULATION) {
            0
        } else {
            let allows = |flags: TouchAction| ta.intersects(flags);
            let mut denied = 0;
            if !allows(TouchAction::PAN_X | TouchAction::PAN_LEFT) {
                denied |= TOUCH_PAN_LEFT;
            }
            if !allows(TouchAction::PAN_X | TouchAction::PAN_RIGHT) {
                denied |= TOUCH_PAN_RIGHT;
            }
            if !allows(TouchAction::PAN_Y | TouchAction::PAN_UP) {
                denied |= TOUCH_PAN_UP;
            }
            if !allows(TouchAction::PAN_Y | TouchAction::PAN_DOWN) {
                denied |= TOUCH_PAN_DOWN;
            }
            if !allows(TouchAction::PINCH_ZOOM) {
                denied |= TOUCH_PINCH_ZOOM_DENIED;
            }
            denied
        }
    };
    let overscroll =
        |o: OverscrollBehavior| matches!(o, OverscrollBehavior::Contain | OverscrollBehavior::None);
    let size = |s: &style::values::computed::Size| match s {
        style::values::generics::length::GenericSize::Auto => Length::default(),
        style::values::generics::length::GenericSize::LengthPercentage(lp) => {
            if let Some(px) = lp.0.to_length() {
                let v = px.px();
                if v < 0.0 { Length::default() } else { Length { value: v, unit: LengthUnit::Px } }
            } else if let Some(pct) = lp.0.to_percentage() {
                let v = pct.0 * 100.0;
                if v < 0.0 { Length::default() } else { Length { value: v, unit: LengthUnit::Percentage } }
            } else {
                Length::default()
            }
        }
        style::values::generics::length::GenericSize::MaxContent
        | style::values::generics::length::GenericSize::MinContent
        | style::values::generics::length::GenericSize::FitContent
        | style::values::generics::length::GenericSize::FitContentFunction(_) => {
            Length { value: 0.0, unit: LengthUnit::Content }
        }
        _ => Length::default(),
    };
    let position = style.get_position();
    let ua = if e.is_html() { ua_display_of(&e.name.local) } else { "inline" };
    let effects = style.get_effects();
    let (contains_fixed, contains_absolute_only) = containing_block_claims(style, d);
    ComputedStyle {
        display,
        block_flex_or_grid: d == D::Flex || d == D::Grid,
        // `<ruby>` and `<rt>` compute to `ruby` and `ruby-text`, inline boxes as their UA `inline`.
        author_display: d.without_ruby().to_u16() != display_keyword_bits(ua),
        visibility_hidden: style.get_inherited_box().visibility != style::computed_values::visibility::T::Visible,
        pointer_events_none: style.get_inherited_ui().pointer_events
            == style::values::specified::ui::PointerEvents::None,
        inert: style.get_inherited_ui().interactivity == style::values::specified::ui::Interactivity::Inert,
        host_inert: above.host_inert || (e.is_html() && e.attr("inert").is_some()),
        in_display_none: display == Display::None || above.in_display_none || above.content_hidden,
        content_hidden: b.slow_clone_content_visibility() == style::values::specified::box_::ContentVisibility::Hidden,
        skips_contents: {
            use style::values::specified::box_::{ContentVisibility, DisplayInside, DisplayOutside};
            let display = b.display;
            b.slow_clone_content_visibility() == ContentVisibility::Hidden
                && !display.is_contents()
                && !display.is_none()
                && !(display.outside() == DisplayOutside::Inline && display.inside() == DisplayInside::Flow)
                && display.inside() != DisplayInside::Table
                && display.outside() != DisplayOutside::InternalTable
                && !(e.is_html() && matches!(&*e.name.local, "input" | "textarea" | "select"))
        },
        in_hidden_contents: above.in_hidden_contents || above.skips_contents,
        in_opacity_zero: above.in_opacity_zero || effects.opacity == 0.0,
        overflow_x_scrolls: ox == Overflow::Scroll,
        overflow_x_clips: ox != Overflow::Visible,
        overflow_y_scrolls: oy == Overflow::Scroll,
        overflow_y_clips: oy != Overflow::Visible,
        scroll_container: matches!(ox, Overflow::Hidden | Overflow::Scroll)
            || matches!(oy, Overflow::Hidden | Overflow::Scroll),
        overscroll_x_contains: overscroll(b.overscroll_behavior_x),
        overscroll_y_contains: overscroll(b.overscroll_behavior_y),
        width: size(&position.width),
        height: size(&position.height),
        pan_denied,
        text_transform: StyleEngine::text_transform_from_computed(style),
        white_space: match style.get_inherited_text().slow_clone_white_space_collapse() {
            style::computed_values::white_space_collapse::T::Collapse => WhiteSpace::Collapse,
            style::computed_values::white_space_collapse::T::PreserveBreaks => WhiteSpace::PreserveBreaks,
            _ => WhiteSpace::Preserve,
        },
        absolutely_positioned: matches!(b.position, PositionProperty::Absolute | PositionProperty::Fixed),
        floated: b.float != SFloat::None,
        position: match b.position {
            PositionProperty::Static => Position::Static,
            PositionProperty::Relative => Position::Relative,
            PositionProperty::Absolute => Position::Absolute,
            PositionProperty::Fixed => Position::Fixed,
            PositionProperty::Sticky => Position::Sticky,
            #[allow(unreachable_patterns)]
            _ => Position::Static,
        },
        display_contents: d == D::Contents,
        atomic_inline: d == D::InlineBlock || d == D::InlineFlex || d == D::InlineGrid || d == D::InlineTable,
        table_row_or_group: d == D::TableRow
            || d == D::TableRowGroup
            || d == D::TableHeaderGroup
            || d == D::TableFooterGroup,
        box_kind: box_kind_of(d),
        z_index: match position.z_index {
            style::values::generics::position::GenericZIndex::Integer(z) => Some(z),
            style::values::generics::position::GenericZIndex::Auto => None,
        },
        transformed: !b.transform.0.is_empty()
            || !matches!(b.translate, style::values::computed::Translate::None)
            || !matches!(b.rotate, style::values::computed::Rotate::None)
            || !matches!(b.scale, style::values::computed::Scale::None)
            || !matches!(b.perspective, style::values::computed::Perspective::None)
            || !effects.filter.0.is_empty()
            || !effects.backdrop_filter.0.is_empty(),
        translucent: effects.opacity < 1.0,
        isolated: b.isolation == style::computed_values::isolation::T::Isolate,
        contains_absolute: b.position != PositionProperty::Static || contains_fixed || contains_absolute_only,
        contains_fixed,
        user_select: {
            use style::values::specified::ui::UserSelect as U;
            match style.get_ui().user_select {
                U::Auto => UserSelect::Auto,
                U::Text => UserSelect::Text,
                U::None => UserSelect::None,
                U::Contain => UserSelect::Contain,
                U::All => UserSelect::All,
            }
        },
    }
}

/// The [`BoxKind`] of a computed Stylo `display`.
fn box_kind_of(d: style::values::specified::box_::Display) -> BoxKind {
    use style::values::specified::box_::{Display as D, DisplayInside as I, DisplayOutside as O};
    if d == D::None {
        return BoxKind::None;
    }
    if d == D::Contents {
        return BoxKind::Contents;
    }
    match d.outside() {
        O::None => BoxKind::None,
        O::Inline => BoxKind::Inline,
        O::Block | O::TableCaption => BoxKind::Block,
        O::InternalTable => match d.inside() {
            I::TableCell => BoxKind::TableCell,
            I::TableRow => BoxKind::TableRow,
            I::TableColumn | I::TableColumnGroup => BoxKind::TableColumn,
            _ => BoxKind::TableRowGroup,
        },
        #[allow(unreachable_patterns)]
        _ => BoxKind::Inline,
    }
}

/// Memoized [`ComputedStyle`]s for one observation stamp: a sparse set
/// over node slots (a slot's position in `dense`, checked against the id
/// stored there), so starting over for a new stamp is O(1) and a lookup is
/// two array reads.
#[derive(Default)]
struct StyleMemo {
    /// Node slot -> index in `dense` (stale when it points past the end or
    /// at another node's entry).
    sparse: Vec<u32>,
    dense: Vec<(NodeId, ComputedStyle)>,
}

impl StyleMemo {
    fn reset(&mut self) {
        self.dense.clear();
    }

    fn get(&self, el: NodeId) -> Option<ComputedStyle> {
        let i = *self.sparse.get(el.idx as usize)? as usize;
        self.dense.get(i).filter(|(id, _)| *id == el).map(|(_, c)| *c)
    }

    fn insert(&mut self, el: NodeId, c: ComputedStyle) {
        let slot = el.idx as usize;
        if slot >= self.sparse.len() {
            self.sparse.resize(slot + 1, u32::MAX);
        }
        let i = self.sparse[slot] as usize;
        if let Some(entry) = self.dense.get_mut(i).filter(|(id, _)| *id == el) {
            entry.1 = c;
            return;
        }
        self.sparse[slot] = self.dense.len() as u32;
        self.dense.push((el, c));
    }
}

/// Whether `e` is a drop-down `<select>` (Chromium's menu list: neither
/// `multiple` nor a `size` above 1), whose children generate no boxes.
pub fn is_menu_list(e: &crate::node::ElementData) -> bool {
    e.is_html()
        && &*e.name.local == "select"
        && e.attr("multiple").is_none()
        && !e.attr("size").and_then(|s| s.trim().parse::<u32>().ok()).is_some_and(|s| s > 1)
}

pub(crate) fn is_closed_details_hidden_child(dom: &Dom, parent: NodeId, child: NodeId) -> bool {
    let Ok(pe) = dom.element(parent) else { return false };
    if !pe.is_html() || &*pe.name.local != "details" || pe.attr("open").is_some() {
        return false;
    }
    let first_summary = dom.children(parent).ok().and_then(|mut children| {
        children.find(|&id| dom.element(id).is_ok_and(|e| e.is_html() && &*e.name.local == "summary"))
    });
    first_summary != Some(child)
}

/// flatTreeParentElement (webapi/Node.zig:1756-1775): shadow content takes
/// its host. Slot assignment is not modeled (pyro-dom has no assigned-slot
/// state), so a slotted node takes its DOM parent.
pub(crate) fn flat_tree_parent_element(dom: &Dom, idx: u32) -> Option<u32> {
    if let Some(slot) = dom.assigned_slot_any(dom.id_of(idx)) {
        if let Ok(s_idx) = dom.check(slot) {
            return Some(s_idx);
        }
    }
    let p = dom.n(idx).parent;
    if p == NIL {
        return None;
    }
    match &dom.n(p).kind {
        NodeKind::Element(_) => Some(p),
        NodeKind::Fragment(f) if f.shadow.is_some() && f.host != NIL => dom.n(f.host).is_element().then_some(f.host),
        _ => None,
    }
}

/// The inheritance parent element of `el` across shadow roots and `<slot>` assignments.
pub fn flat_tree_parent_element_id(dom: &Dom, el: NodeId) -> Option<NodeId> {
    let idx = dom.check(el).ok()?;
    flat_tree_parent_element(dom, idx).map(|p| dom.id_of(p))
}

/// [`ua_display`] of an HTML element's local name, lowercased without
/// allocating when it is lowercase already (any parsed HTML name).
pub(crate) fn ua_display_of(local: &str) -> &'static str {
    if local.bytes().any(|b| b.is_ascii_uppercase()) {
        ua_display(&local.to_ascii_lowercase())
    } else {
        ua_display(local)
    }
}

/// The bits of Stylo's computed `Display` for a keyword [`ua_display`]
/// returns (`u16::MAX` for any other).
fn display_keyword_bits(keyword: &str) -> u16 {
    use style::values::specified::box_::Display as D;
    match keyword {
        "block" => D::Block.to_u16(),
        "list-item" => D::Block.to_u16() | (D::LIST_ITEM_MASK as u16),
        "table" => D::Table.to_u16(),
        "table-header-group" => D::TableHeaderGroup.to_u16(),
        "table-row-group" => D::TableRowGroup.to_u16(),
        "table-footer-group" => D::TableFooterGroup.to_u16(),
        "table-row" => D::TableRow.to_u16(),
        "table-cell" => D::TableCell.to_u16(),
        "table-caption" => D::TableCaption.to_u16(),
        "table-column-group" => D::TableColumnGroup.to_u16(),
        "table-column" => D::TableColumn.to_u16(),
        "inline-block" => D::InlineBlock.to_u16(),
        "inline" => D::Inline.to_u16(),
        _ => u16::MAX,
    }
}

/// HTML rendering section display defaults. `display: none` elements are
/// filtered earlier by `has_display_none`.
pub(crate) fn ua_display(tag: &str) -> &'static str {
    match tag {
        "html" | "body" | "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "ul" | "ol" | "dl" | "dt" | "dd"
        | "section" | "article" | "header" | "footer" | "nav" | "main" | "aside" | "form" | "fieldset" | "figure"
        | "figcaption" | "blockquote" | "pre" | "hr" | "address" | "details" | "summary" | "dialog" | "menu"
        | "legend" | "center" | "search" | "hgroup" | "optgroup" | "option" => "block",
        "li" => "list-item",
        "table" => "table",
        "thead" => "table-header-group",
        "tbody" => "table-row-group",
        "tfoot" => "table-footer-group",
        "tr" => "table-row",
        "td" | "th" => "table-cell",
        "caption" => "table-caption",
        "colgroup" => "table-column-group",
        "col" => "table-column",
        "button" | "input" | "select" | "textarea" | "meter" | "progress" => "inline-block",
        _ => "inline",
    }
}

/// Whether `owner` is an HTML `<link>` whose `rel` no longer says `stylesheet`: its sheet goes at
/// once (HTML: the link stops creating an external resource link), before the loader hears of it.
fn link_not_stylesheet(dom: &Dom, owner: NodeId) -> bool {
    dom.element(owner).is_ok_and(|e| {
        e.is_html()
            && &*e.name.local == "link"
            && (!e.attr("rel").is_some_and(|rel| rel.split_ascii_whitespace().any(|t| t.eq_ignore_ascii_case("stylesheet")))
                // pyro: a link with the `disabled` attribute has no sheet (Chrome), from the moment
                // it is set: nothing waits for the loader to drop it.
                || e.attr("disabled").is_some())
    })
}

fn sheet_has_layout_resource(css: &str) -> bool {
    let b = css.as_bytes();
    let len = b.len();
    let mut i = 0;
    while i + 4 <= len {
        match b[i] | 0x20 {
            b'u' if b[i..i + 4].eq_ignore_ascii_case(b"url(") => return true,
            b's' if (i + 6 <= len && b[i..i + 6].eq_ignore_ascii_case(b"sticky"))
                || (i + 7 <= len && b[i..i + 7].eq_ignore_ascii_case(b"scroll-")) =>
            {
                return true;
            }
            b'i' if i + 10 <= len && b[i..i + 10].eq_ignore_ascii_case(b"image-set(") => {
                return true;
            }
            b't' if i + 10 <= len && b[i..i + 10].eq_ignore_ascii_case(b"transition") => {
                return true;
            }
            _ if b[i] == b'@'
                && ((i + 7 <= len && b[i..i + 7].eq_ignore_ascii_case(b"@import"))
                    || (i + 10 <= len && b[i..i + 10].eq_ignore_ascii_case(b"@font-face"))) =>
            {
                return true;
            }
            _ => {}
        }
        i += 1;
    }
    false
}

#[cfg(test)]
mod layout_resource_tests {
    use super::*;

    #[test]
    fn detects_layout_resource_keywords_case_insensitively() {
        assert!(!sheet_has_layout_resource("body { color: red; margin: 4px; }"));
        assert!(!sheet_has_layout_resource("/* tiny */ div > span { display: flex; }"));
        assert!(sheet_has_layout_resource("div { background: URL(a.png); }"));
        assert!(sheet_has_layout_resource("div { position: Sticky; }"));
        assert!(sheet_has_layout_resource(".x { scroll-snap-type: y mandatory; }"));
        assert!(sheet_has_layout_resource("a { background-image: image-set('a.png' 1x); }"));
        assert!(sheet_has_layout_resource("@IMPORT 'x.css';"));
        assert!(sheet_has_layout_resource("@Font-Face { font-family: A; }"));
        assert!(sheet_has_layout_resource("div { Transition: opacity 1s; }"));
    }

    #[test]
    fn caches_and_invalidates_author_sheet_layout_resources() {
        let mut dom = Dom::new();
        let doc = dom.create_document(crate::node::DocumentKind::Html, "https://example.test/");
        let html = dom.create_element(doc, "html").unwrap();
        let style_el = dom.create_element(doc, "style").unwrap();
        let txt = dom.create_text(doc, "body { color: black; }").unwrap();
        dom.append_child(style_el, txt).unwrap();
        dom.append_child(html, style_el).unwrap();
        dom.append_child(doc, html).unwrap();

        let mut style = StyleEngine::new(doc);
        style.add_sheet(style_el, SheetSource::StyleElement);
        assert!(!style.any_author_sheet_has_layout_resource(&dom));
        // Second call hits cache.
        assert!(!style.any_author_sheet_has_layout_resource(&dom));

        // Mutating style text bumps text_revision and invalidates cache.
        dom.set_char_data(txt, "body { background: url(bg.png); }").unwrap();
        assert!(style.any_author_sheet_has_layout_resource(&dom));
    }
}
