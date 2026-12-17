//! `HTMLElement.innerText` / `outerText`: port of upstream's rendered-text
//! collection (`src/browser/webapi/element/Html.zig` @ 2ad38773, line
//! references below are to that file):
//! - getter: `getInnerText` (335-359), `InnerTextState` (683-742),
//!   `collectInnerText` (746-810), `handleChildElement` (814-881),
//!   `enterBlock` (884-891), `innerTextDisplay` (893-915),
//!   `isInnerTextBlockTag` (917-925, with `Element.Tag.isBlock`,
//!   webapi/Element.zig:2594-2615), `writeText` / `writeRenderedText`
//!   (936-998) with `CData.render` (webapi/CData.zig:247-302) and the
//!   length-preserving case maps `applyTextTransform` / `upperCodepoint` /
//!   `lowerCodepoint` (1000-1054);
//! - setters: `setInnerText` (361-364), `setOuterText` (366-405),
//!   `mergeTextNodes` (1056-1072), `renderedTextFragment` (1074-1096).
//!
//! Display decisions come from [`StyleEngine`]: an element's own
//! display:none, inherited `visibility: hidden`, own `text-transform`. As
//! upstream, `capitalize` is reported by getComputedStyle but not applied.
//! `white-space` comes from the computed style of each element.

use markup5ever::ns;

use crate::dom::Dom;
use crate::error::{DomError, DomErrorKind, DomResult};
use crate::node::{NodeId, NodeKind, NIL};
use crate::style::{BoxKind, CheckVisibilityOptions, StyleEngine, TextTransform, TextTransformCase, WhiteSpace};

#[derive(Copy, Clone, PartialEq, Eq)]
enum TextDisplay {
    Skip,
    Replaced,
    Inline,
    Block,
    BlockP,
    Transparent,
    TableCell,
    TableRow,
}

/// innerTextDisplay (Html.zig:893-915), by HTML local name.
fn inner_text_display(tag: &str) -> TextDisplay {
    use TextDisplay::*;
    match tag {
        "br" => Inline, // handled before this point
        "p" => BlockP,
        "td" | "th" => TableCell,
        "tr" => TableRow,
        "caption" => Block,
        // Row groups / column groups are transparent: no break of their own.
        "thead" | "tbody" | "tfoot" => Transparent,
        "col" | "colgroup" => Skip,
        "option" | "optgroup" => Block,
        // Replaced / embedded content whose subtree is not part of innerText.
        "img" | "canvas" | "iframe" | "embed" | "object" | "audio" | "video" | "input" | "textarea" => Replaced,
        // Permission elements (WICG PEPC, tentative) draw their own label, not their children
        // (WPT html/semantics/permission-element no-children-rendered).
        "geolocation" | "install" | "usermedia" | "camera" | "microphone" => Replaced,
        // Never-rendered elements (UA display:none / not parsed as content).
        "script" | "style" | "template" | "head" | "base" | "link" | "meta" | "title" | "source" | "track"
        | "param" | "area" | "datalist" | "noscript" => Skip,
        t if is_inner_text_block_tag(t) => Block,
        _ => Inline,
    }
}

/// The [`TextDisplay`] of a child whose computed `display` differs from its
/// tag's HTML default (author CSS, or blockification of a flex/grid item,
/// float or absolutely positioned box): the HTML innerText algorithm reads
/// the used display, not the tag. `p` keeps its two required line breaks,
/// replaced elements their skipped contents, and `template` / `noscript` /
/// columns stay unrendered whatever their display.
fn computed_text_display(tag: &str, by_tag: TextDisplay, kind: BoxKind) -> TextDisplay {
    use TextDisplay::*;
    match by_tag {
        Replaced | BlockP => return by_tag,
        Skip if matches!(tag, "template" | "noscript" | "col" | "colgroup") => return Skip,
        _ => {}
    }
    match kind {
        BoxKind::None | BoxKind::TableColumn => Skip,
        BoxKind::Contents | BoxKind::TableRowGroup => Transparent,
        BoxKind::Inline => Inline,
        BoxKind::Block => Block,
        BoxKind::TableCell => TableCell,
        BoxKind::TableRow => TableRow,
    }
}

/// isInnerTextBlockTag (Html.zig:917-925) + Tag.isBlock (Element.zig:2594-2615).
fn is_inner_text_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "article"
            | "aside"
            | "footer"
            | "header"
            | "main"
            | "nav"
            | "section"
            | "address"
            | "div"
            | "fieldset"
            | "figure"
            | "p"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "dl"
            | "ol"
            | "ul"
            | "blockquote"
            | "pre"
            | "table"
            | "hr"
            | "summary"
            | "details"
            | "dialog"
            | "menu"
            | "dd"
            | "dt"
            | "form"
            | "li"
    )
}

/// InnerTextState (Html.zig:683-742).
struct State<'a> {
    out: String,
    style: &'a StyleEngine,
    detached: bool,
    hidden_text: bool,
    /// Line breaks accumulated for the block, emitted lazily (max wins).
    pending_breaks: u8,
    /// Suppresses leading line breaks while nothing has been written.
    wrote_any: bool,
    /// A collapsible space is pending from a previous text run.
    pre_w: bool,
    /// Trim leading whitespace of the next text run.
    trim_left: bool,
    /// Computed white-space of the element whose text is being written.
    white_space: WhiteSpace,
    transform: TextTransform,
    /// Word-boundary tracking for `text-transform: capitalize`.
    in_word: bool,
    /// `Selection.toString`: the part of each Text node a range selects. Text nodes in no entry
    /// are outside the range (see [`Dom::rendered_range_text`]).
    clip: Option<&'a rustc_hash::FxHashMap<NodeId, String>>,
    /// `clip`: a node of the range has been met (a node outside it after that is after the range).
    range_started: bool,
    /// `clip`: the collapsible space `pre_w` owes belongs to a run that was written (not discarded).
    pending_selected: bool,
    /// `clip`: how many nodes of the range are still to be met; at 0 the range is over and
    /// nothing after it writes (not even the line break an element after it would flush).
    left: usize,
    /// Run the white space collapsing of a text without writing it (text that is laid out but not
    /// selectable keeps its effect on the spaces around it).
    discard: bool,
    in_select: bool,
    in_optgroup: bool,
    in_option: bool,
    in_svg: bool,
    in_svg_text: bool,
    turkish: bool,
    preserve_cr: bool,
}

impl State<'_> {
    /// Whether what is written now is outside what the output may hold: text that is not
    /// selected (`discard`), or anything before the range starts or after it ended.
    fn muted(&self) -> bool {
        self.discard || (self.clip.is_some() && (!self.range_started || self.left == 0))
    }

    fn require_breaks(&mut self, n: u8) {
        if n > self.pending_breaks {
            self.pending_breaks = n;
        }
    }

    fn flush_breaks(&mut self) {
        if self.pending_breaks == 0 {
            return;
        }
        if self.wrote_any && !self.muted() {
            for _ in 0..self.pending_breaks {
                self.out.push('\n');
            }
        }
        self.pending_breaks = 0;
        // A block boundary trims the whitespace on either side of it.
        self.pre_w = false;
        self.trim_left = true;
    }

    /// A literal separator (table cell tab / row newline).
    fn write_separator(&mut self, ch: char) {
        self.flush_breaks();
        self.out.push(ch);
        self.wrote_any = true;
        self.pre_w = false;
        self.trim_left = true;
    }
}

fn is_ascii_ws(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn is_all_ascii_whitespace(s: &str) -> bool {
    s.bytes().all(is_ascii_ws)
}

/// `CData.render` (CData.zig:254-302) with `trim_right = true`: collapses
/// whitespace runs to one space; returns whether `s` ends with a trimmed
/// whitespace run.
fn render_collapsed(s: &str, trim_left: bool, out: &mut String) -> bool {
    let b = s.as_bytes();
    let mut start = 0;
    let mut prev_w: Option<bool> = None;
    let mut is_w = false;
    for (i, &c) in b.iter().enumerate() {
        is_w = is_ascii_ws(c);
        let p = *prev_w.get_or_insert(is_w);
        if p == is_w {
            continue;
        }
        if is_w {
            out.push_str(&s[start..i]);
        } else if start > 0 || !trim_left {
            out.push(' ');
        }
        prev_w = Some(is_w);
        start = i;
    }
    if is_w {
        return true;
    }
    out.push_str(&s[start..]);
    false
}

fn is_turkish_locale(lang: Option<&str>) -> bool {
    lang.is_some_and(|l| {
        let primary = l.split(['-', '_']).next().unwrap_or("");
        primary.eq_ignore_ascii_case("tr") || primary.eq_ignore_ascii_case("az")
    })
}

/// Titlecase mapping for `text-transform: capitalize` (CSS Text 3 § 2.1):
/// Georgian Mkhedruli has no titlecase mapping (stays unchanged), and Unicode
/// titlecase digraphs map to their titlecase codepoint rather than uppercase.
fn titlecase_char(c: char, out: &mut String) {
    match c {
        '\u{10D0}'..='\u{10FA}' | '\u{10FD}'..='\u{10FF}' => out.push(c),
        '\u{01C4}' | '\u{01C6}' => out.push('\u{01C5}'),
        '\u{01C7}' | '\u{01C9}' => out.push('\u{01C8}'),
        '\u{01CA}' | '\u{01CC}' => out.push('\u{01CB}'),
        '\u{01F1}' | '\u{01F3}' => out.push('\u{01F2}'),
        _ => out.extend(c.to_uppercase()),
    }
}

/// Maps `c` to its full-width form (CSS Text 3 § 2.1).
fn full_width_char(c: char) -> char {
    const HALFWIDTH_KATAKANA: [char; 63] = [
        '\u{3002}', '\u{300C}', '\u{300D}', '\u{3001}', '\u{30FB}', '\u{30F2}', '\u{30A1}',
        '\u{30A3}', '\u{30A5}', '\u{30A7}', '\u{30A9}', '\u{30E3}', '\u{30E5}', '\u{30E7}',
        '\u{30C3}', '\u{30FC}', '\u{30A2}', '\u{30A4}', '\u{30A6}', '\u{30A8}', '\u{30AA}',
        '\u{30AB}', '\u{30AD}', '\u{30AF}', '\u{30B1}', '\u{30B3}', '\u{30B5}', '\u{30B7}',
        '\u{30B9}', '\u{30BB}', '\u{30BD}', '\u{30BF}', '\u{30C1}', '\u{30C4}', '\u{30C6}',
        '\u{30C8}', '\u{30CA}', '\u{30CB}', '\u{30CC}', '\u{30CD}', '\u{30CE}', '\u{30CF}',
        '\u{30D2}', '\u{30D5}', '\u{30D8}', '\u{30DB}', '\u{30DE}', '\u{30DF}', '\u{30E0}',
        '\u{30E1}', '\u{30E2}', '\u{30E4}', '\u{30E6}', '\u{30E8}', '\u{30E9}', '\u{30EA}',
        '\u{30EB}', '\u{30EC}', '\u{30ED}', '\u{30EF}', '\u{30F3}', '\u{3099}', '\u{309A}',
    ];
    let codepoint = match c {
        ' ' => 0x3000,
        '!'..='~' => c as u32 + 0xFEE0,
        '\u{A2}' => 0xFFE0,
        '\u{A3}' => 0xFFE1,
        '\u{A5}' => 0xFFE5,
        '\u{A6}' => 0xFFE4,
        '\u{AC}' => 0xFFE2,
        '\u{AF}' => 0xFFE3,
        '\u{20A9}' => 0xFFE6,
        '\u{2985}' => 0xFF5F,
        '\u{2986}' => 0xFF60,
        '\u{FF61}'..='\u{FF9F}' => return HALFWIDTH_KATAKANA[c as usize - 0xFF61],
        '\u{FFA0}' => 0x3164,
        '\u{FFA1}'..='\u{FFBE}' => c as u32 - 0xCE70,
        '\u{FFC2}'..='\u{FFC7}' => c as u32 - 0xCE73,
        '\u{FFCA}'..='\u{FFCF}' => c as u32 - 0xCE75,
        '\u{FFD2}'..='\u{FFD7}' => c as u32 - 0xCE77,
        '\u{FFDA}'..='\u{FFDC}' => c as u32 - 0xCE79,
        '\u{FFE8}' => 0x2502,
        '\u{FFE9}'..='\u{FFEC}' => c as u32 - 0xDE59,
        '\u{FFED}' => 0x25A0,
        '\u{FFEE}' => 0x25CB,
        _ => return c,
    };
    char::from_u32(codepoint).unwrap()
}

/// Maps small kana to full-size kana (CSS Text 3 § 2.1).
fn full_size_kana_char(c: char) -> char {
    const SMALL_KATAKANA_EXTENSIONS: [char; 16] = [
        '\u{30AF}', '\u{30B7}', '\u{30B9}', '\u{30C8}', '\u{30CC}', '\u{30CF}', '\u{30D2}',
        '\u{30D5}', '\u{30D8}', '\u{30DB}', '\u{30E0}', '\u{30E9}', '\u{30EA}', '\u{30EB}',
        '\u{30EC}', '\u{30ED}',
    ];
    let codepoint = match c {
        '\u{3041}' | '\u{3043}' | '\u{3045}' | '\u{3047}' | '\u{3049}' | '\u{3063}'
        | '\u{3083}' | '\u{3085}' | '\u{3087}' | '\u{308E}' | '\u{30A1}' | '\u{30A3}'
        | '\u{30A5}' | '\u{30A7}' | '\u{30A9}' | '\u{30C3}' | '\u{30E3}' | '\u{30E5}'
        | '\u{30E7}' | '\u{30EE}' => c as u32 + 1,
        '\u{3095}' => 0x304B,
        '\u{3096}' => 0x3051,
        '\u{30F5}' => 0x30AB,
        '\u{30F6}' => 0x30B1,
        '\u{31F0}'..='\u{31FF}' => return SMALL_KATAKANA_EXTENSIONS[c as usize - 0x31F0],
        '\u{FF67}'..='\u{FF6B}' => c as u32 + 10,
        '\u{FF6C}' => 0xFF94,
        '\u{FF6D}' => 0xFF95,
        '\u{FF6E}' => 0xFF96,
        '\u{FF6F}' => 0xFF82,
        '\u{1B132}' => 0x3053,
        '\u{1B150}'..='\u{1B152}' => c as u32 - 0x180C0,
        '\u{1B155}' => 0x30B3,
        '\u{1B164}'..='\u{1B167}' => c as u32 - 0x18074,
        _ => return c,
    };
    char::from_u32(codepoint).unwrap()
}

/// applyTextTransform (CSS Text 3 § 2.1: full Unicode case mapping + full-width + full-size-kana).
fn apply_text_transform(
    text: &str,
    transform: TextTransform,
    white_space: WhiteSpace,
    in_word: &mut bool,
    turkish: bool,
) -> String {
    let cased = match transform.case {
        TextTransformCase::Uppercase => {
            if !turkish {
                text.to_uppercase()
            } else {
                let mut out = String::with_capacity(text.len());
                for ch in text.chars() {
                    if ch == 'i' {
                        out.push('\u{0130}');
                    } else {
                        out.extend(ch.to_uppercase());
                    }
                }
                out
            }
        }
        TextTransformCase::Lowercase => {
            if !turkish {
                text.to_lowercase()
            } else {
                let mut out = String::with_capacity(text.len());
                for ch in text.chars() {
                    if ch == 'I' {
                        out.push('\u{0131}');
                    } else if ch == '\u{0130}' {
                        out.push('i');
                    } else {
                        out.extend(ch.to_lowercase());
                    }
                }
                out
            }
        }
        TextTransformCase::Capitalize => {
            let mut out = String::with_capacity(text.len());
            for c in text.chars() {
                if c.is_alphanumeric() {
                    if !*in_word {
                        if turkish && c == 'i' {
                            out.push('\u{0130}');
                        } else {
                            titlecase_char(c, &mut out);
                        }
                        *in_word = true;
                    } else {
                        out.push(c);
                    }
                } else if c == '_' || c == '\'' || c == '\u{2019}' {
                    out.push(c);
                } else {
                    *in_word = false;
                    out.push(c);
                }
            }
            out
        }
        TextTransformCase::None | TextTransformCase::MathAuto => text.to_owned(),
    };
    if !transform.full_width && !transform.full_size_kana {
        return cased;
    }
    let mut out = String::with_capacity(cased.len());
    for mut c in cased.chars() {
        if transform.full_width && !(white_space != WhiteSpace::Preserve && c == ' ') {
            c = full_width_char(c);
        }
        if transform.full_size_kana {
            c = full_size_kana_char(c);
        }
        out.push(c);
    }
    out
}

impl Dom {
    pub fn math_auto_text(&self, style: &StyleEngine, node: NodeId) -> Option<char> {
        let mut chars = self.char_data(node).ok()?.chars();
        let character = chars.next()?;
        if chars.next().is_some() || !self.is_connected(node).ok()? {
            return None;
        }
        let parent = self.parent_element(node).ok()??;
        (style.text_transform(self, parent) == TextTransform::MathAuto)
            .then(|| style::values::specified::text::math_auto_char(character))
    }

    /// `HTMLElement.innerText` (and `outerText`) getter: getInnerText
    /// (Html.zig:335-359). An element that isn't being rendered (no owner
    /// frame, disconnected, or in a display:none subtree) returns its
    /// `textContent`.
    pub fn inner_text(&self, style: &StyleEngine, el: NodeId) -> DomResult<String> {
        let idx = self.check(el)?;
        let Some(e) = self.n(idx).element() else { return Err(DomError::Type("not an element")) };
        let text_content = || self.text_content(el).map(Option::unwrap_or_default);
        if self.n(idx).owner_doc != style.document().idx {
            return text_content();
        }
        if !self.is_connected(el)? {
            return text_content();
        }
        // pyro: the contents `content-visibility` skips are not rendered text (CSS Contain 2
        // § 4.1): an element in them has none (`inner.innerText` is empty, as Chrome's; WPT
        // css-contain `content-visibility-029`, `-086`), though it is displayed (`display: none`
        // inside them is still not rendered at all). Its own skipped contents are left out by
        // `collect_inner_text`.
        if style.in_skipped_contents(self, el) && style.engine_displayed(self, el) != Some(false) {
            return Ok(String::new());
        }
        // `audio:not([controls])` is `display: none !important` in the UA stylesheet, so treat
        // a rendered-parent `<audio>` without `controls` as replaced (`""`) rather than falling
        // back to `textContent` (WPT `the-innertext-and-outertext-properties/getter.html`).
        let ua_hidden_audio = e.is_html()
            && &*e.name.local == "audio"
            && e.attr("controls").is_none()
            && (self.n(idx).parent == NIL
                || !style.is_hidden(self, self.id_of(self.n(idx).parent), CheckVisibilityOptions::default()));
        if !ua_hidden_audio && style.is_hidden(self, el, CheckVisibilityOptions::default()) {
            return text_content();
        }
        let mut anc = self.n(idx).parent;
        while anc != NIL {
            if let Some(ae) = self.n(anc).element() {
                if ae.is_html() && matches!(inner_text_display(&ae.name.local), TextDisplay::Replaced | TextDisplay::Skip) {
                    return text_content();
                }
            }
            anc = self.n(anc).parent;
        }
        let tag: &str = &e.name.local;
        if matches!(inner_text_display(tag), TextDisplay::Skip | TextDisplay::Replaced) {
            return Ok(String::new());
        }
        self.collect_text_from(style, el, false)
    }

    /// Plaintext insertion uses the rendered separators and whitespace of
    /// the parsed fragment, without attaching its nodes to the active page.
    pub fn plaintext_from_html(html: &str) -> DomResult<String> {
        let (dom, container, doc) = Self::inert_editing_fragment(html)?;
        dom.collect_text_from(&StyleEngine::new(doc), container, true)
    }

    /// Single-line text controls use the fragment's text nodes in tree order,
    /// including non-rendered text. Line feeds and HTML breaks become spaces.
    pub fn single_line_text_from_html(html: &str) -> DomResult<String> {
        let (dom, container, _) = Self::inert_editing_fragment(html)?;
        let mut text = String::new();
        for node in dom.descendants(container)? {
            match &dom.n(node.idx).kind {
                NodeKind::Text(data) => text.extend(data.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c })),
                NodeKind::Element(el) if el.is_html() && el.local_name() == &markup5ever::local_name!("br") => text.push(' '),
                _ => {}
            }
        }
        Ok(text)
    }

    fn inert_editing_fragment(html: &str) -> DomResult<(Self, NodeId, NodeId)> {
        let mut dom = Dom::new();
        let doc = dom.create_document(crate::node::DocumentKind::Html, "about:blank");
        let container = dom.create_element(doc, "div")?;
        let fragment = crate::parse::parse_setter_fragment(&mut dom, container, html)?;
        dom.append_child(container, fragment)?;
        Ok((dom, container, doc))
    }

    fn collect_text_from(&self, style: &StyleEngine, el: NodeId, detached: bool) -> DomResult<String> {
        let idx = self.check(el)?;
        let starts_in_word = style.computed(self, el).is_some_and(|c| c.box_kind == BoxKind::Inline) && {
            let prev = self.n(idx).prev;
            prev != NIL
                && matches!(
                    &self.n(prev).kind,
                    NodeKind::Text(t) if t.chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '\'' || c == '\u{2019}')
                )
        };
        let el_tag = self.n(idx).element().map(|e| (&e.name.ns, &*e.name.local));
        let in_select = el_tag.is_some_and(|(ns, t)| *ns == ns!(html) && t == "select");
        let mut state = State {
            detached,
            hidden_text: false,
            out: String::new(),
            style,
            pending_breaks: 0,
            wrote_any: false,
            pre_w: false,
            trim_left: true,
            white_space: style.computed(self, el).map_or(WhiteSpace::Collapse, |c| c.white_space),
            transform: style.text_transform(self, el),
            in_word: starts_in_word,
            clip: None,
            range_started: false,
            pending_selected: false,
            left: 0,
            discard: false,
            in_select,
            in_optgroup: false,
            in_option: false,
            in_svg: false,
            in_svg_text: false,
            turkish: is_turkish_locale(self.language_idx(idx).as_deref()),
            preserve_cr: false,
        };
        let mut table_saw_row = false;
        let saw_row_arg = if el_tag.is_some_and(|(ns, t)| *ns == ns!(html) && t == "table") {
            Some(&mut table_saw_row)
        } else {
            None
        };
        let start_len = state.out.len();
        self.collect_inner_text(idx, &mut state, saw_row_arg, None);
        self.apply_first_line_and_letter_transforms(el, &mut state, start_len);
        Ok(state.out)
    }

    /// `Selection.toString()`: the rendered text of the range whose Text nodes, with the part of each
    /// the range selects, are `pieces` (all of them, whatever their rendering), as the text
    /// iterator Chrome uses gives it: white space collapsed as laid out, a line break between
    /// blocks, nothing for what is not rendered (`display: none`, `visibility: hidden`, the
    /// contents `content-visibility` skips), for inert nodes, and for text `user-select: none`
    /// makes unselectable. Text that is laid out but not selectable still collapses the white space
    /// around it (`a <span user-select:none>b</span> c` reads "a  c", as Chrome's). `document` is the
    /// range's root.
    pub fn rendered_range_text(
        &self, style: &StyleEngine, document: NodeId, pieces: &rustc_hash::FxHashMap<NodeId, String>,
    ) -> DomResult<String> {
        self.rendered_range_text_with(style, document, pieces, false)
    }

    pub fn rendered_clipboard_text(
        &self, style: &StyleEngine, document: NodeId, pieces: &rustc_hash::FxHashMap<NodeId, String>,
    ) -> DomResult<String> {
        self.rendered_range_text_with(style, document, pieces, true)
    }

    fn rendered_range_text_with(
        &self,
        style: &StyleEngine,
        document: NodeId,
        pieces: &rustc_hash::FxHashMap<NodeId, String>,
        preserve_cr: bool,
    ) -> DomResult<String> {
        let Some(root) = self.document_element(document)? else { return Ok(String::new()) };
        let idx = self.check(root)?;
        let mut state = State {
            detached: false,
            hidden_text: false,
            out: String::new(),
            style,
            pending_breaks: 0,
            wrote_any: false,
            pre_w: false,
            trim_left: true,
            white_space: style.computed(self, root).map_or(WhiteSpace::Collapse, |c| c.white_space),
            transform: style.text_transform(self, root),
            in_word: false,
            clip: Some(pieces),
            range_started: false,
            pending_selected: false,
            left: pieces.len(),
            discard: false,
            in_select: false,
            in_optgroup: false,
            in_option: false,
            in_svg: false,
            in_svg_text: false,
            turkish: is_turkish_locale(self.language_idx(idx).as_deref()),
            preserve_cr,
        };
        self.collect_inner_text(idx, &mut state, None, None);
        Ok(state.out)
    }

    /// A Text node met while collecting the text of a range (`State::clip`): `whole` is its data,
    /// `clip` holds what the range selects of each node it touches.
    fn write_range_text(&self, text: u32, whole: &str, state: &mut State<'_>, clip: &rustc_hash::FxHashMap<NodeId, String>) {
        self.write_range_text_now(text, whole, state, clip);
        // (Counted after it is written: its own leading line breaks are still the range's.)
        if clip.contains_key(&self.id_of(text)) {
            state.left = state.left.saturating_sub(1);
        }
    }

    fn write_range_text_now(&self, text: u32, whole: &str, state: &mut State<'_>, clip: &rustc_hash::FxHashMap<NodeId, String>) {
        let part = clip.get(&self.id_of(text));
        if part.is_none() && state.range_started {
            // After the range: nothing more is written.
            return;
        }
        if part.is_some() {
            state.range_started = true;
        }
        let parent = self.n(text).parent;
        let selectable = part.is_some()
            && !(parent != NIL && state.style.is_inert(self, self.id_of(parent)))
            && !self.text_unselectable(state.style, text);
        if let (Some(part), true) = (part, selectable) {
            // The space an unselected run left pending is not this selection's.
            if state.pre_w && !state.pending_selected {
                state.pre_w = false;
                state.trim_left = true;
            }
            // `text-transform: math-auto` maps a text node that is one character: a range that
            // selects part of a longer node reads its characters as they are.
            let math_partial = state.transform.case == TextTransformCase::MathAuto && part.len() != whole.len();
            let transform = state.transform;
            if math_partial {
                state.transform.case = TextTransformCase::None;
            }
            write_text(part, state);
            state.transform = transform;
            state.pending_selected = true;
            return;
        }
        // Laid out but not selected (before the range, inert, `user-select: none`): the space
        // the previous selected run left pending renders before it, and it then collapses the
        // white space of what follows as it does in the layout, but nothing of it is written.
        if state.pre_w && state.pending_selected {
            if state.pending_breaks == 0 {
                state.out.push(' ');
            }
            state.pre_w = false;
            state.trim_left = true;
        }
        let (wrote_any, breaks) = (state.wrote_any, state.pending_breaks);
        state.discard = true;
        write_text(whole, state);
        state.discard = false;
        state.wrote_any = wrote_any;
        state.pending_breaks = breaks;
        state.pending_selected = false;
    }

    /// Whether the text node `text` cannot be selected: the nearest element up the tree with a
    /// `user-select` other than `auto` says `none` (`text`, `all` and `contain` select again).
    fn text_unselectable(&self, style: &StyleEngine, text: u32) -> bool {
        let mut cur = self.n(text).parent;
        while cur != NIL && self.n(cur).is_element() {
            match style.computed(self, self.id_of(cur)).map(|c| c.user_select) {
                Some(crate::style::UserSelect::None) => return true,
                Some(crate::style::UserSelect::Text | crate::style::UserSelect::All | crate::style::UserSelect::Contain) => {
                    return false;
                }
                _ => {}
            }
            cur = self.n(cur).parent;
        }
        false
    }

    /// collectInnerText (Html.zig:746-810).
    fn collect_inner_text(
        &self,
        idx: u32,
        state: &mut State<'_>,
        inherited_saw_row: Option<&mut bool>,
        precomputed: Option<crate::style::ComputedStyle>,
    ) {
        let e = self.n(idx).element().expect("element");
        let self_tag: &str = &e.name.local;
        // Inside table containers, inter-cell/row whitespace text is not rendered.
        let table_ctx = e.is_html() && matches!(self_tag, "table" | "tbody" | "thead" | "tfoot" | "tr");
        // pyro: an element that skips its contents (`content-visibility: hidden`, or `auto` while
        // it is not relevant to the user) has no rendered text in them (CSS Contain 2 § 4.1).
        if state.clip.is_some() && state.range_started && state.left == 0 {
            return;
        }
        let cs = if state.detached {
            None
        } else {
            precomputed.or_else(|| state.style.computed(self, self.id_of(idx)))
        };
        let skips_contents = match cs {
            Some(c) => c.skips_contents,
            None => !state.detached && state.style.skips_own_contents(self, self.id_of(idx)),
        };
        if skips_contents {
            self.consume_skipped_clip(idx, state);
            return;
        }
        // A closed <details> renders only its first <summary> child.
        let closed_details = self_tag == "details" && e.is_html() && e.attr("open").is_none();
        let mut summary_seen = false;
        let mut local_saw_row = false;
        let saw_row = inherited_saw_row.unwrap_or(&mut local_saw_row);
        let mut saw_cell = false;
        // The text of an invisible element isn't included, but its children
        // are still walked: they can make themselves visible again.
        let text_hidden = state.hidden_text
            || match cs {
                Some(c) => c.visibility_hidden,
                None => !state.detached && state.style.has_visibility_hidden_inherited(self, self.id_of(idx)),
            };

        let mut c = self.n(idx).first_child;
        while c != NIL {
            if state.clip.is_some() && state.range_started && state.left == 0 {
                return;
            }
            match &self.n(c).kind {
                NodeKind::Element(ce) if closed_details => {
                    if !summary_seen && ce.is_html() && &*ce.name.local == "summary" {
                        summary_seen = true;
                        self.handle_child_element(c, "summary", state, &mut saw_cell, saw_row);
                    }
                }
                NodeKind::Text(_) if closed_details => {}
                NodeKind::Element(ce) => {
                    let tag: &str = &ce.name.local;
                    if ce.name.ns == ns!(svg) {
                        if state.clip.is_some() {
                            self.handle_child_element(c, tag, state, &mut saw_cell, saw_row);
                        } else if !state.detached && !state.style.has_display_none(self, self.id_of(c)) {
                            let is_foreign = tag == "foreignObject";
                            let is_svg_text = matches!(tag, "text" | "tspan" | "textPath");
                            let is_svg_container = matches!(tag, "svg" | "g" | "a" | "switch");
                            if is_foreign || is_svg_text || is_svg_container {
                                let prev_svg = state.in_svg;
                                let prev_svg_text = state.in_svg_text;
                                state.in_svg = !is_foreign;
                                state.in_svg_text = if is_foreign {
                                    false
                                } else if is_svg_text {
                                    true
                                } else {
                                    prev_svg_text
                                };
                                self.handle_child_element(c, tag, state, &mut saw_cell, saw_row);
                                state.in_svg = prev_svg;
                                state.in_svg_text = prev_svg_text;
                            }
                        }
                    } else if state.in_select && !state.in_option {
                        let prev_svg = state.in_svg;
                        let prev_svg_text = state.in_svg_text;
                        state.in_svg = false;
                        state.in_svg_text = false;
                        if tag == "optgroup" && state.in_optgroup {
                            // Nested <optgroup> inside <select><optgroup> renders nothing.
                        } else {
                            self.handle_child_element(c, tag, state, &mut saw_cell, saw_row);
                        }
                        state.in_svg = prev_svg;
                        state.in_svg_text = prev_svg_text;
                    } else {
                        self.handle_child_element(c, tag, state, &mut saw_cell, saw_row);
                    }
                }
                NodeKind::Text(s) | NodeKind::CData(s) if state.clip.is_some() || matches!(self.n(c).kind, NodeKind::Text(_)) => {
                    // Text directly inside <select> (outside <option>) or non-text SVG elements is skipped,
                    // as is visibility:hidden text and inter-table whitespace.
                    let skip_select_text = state.in_select && !state.in_option;
                    let skip_svg_text = state.clip.is_none() && state.in_svg && !state.in_svg_text;
                    let skip = skip_select_text
                        || skip_svg_text
                        || text_hidden
                        || (table_ctx && is_all_ascii_whitespace(s));
                    if !skip {
                        match state.clip {
                            Some(clip) => self.write_range_text(c, s, state, clip),
                            None => write_text(s, state),
                        }
                    }
                }
                _ => {}
            }
            c = self.n(c).next;
        }
    }

    /// handleChildElement (Html.zig:814-881). Only the child's own
    /// display:none matters: the root's ancestors were checked already.
    fn handle_child_element(
        &self,
        idx: u32,
        tag: &str,
        state: &mut State<'_>,
        saw_cell: &mut bool,
        saw_row: &mut bool,
    ) {
        let id = self.id_of(idx);
        let inline = if state.detached {
            self.element(id).ok().and_then(|el| el.attr("style")).map(crate::style::InlineStyle::parse)
        } else {
            None
        };
        let declaration = |name| inline.as_ref().and_then(|style| style.get(name)).map(|(v, _)| v);
        let computed = if state.detached { None } else { state.style.computed(self, id) };
        let display_none = if state.detached {
            matches!(tag, "script" | "style" | "noscript" | "noframes" | "title" | "head" | "template")
                || self.element(id).ok().is_some_and(|el| el.attr("hidden").is_some())
                || declaration("display").as_deref() == Some("none")
        } else if let Some(c) = computed {
            c.display == crate::style::Display::None
        } else {
            state.style.has_display_none(self, id)
        };
        if display_none {
            self.consume_skipped_clip(idx, state);
            return;
        }
        // A select's options: their own display, not an author one.
        let in_select_descendant = state.in_select && !state.in_option && matches!(tag, "option" | "optgroup");
        if let Some(clip) = state.clip {
            // A `<br>` outside the range writes no line break.
            if tag == "br" {
                if !clip.contains_key(&id) {
                    return;
                }
                state.range_started = true;
            }
        }
        if tag == "br" {
            state.flush_breaks();
            state.out.push('\n');
            state.wrote_any = true;
            state.pre_w = false;
            state.trim_left = true;
            state.left = state.left.saturating_sub(usize::from(state.clip.is_some()));
            return;
        }
        let is_svg = self.n(idx).element().is_some_and(|e| e.name.ns == ns!(svg));
        let display = if is_svg {
            TextDisplay::Inline
        } else if state.in_select && !state.in_option && !matches!(tag, "option" | "optgroup") {
            TextDisplay::Transparent
        } else {
            match computed {
                Some(c) if c.author_display && !in_select_descendant => {
                    computed_text_display(tag, inner_text_display(tag), c.box_kind)
                }
                _ if state.detached => match declaration("display").as_deref() {
                    Some("inline" | "contents") => TextDisplay::Inline,
                    Some("block" | "flex" | "grid" | "flow-root") => TextDisplay::Block,
                    _ => inner_text_display(tag),
                },
                _ => inner_text_display(tag),
            }
        };
        if display == TextDisplay::Skip {
            self.consume_skipped_clip(idx, state);
            return;
        }
        // A block-level replaced element (`<img style=display:block>`) is a
        // block boundary with no text of its own.
        if display == TextDisplay::Replaced
            && computed.is_some_and(|c| c.author_display && c.box_kind == BoxKind::Block)
        {
            state.require_breaks(1);
            return;
        }
        // An atomic inline box (replaced element, inline-block and the like)
        // keeps the collapsible spaces on both of its sides, as Chrome's
        // rendered text does.
        let atomic_inline =
            display == TextDisplay::Replaced || computed.is_some_and(|c| c.author_display && c.atomic_inline);
        if atomic_inline {
            // The space before the box renders; its contents start afresh.
            // A replaced element writes nothing itself, so the line breaks
            // pending before it stay pending (and are dropped at the end).
            if display != TextDisplay::Replaced {
                state.flush_breaks();
            }
            if state.pre_w {
                // (Selection text:) a space after a block boundary that is still pending (a replaced
                // element does not flush the break) is at a line start, where it collapses away.
                if !state.muted() && (state.clip.is_none() || state.pending_breaks == 0) {
                    state.out.push(' ');
                }
                state.pre_w = false;
            }
            state.trim_left = true;
        }
        if display == TextDisplay::Replaced {
            state.trim_left = false;
            return;
        }
        // text-transform inherits, so a child's own value covers its subtree only.
        let parent_transform = state.transform;
        let parent_white_space = state.white_space;
        let parent_turkish = state.turkish;
        let parent_in_select = state.in_select;
        let parent_in_optgroup = state.in_optgroup;
        let parent_in_option = state.in_option;
        if !is_svg {
            match tag {
                "select" => {
                    state.in_select = true;
                    state.in_optgroup = false;
                    state.in_option = false;
                }
                "optgroup" if state.in_select => {
                    state.in_optgroup = true;
                }
                "option" if state.in_select => {
                    state.in_option = true;
                }
                _ => {}
            }
        }
        if self.n(idx).element().is_some_and(|e| e.attrs.iter().any(|a| &*a.name.local == "lang")) {
            state.turkish = is_turkish_locale(self.language_idx(idx).as_deref());
        }
        let own = computed.map_or(TextTransform::Inherit, |c| c.text_transform);
        if own != TextTransform::Inherit {
            state.transform = own;
        }
        let parent_hidden = state.hidden_text;
        state.white_space = computed.map_or(parent_white_space, |c| c.white_space);
        if state.detached {
            state.hidden_text = match declaration("visibility").as_deref() {
                Some("visible") => false,
                Some("hidden" | "collapse") => true,
                _ => parent_hidden,
            };
            state.white_space = match declaration("white-space").as_deref() {
                Some("pre" | "pre-wrap" | "break-spaces") => WhiteSpace::Preserve,
                Some("pre-line") => WhiteSpace::PreserveBreaks,
                Some("normal" | "nowrap") => WhiteSpace::Collapse,
                None if tag == "pre" => WhiteSpace::Preserve,
                _ => parent_white_space,
            };
        }
        let self_hidden = state.hidden_text
            || (!state.detached && state.style.has_visibility_hidden_inherited(self, id));
        let is_table = !is_svg && tag == "table";
        match display {
            TextDisplay::Skip | TextDisplay::Replaced => unreachable!(),
            TextDisplay::Inline | TextDisplay::Transparent if atomic_inline => {
                let saved_breaks = state.pending_breaks;
                let saved_wrote = state.wrote_any;
                state.pending_breaks = 0;
                self.collect_inner_text(idx, state, None, computed);
                state.pending_breaks = if state.wrote_any == saved_wrote { saved_breaks } else { 0 };
                // A trailing space inside the box collapses; the one after it renders.
                state.pre_w = false;
                state.trim_left = false;
            }
            TextDisplay::Transparent => {
                // Row groups (`thead`/`tbody`/`tfoot`) and `display:contents` share
                // the enclosing `<table>`'s `saw_row` state.
                self.collect_inner_text(idx, state, Some(saw_row), computed);
            }
            TextDisplay::Inline => self.collect_inner_text(idx, state, None, computed),
            TextDisplay::Block => {
                if !self_hidden {
                    state.require_breaks(1);
                }
                let start_len = state.out.len();
                let mut child_saw_row = false;
                self.collect_inner_text(idx, state, is_table.then_some(&mut child_saw_row), computed);
                self.apply_first_line_and_letter_transforms(id, state, start_len);
                if !self_hidden {
                    state.require_breaks(1);
                }
            }
            TextDisplay::BlockP => {
                if !self_hidden {
                    state.require_breaks(2);
                }
                self.collect_inner_text(idx, state, None, computed);
                if !self_hidden {
                    state.require_breaks(2);
                }
            }
            TextDisplay::TableCell => {
                if *saw_cell {
                    state.write_separator('\t');
                }
                *saw_cell = true;
                self.collect_inner_text(idx, state, None, computed);
            }
            TextDisplay::TableRow => {
                if *saw_row {
                    state.write_separator('\n');
                }
                *saw_row = true;
                self.collect_inner_text(idx, state, None, computed);
            }
        }
        state.transform = parent_transform;
        state.white_space = parent_white_space;
        state.hidden_text = parent_hidden;
        state.turkish = parent_turkish;
        state.in_select = parent_in_select;
        state.in_optgroup = parent_in_optgroup;
        state.in_option = parent_in_option;
    }

    /// renderedTextFragment (Html.zig:1074-1096): a fragment of Text nodes
    /// with one `<br>` per line break (a CR/LF pair counts once).
    pub fn rendered_text_fragment(&mut self, doc: NodeId, text: &str) -> DomResult<NodeId> {
        let frag = self.create_fragment(doc)?;
        let mut rest = text;
        loop {
            let text_end = rest.find(['\r', '\n']).unwrap_or(rest.len());
            if text_end > 0 {
                let t = self.create_text(doc, &rest[..text_end])?;
                self.append_child(frag, t)?;
            }
            rest = &rest[text_end..];
            if rest.is_empty() {
                return Ok(frag);
            }
            let break_len = if rest.starts_with("\r\n") { 2 } else { 1 };
            let br = self.create_element_ns(doc, Some("http://www.w3.org/1999/xhtml"), "br")?;
            self.append_child(frag, br)?;
            rest = &rest[break_len..];
        }
    }

    /// `innerText = text` (Html.zig:361-364).
    pub fn set_inner_text(&mut self, el: NodeId, text: &str) -> DomResult<()> {
        let doc = self.node_document(el)?;
        let frag = self.rendered_text_fragment(doc, text)?;
        self.replace_all(el, Some(frag))
    }

    /// `outerText = text` (Html.zig:366-405): replaces the element with the
    /// rendered fragment and merges it with the neighbouring Text nodes.
    pub fn set_outer_text(&mut self, el: NodeId, text: &str) -> DomResult<()> {
        let idx = self.check(el)?;
        if !self.n(idx).element().is_some_and(|e| e.is_html()) {
            return Ok(());
        }
        let p = self.n(idx).parent;
        if p == NIL {
            return Err(DomError::new(DomErrorKind::NoModificationAllowed, "element has no parent"));
        }
        let parent = self.id_of(p);
        let prev = self.opt_id(self.n(idx).prev);
        let next = self.opt_id(self.n(idx).next);
        let doc = self.node_document(el)?;
        let frag = self.rendered_text_fragment(doc, text)?;
        if self.first_child(frag)?.is_none() {
            // A fragment with no node still replaces the element with an
            // empty Text node so surrounding text can merge with it.
            let t = self.create_text(doc, "")?;
            self.append_child(frag, t)?;
        }
        self.replace_child(parent, frag, el)?;

        let first = match prev {
            Some(pv) => self.next_sibling(pv)?,
            None => self.first_child(parent)?,
        };
        let mut last = match next {
            Some(nx) => self.prev_sibling(nx)?,
            None => self.last_child(parent)?,
        };
        if let (Some(pv), Some(f)) = (prev, first) {
            if self.merge_text_nodes(pv, f)? && Some(f) == last {
                last = Some(pv);
            }
        }
        if let (Some(nx), Some(l)) = (next, last) {
            self.merge_text_nodes(l, nx)?;
        }
        Ok(())
    }

    /// mergeTextNodes (Html.zig:1056-1072).
    fn merge_text_nodes(&mut self, left: NodeId, right: NodeId) -> DomResult<bool> {
        let (l, r) = (self.check(left)?, self.check(right)?);
        let (NodeKind::Text(a), NodeKind::Text(b)) = (&self.n(l).kind, &self.n(r).kind) else { return Ok(false) };
        let merged = format!("{a}{b}");
        self.set_char_data(left, &merged)?;
        self.remove_node(right)?;
        Ok(true)
    }

    fn consume_skipped_clip(&self, idx: u32, state: &mut State<'_>) {
        let Some(clip) = state.clip else { return };
        if let Ok(ds) = self.descendants(self.id_of(idx)) {
            for d in ds {
                if clip.contains_key(&d) {
                    state.range_started = true;
                    state.left = state.left.saturating_sub(1);
                }
            }
        }
    }

    fn apply_first_line_and_letter_transforms(&self, el: NodeId, state: &mut State<'_>, start_len: usize) {
        if state.detached || state.discard || state.out.len() <= start_len {
            return;
        }
        let content_start = start_len + state.out[start_len..].bytes().take_while(|&b| b == b'\n').count();
        if content_start >= state.out.len() {
            return;
        }
        if let Some(tt) = state.style.pseudo_text_transform(self, el, crate::style::PseudoElement::FirstLine) {
            if tt != TextTransform::None && tt != state.transform {
                let line_limit = state.style.first_line_text_len(self, el).unwrap_or(usize::MAX);
                let newline_limit = state.out[content_start..].find('\n').unwrap_or(usize::MAX);
                let len = line_limit.min(newline_limit).min(state.out.len() - content_start);
                if len > 0 {
                    let mut end = content_start + len;
                    while !state.out.is_char_boundary(end) {
                        end -= 1;
                    }
                    let mut in_word = false;
                    let mapped =
                        apply_text_transform(&state.out[content_start..end], tt, state.white_space, &mut in_word, state.turkish);
                    state.out.replace_range(content_start..end, &mapped);
                }
            }
        }
        if let Some(tt) = state.style.pseudo_text_transform(self, el, crate::style::PseudoElement::FirstLetter) {
            if tt != TextTransform::None && tt != state.transform {
                let slice = &state.out[content_start..];
                let mut end_rel = 0;
                for (i, ch) in slice.char_indices() {
                    if !ch.is_whitespace() && !ch.is_ascii_punctuation() {
                        end_rel = i + ch.len_utf8();
                        break;
                    }
                }
                if end_rel > 0 {
                    let end = content_start + end_rel;
                    let mut in_word = false;
                    let mapped =
                        apply_text_transform(&state.out[content_start..end], tt, state.white_space, &mut in_word, state.turkish);
                    state.out.replace_range(content_start..end, &mapped);
                }
            }
        }
    }
}

/// writeText (Html.zig:936-956).
fn write_text(s: &str, state: &mut State<'_>) {
    if state.transform.case == TextTransformCase::MathAuto {
        let mut chars = s.chars();
        if let Some(character) = chars.next().filter(|_| chars.next().is_none()) {
            let mapped = style::values::specified::text::math_auto_char(character);
            write_rendered_text(mapped.encode_utf8(&mut [0; 4]), state);
            return;
        }
    }
    if state.transform.inherit || state.transform == TextTransform::None {
        let mark = state.out.len();
        write_rendered_text(s, state);
        for c in state.out[mark..].chars() {
            if c.is_alphanumeric() {
                state.in_word = true;
            } else if c != '_' && c != '\'' && c != '\u{2019}' {
                state.in_word = false;
            }
        }
        return;
    }
    let mark = state.out.len();
    write_rendered_text(s, state);
    let mut in_word = state.in_word;
    let mapped = apply_text_transform(&state.out[mark..], state.transform, state.white_space, &mut in_word, state.turkish);
    state.in_word = in_word;
    state.out.truncate(mark);
    state.out.push_str(&mapped);
}

/// writeRenderedText (Html.zig:958-998).
fn write_rendered_text(s: &str, state: &mut State<'_>) {
    if state.white_space == WhiteSpace::PreserveBreaks && s.contains(['\n', '\r']) {
        // Each line collapses on its own; spaces around a newline are dropped.
        let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
        for (i, line) in normalized.split('\n').enumerate() {
            if i > 0 {
                state.flush_breaks();
                if !state.discard {
                    state.out.push('\n');
                }
                state.wrote_any = true;
                state.pre_w = false;
                state.trim_left = true;
            }
            if !line.is_empty() {
                write_collapsed(line, state);
            }
        }
        return;
    }
    if state.white_space == WhiteSpace::Preserve {
        if s.is_empty() {
            return;
        }
        state.flush_breaks();
        // A collapsible space from a previous run still renders before this one.
        if state.pre_w && !state.discard {
            state.out.push(' ');
        }
        if state.preserve_cr {
            if !state.discard {
                state.out.push_str(s);
            }
        } else {
            // Preserve whitespace verbatim, normalising CR / CRLF to LF.
            let mut chars = s.chars().peekable();
            while let Some(ch) = chars.next() {
                if state.discard {
                    continue;
                }
                if ch == '\r' {
                    state.out.push('\n');
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                } else {
                    state.out.push(ch);
                }
            }
        }
        state.wrote_any = true;
        state.pre_w = false;
        state.trim_left = false;
        return;
    }
    write_collapsed(s, state);
}

fn write_collapsed(s: &str, state: &mut State<'_>) {
    if is_all_ascii_whitespace(s) {
        // A pending space stays pending across whitespace-only runs.
        state.pre_w |= state.wrote_any && !state.trim_left;
        return;
    }
    state.flush_breaks();
    // The pending space and this run's leading whitespace collapse into one.
    let trim_left = state.trim_left || state.pre_w;
    if state.pre_w && !state.discard {
        state.out.push(' ');
    }
    state.pre_w = if state.discard {
        render_collapsed(s, trim_left, &mut String::new())
    } else {
        render_collapsed(s, trim_left, &mut state.out)
    };
    state.wrote_any = true;
    state.trim_left = state.pre_w;
}
