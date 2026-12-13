//! Stylesheet text to CSSOM rules, for `CSSStyleSheet.cssRules`. Runs only
//! when a script asks: the style engine parses sheets on its own with Stylo.

use cssparser::{ParseError, Parser, ToCss, Token};

use crate::select;
pub use selectors::parser::ParseRelative;

/// `(prefix, url)` of the `@namespace` rules in scope; `""` is the default.
pub type Namespaces = Vec<(String, String)>;

pub use style::counter_style::DescriptorId as CounterDescriptor;

#[derive(Debug, Clone)]
pub struct CounterRule(style::counter_style::CounterStyleRule);

impl PartialEq for CounterRule {
    fn eq(&self, other: &Self) -> bool {
        self.0.name() == other.0.name() && self.0.descriptors() == other.0.descriptors()
    }
}

impl Eq for CounterRule {}

impl CounterRule {
    fn with_context<T>(action: impl FnOnce(&style::parser::ParserContext) -> T) -> T {
        use style::stylesheets::{CssRuleType, Origin};
        let url = crate::stylo::url_data();
        action(&style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::CounterStyle), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
        ))
    }

    pub fn text(&self) -> String {
        use style::shared_lock::{SharedRwLock, ToCssWithGuard};
        self.0.to_css_string(&SharedRwLock::new().read())
    }

    pub fn name(&self) -> String { self.0.name().0.to_string() }

    pub fn set_name(&mut self, value: &str) -> bool {
        let Ok(name) = Parser::new(value).parse_entirely(style::counter_style::parse_counter_style_name_definition) else { return false };
        if self.0.name() == &name { return false; }
        self.0.set_name(name);
        true
    }

    pub fn descriptor(&self, id: CounterDescriptor) -> String {
        let mut value = String::new();
        self.0.descriptors().get(id, &mut value).unwrap();
        value
    }

    pub fn set_descriptor(&mut self, id: CounterDescriptor, value: &str) -> bool {
        Self::with_context(|context| self.0.set_descriptor(id, context, &mut Parser::new(value)).unwrap_or(false))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyRule {
    pub name: String,
    pub syntax: String,
    pub inherits: bool,
    pub initial_value: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteRule {
    pub name: String,
    pub font_family: String,
    pub base_palette: String,
    pub override_colors: String,
    pub text: String,
}

/// The seven feature maps in CSS serialization order (`historical-forms` last).
pub const FEATURE_BLOCKS: [&str; 7] =
    ["swash", "stylistic", "ornaments", "annotation", "character-variant", "styleset", "historical-forms"];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FeatureMap {
    // Entry IDs increase across removal and clear, so a live iterator can resume after edits.
    entries: indexmap::IndexMap<String, (u64, Vec<u32>)>,
    next_id: u64,
}

impl FeatureMap {
    pub fn len(&self) -> usize { self.entries.len() }
    pub fn get(&self, key: &str) -> Option<&[u32]> { self.entries.get(key).map(|(_, v)| v.as_slice()) }
    pub fn next(&self, cursor: u64) -> Option<(u64, &str, &[u32])> {
        let entries = self.entries.as_slice();
        let pos = entries.partition_point(|_, (id, _)| *id < cursor);
        self.entries.get_index(pos).map(|(key, (id, v))| (*id + 1, key.as_str(), v.as_slice()))
    }
    pub fn set(&mut self, key: String, value: Vec<u32>) -> bool {
        if let Some((_, old)) = self.entries.get_mut(&key) {
            if *old == value { return false }
            *old = value;
        } else {
            self.entries.insert(key, (self.next_id, value));
            self.next_id += 1;
        }
        true
    }
    pub fn delete(&mut self, key: &str) -> bool { self.entries.shift_remove(key).is_some() }
    pub fn clear(&mut self) -> bool {
        let changed = !self.entries.is_empty();
        self.entries.clear();
        changed
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureRule {
    pub family: String,
    pub maps: [FeatureMap; 7],
    display: Option<String>,
}

impl FeatureRule {
    pub fn set_family(&mut self, input: &str) -> bool {
        use style::stylesheets::{font_feature_values_rule::parse_family_name_list, CssRuleType, Origin};
        use style_traits::ToCss;
        let url = crate::stylo::url_data();
        let context = style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::FontFeatureValues), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
        );
        let Ok(list) = Parser::new(input).parse_entirely(|p| parse_family_name_list(&context, p)) else { return false };
        let family = list.to_css_string();
        if family == self.family { return false }
        self.family = family;
        true
    }

    pub fn text(&self) -> String {
        use std::fmt::Write;
        let mut text = format!("@font-feature-values {} {{ ", self.family);
        if let Some(display) = &self.display { write!(text, "font-display: {display}; ").unwrap(); }
        for (name, map) in FEATURE_BLOCKS.iter().zip(&self.maps) {
            if map.entries.is_empty() { continue }
            write!(text, "@{name} {{ ").unwrap();
            for (key, (_, values)) in &map.entries {
                cssparser::serialize_identifier(key, &mut text).unwrap();
                text.push(':');
                for value in values { write!(text, " {value}").unwrap(); }
                text.push_str("; ");
            }
            text.push_str("} ");
        }
        text.push('}');
        text
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionParam {
    pub name: String,
    pub kind: String,
    pub default_value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedRule {
    Counter(CounterRule),
    Features(FeatureRule),
    ViewTransition { navigation: String, types: Vec<String>, text: String },
    Palette(PaletteRule),
    CustomMedia { name: String, query: String },
    Declarations(String),
    FunctionDeclarations(String),
    PrivateDeclarations(String),
    Function {
        name: String,
        params: Vec<FunctionParam>,
        return_type: String,
        rules: Vec<ParsedRule>,
    },
    Mixin {
        name: String,
        params: Vec<FunctionParam>,
        has_parens: bool,
        rules: Vec<ParsedRule>,
    },
    Result { rules: Vec<ParsedRule> },
    Apply {
        name: String,
        args: Vec<String>,
        has_parens: bool,
        contents: Option<Vec<ParsedRule>>,
    },
    Contents { fallback: Option<Vec<ParsedRule>> },
    Private { block: String, rules: Vec<ParsedRule> },
    Scope { start: Option<String>, end: Option<String>, rules: Vec<ParsedRule> },
    Property(PropertyRule),
    /// A style rule: serialized selector and the block's raw text.
    Style { selector: String, block: String, rules: Vec<ParsedRule> },
    /// A grouping rule: at-keyword, serialized prelude and child rules.
    Group { name: String, condition: String, rules: Vec<ParsedRule> },
    /// Any other known at-rule, kept as written. `rule_type` is `CSSRule.type`.
    Other { rule_type: u16, text: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NestingKind {
    Normal,
    Mixin,
    MixinResult,
    Private,
}

/// The rules of a stylesheet. Rules a browser would drop are dropped: invalid
/// selectors, unknown at-rules and a rule cut off before its block.
pub fn parse_rules(text: &str, namespaces: &mut Namespaces) -> Vec<ParsedRule> {
    let mut parser = Parser::new(text);
    parser.set_nested_block_limit(255);
    parse_list(&mut parser, namespaces, true, ParseRelative::No)
}

/// CSSOM "parse a CSS rule": the one rule `text` holds, `Err` when anything
/// but whitespace and comments follows it (or it holds none).
pub fn parse_one_rule(text: &str, namespaces: &mut Namespaces) -> Result<ParsedRule, ()> {
    parse_one_rule_in_scope(text, namespaces, ParseRelative::No)
}

pub fn parse_one_rule_in_scope(text: &str, namespaces: &mut Namespaces, relative: ParseRelative) -> Result<ParsedRule, ()> {
    parse_one_rule_in_context(text, namespaces, relative, NestingKind::Normal)
}

pub fn parse_one_rule_in_context(
    text: &str,
    namespaces: &mut Namespaces,
    relative: ParseRelative,
    kind: NestingKind,
) -> Result<ParsedRule, ()> {
    parse_one_rule_in(text, namespaces, relative, kind, relative == ParseRelative::ForNesting)
}

pub fn parse_one_rule_in(
    text: &str,
    namespaces: &mut Namespaces,
    relative: ParseRelative,
    kind: NestingKind,
    in_style: bool,
) -> Result<ParsedRule, ()> {
    let mut p = Parser::new(text);
    p.set_nested_block_limit(255);
    let mut rule = None;
    loop {
        let start = p.position();
        let Ok(token) = p.next_including_whitespace_and_comments().cloned() else { break };
        match token {
            Token::WhiteSpace(_) | Token::Comment(_) => continue,
            _ if rule.is_some() => return Err(()),
            Token::AtKeyword(name) => rule = Some(parse_at_rule_with(&mut p, &name, namespaces, relative, kind, in_style).ok_or(())?),
            token => {
                if matches!(kind, NestingKind::Mixin | NestingKind::Private) {
                    return Err(());
                }
                rule = Some(parse_style_rule_with(&mut p, start, &token, namespaces, relative, kind).ok_or(())?);
            }
        }
    }
    rule.ok_or(())
}

/// The serialized form of a valid selector list. Valid means what
/// `querySelector` accepts, plus the given namespace prefixes.
pub fn normalize_selector(text: &str, namespaces: &Namespaces) -> Option<String> {
    if let Ok(list) = select::parse_selectors_in(text, namespaces) {
        return Some(list.to_css_string());
    }
    crate::stylo::select::parse(text).map(|list| list.to_css_string())
}

pub fn normalize_relative_selector(text: &str, namespaces: &Namespaces, relative: ParseRelative) -> Option<String> {
    if relative == ParseRelative::No { return normalize_selector(text, namespaces); }
    let url = crate::stylo::url_data();
    let namespaces = stylo_namespaces(namespaces);
    let selector_parser = style::selector_parser::SelectorParser {
        stylesheet_origin: style::stylesheets::Origin::Author, namespaces: &namespaces, url_data: &url, for_supports_rule: false,
    };
    Some(Parser::new(text).parse_entirely(|input| selectors::SelectorList::parse(&selector_parser, input, relative)).ok()?.to_css_string())
}

fn parse_custom_no_bang(declaration: &str) -> bool {
    use style::stylesheets::{CssRuleType, Origin};
    let url = crate::stylo::url_data();
    let context = style::parser::ParserContext::new(
        Origin::Author, &url, Some(CssRuleType::Mixin), style_traits::ParsingMode::DEFAULT,
        style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
    );
    let mut input = Parser::new(declaration);
    let Ok(ident) = input.expect_ident().cloned() else { return false };
    if style::custom_properties::parse_name(&ident).is_err() { return false; }
    if input.expect_colon().is_err() { return false; }
    let Ok(v) = style::stylesheets::mixin_rule::parse_value_no_bang(&context, &mut input) else { return false };
    !v.css.is_empty() || v.preserve_whitespace
}

fn parse_list(p: &mut Parser<'_>, namespaces: &mut Namespaces, top: bool, relative: ParseRelative) -> Vec<ParsedRule> {
    parse_list_with(p, namespaces, top, relative, NestingKind::Normal, relative == ParseRelative::ForNesting)
}

fn parse_list_with(
    p: &mut Parser<'_>,
    namespaces: &mut Namespaces,
    top: bool,
    relative: ParseRelative,
    kind: NestingKind,
    in_style: bool,
) -> Vec<ParsedRule> {
    let mut rules: Vec<ParsedRule> = Vec::new();
    // `@import` and `@namespace` only count before every other rule (`@layer`
    // statements aside); later ones are dropped, as browsers drop them.
    let mut past_prologue = false;
    let mut saw_namespace = false;
    loop {
        let start = p.position();
        let Ok(token) = p.next_including_whitespace_and_comments().cloned() else { return rules };
        if relative != ParseRelative::No && matches!(token, Token::Semicolon) { continue; }
        if relative != ParseRelative::No && matches!(token, Token::Ident(_)) {
            let after_name = p.state();
            let is_custom = matches!(&token, Token::Ident(name) if name.starts_with("--"));
            let has_colon = p.expect_colon().is_ok();
            let private_decl = kind == NestingKind::Private && is_custom && !has_colon;
            if has_colon || private_decl {
                if !is_custom {
                    let value_start = p.state();
                    if p.expect_curly_bracket_block().is_ok() {
                        skip_block(p);
                    } else {
                        p.reset(&value_start);
                    }
                }
                let end = loop {
                    let before = p.position();
                    match p.next_including_whitespace_and_comments() {
                        Err(_) | Ok(Token::Semicolon) => break Some(before),
                        Ok(Token::CurlyBracketBlock) if !is_custom => break None,
                        Ok(Token::CurlyBracketBlock | Token::Function(_) | Token::ParenthesisBlock | Token::SquareBracketBlock) => skip_block(p),
                        _ => {},
                    }
                };
                if let Some(end) = end {
                    let declaration = p.slice(start..end);
                    match kind {
                        NestingKind::Private => {
                            if is_custom {
                                let pb = PrivateBlock::parse(declaration);
                                if !pb.is_empty() {
                                    let text = pb.css_text();
                                    if let Some(ParsedRule::PrivateDeclarations(prev)) = rules.last_mut() {
                                        if !prev.is_empty() { prev.push(' '); }
                                        prev.push_str(&text);
                                    } else {
                                        rules.push(ParsedRule::PrivateDeclarations(text));
                                    }
                                }
                            }
                            continue;
                        }
                        NestingKind::Mixin => {
                            if is_custom && parse_custom_no_bang(declaration) {
                                if let Some(ParsedRule::Declarations(text)) = rules.last_mut() {
                                    text.push_str(declaration);
                                    text.push(';');
                                } else {
                                    rules.push(ParsedRule::Declarations(format!("{declaration};")));
                                }
                            }
                            continue;
                        }
                        NestingKind::Normal | NestingKind::MixinResult => {
                            if crate::stylo::declarations::DeclarationBlock::parse(declaration).is_empty() { continue; }
                            if let Some(ParsedRule::Declarations(text)) = rules.last_mut() {
                                text.push_str(declaration);
                                text.push(';');
                            } else {
                                rules.push(ParsedRule::Declarations(format!("{declaration};")));
                            }
                            continue;
                        }
                    }
                }
            }
            p.reset(&after_name);
        }
        let rule = match token {
            Token::WhiteSpace(_) | Token::Comment(_) => continue,
            Token::CDO | Token::CDC if top => continue,
            Token::AtKeyword(ref name) if (name.eq_ignore_ascii_case("namespace") && (!top || past_prologue))
                || (name.eq_ignore_ascii_case("import") && (!top || past_prologue || saw_namespace)) => {
                parse_prelude_and_block(p, p.position(), |body| while body.next().is_ok() {});
                continue;
            }
            Token::AtKeyword(name) => parse_at_rule_with(p, &name, namespaces, relative, kind, in_style),
            token => {
                if matches!(kind, NestingKind::Mixin | NestingKind::Private) {
                    parse_prelude_and_block(p, start, |body| while body.next().is_ok() {});
                    continue;
                }
                parse_style_rule_with(p, start, &token, namespaces, relative, kind)
            }
        };
        let Some(rule) = rule else { continue };
        if top {
            saw_namespace |= matches!(rule, ParsedRule::Other { rule_type: 10, .. });
            let prologue = match &rule {
                ParsedRule::Other { rule_type: 3 | 10, .. } => true,
                ParsedRule::Other { rule_type: 0, text } => text.starts_with("@layer") && text.ends_with(';'),
                _ => false,
            };
            if prologue && past_prologue && matches!(rule, ParsedRule::Other { rule_type: 3 | 10, .. }) {
                continue;
            }
            past_prologue |= !prologue;
        }
        rules.push(rule);
    }
}

/// Reads up to `;`, a `{}` block or the end. Returns the prelude text and, for
/// a block, runs `block` inside it.
fn parse_prelude_and_block<'i, R>(
    p: &mut Parser<'i>,
    start: cssparser::SourcePosition,
    block: impl FnOnce(&mut Parser<'i>) -> R,
) -> (String, Option<R>) {
    loop {
        let before = p.position();
        match p.next_including_whitespace_and_comments() {
            Err(_) => return (p.slice_from(start).to_owned(), None),
            Ok(Token::Semicolon) => return (p.slice(start..before).to_owned(), None),
            Ok(Token::CurlyBracketBlock) => {
                let prelude = p.slice(start..before).to_owned();
                let result: Result<R, ParseError<()>> = p.parse_nested_block(|n| Ok(block(n)));
                return (prelude, result.ok());
            }
            // Past the closing bracket, so `before` above is a token boundary.
            Ok(Token::Function(_) | Token::ParenthesisBlock | Token::SquareBracketBlock) => skip_block(p),
            Ok(_) => {}
        }
    }
}

fn skip_block(p: &mut Parser<'_>) {
    let _: Result<(), ParseError<()>> = p.parse_nested_block(|n| {
        while n.next_including_whitespace_and_comments().is_ok() {}
        Ok(())
    });
}

/// The rest of a block's text, leaving the parser at its end.
fn raw_block(n: &mut Parser<'_>) -> String {
    let start = n.position();
    while n.next_including_whitespace_and_comments().is_ok() {}
    n.slice_from(start).to_owned()
}

pub fn keyframe_selector(text: &str) -> Option<String> {
    use style::stylesheets::{CssRuleType, Origin};
    use style::stylesheets::keyframes_rule::KeyframeSelectors;
    use style_traits::ToCss;
    let url = crate::stylo::url_data();
    let context = style::parser::ParserContext::new(
        Origin::Author,
        &url,
        Some(CssRuleType::Keyframes),
        style_traits::ParsingMode::DEFAULT,
        style::context::QuirksMode::NoQuirks,
        Default::default(),
        None,
        None,
        Default::default(),
    );
    Parser::new(text)
        .parse_entirely(|i| KeyframeSelectors::parse_with_context(&context, i))
        .ok()
        .map(|selectors| selectors.to_css_string())
}

fn read_keyframe(parser: &mut Parser<'_>) -> Option<ParsedRule> {
    let (head, body) = parse_prelude_and_block(parser, parser.position(), raw_block);
    let selector = keyframe_selector(&head)?;
    let declarations = crate::stylo::declarations::DeclarationBlock::keyframe(&body?).source_text();
    Some(ParsedRule::Other { rule_type: 8, text: format!("{selector} {{{declarations}}}") })
}

pub fn parse_one_keyframe(text: &str) -> Option<ParsedRule> {
    let mut parser = Parser::new(text);
    let rule = read_keyframe(&mut parser)?;
    parser.expect_exhausted().ok()?;
    Some(rule)
}

pub fn serialize_keyframes_name(name: &str) -> String {
    use style_traits::ToCss;
    if name.is_empty() { return "\"\"".into(); }
    style::values::KeyframesName::from_ident(name).to_css_string()
}

fn parse_style_rule_with(
    p: &mut Parser<'_>,
    start: cssparser::SourcePosition,
    first: &Token<'_>,
    namespaces: &Namespaces,
    relative: ParseRelative,
    kind: NestingKind,
) -> Option<ParsedRule> {
    match first {
        // The prelude's first token is the block: `{}` has no selector.
        Token::CurlyBracketBlock => {
            skip_block(p);
            return None;
        }
        Token::Function(_) | Token::ParenthesisBlock | Token::SquareBracketBlock => skip_block(p),
        _ => {}
    }
    // csswg-drafts#9336: a top-level rule whose prelude opens like a custom property declaration
    // (`--x:hover { }`) is dropped, not read as a rule for an element named `--x` (a nested one is a
    // declaration first, handled by `parse_list`).
    if relative == ParseRelative::No && matches!(first, Token::Ident(name) if name.starts_with("--")) {
        let state = p.state();
        let declaration_like = p.expect_colon().is_ok();
        p.reset(&state);
        if declaration_like {
            let _ = parse_prelude_and_block(p, start, raw_block);
            return None;
        }
    }
    let (prelude, block) = parse_prelude_and_block(p, start, raw_block);
    let selector = normalize_relative_selector(&prelude, namespaces, relative)?;
    let mut block = block?;
    let mut rules = Vec::new();
    if block.contains('{') || block.contains('@') {
        rules = {
            let mut inner_parser = Parser::new(&block);
            inner_parser.set_nested_block_limit(255);
            parse_list_with(&mut inner_parser, &mut namespaces.clone(), false, ParseRelative::ForNesting, kind, true)
        };
        block.clear();
        if let Some(ParsedRule::Declarations(text)) = rules.first_mut() {
            block = std::mem::take(text);
            rules.remove(0);
        }
    }
    Some(ParsedRule::Style { selector, block, rules })
}

fn parse_property_rule(prelude: &str, block: &str) -> Option<ParsedRule> {
    use style::properties_and_values::rule::{parse_property_block, PropertyRuleName};
    use style::shared_lock::{SharedRwLock, ToCssWithGuard};
    use style::stylesheets::{CssRuleType, Origin, UrlExtraData};

    let mut name_parser = Parser::new(prelude);
    let name = name_parser.expect_ident_cloned().ok()?;
    name_parser.expect_exhausted().ok()?;
    let rule_name = PropertyRuleName(style::custom_properties::parse_name(&name).ok()?.into());
    let url = UrlExtraData(style::servo_arc::Arc::new(url::Url::parse("about:blank").ok()?));
    let context = style::parser::ParserContext::new(
        Origin::Author, &url, Some(CssRuleType::Property), style_traits::ParsingMode::DEFAULT,
        style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
    );
    let mut input = Parser::new(block);
    let location = input.current_source_location();
    let rule = parse_property_block(&context, &mut input, rule_name, location).ok()?;
    let text = rule.to_css_string(&SharedRwLock::new().read());
    Some(ParsedRule::Property(PropertyRule {
        name: name.to_string(),
        syntax: rule.descriptors.syntax.as_ref()?.specified_string()?.to_owned(),
        inherits: rule.descriptors.inherits(),
        initial_value: rule.descriptors.initial_value.as_ref().map(|v| v.css_text().to_owned()),
        text,
    }))
}

fn collapse(text: &str) -> String {
    text.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

/// An `@import` prelude with its URL serialized as CSSOM does: `url("...")`.
fn import_url_form(prelude: &str) -> Option<String> {
    use style::parser::Parse;
    use style::stylesheets::{CssRuleType, Origin};
    use style_traits::ToCss as StyleToCss;
    let mut p = Parser::new(prelude);
    let mut out = if let Ok(string) = p.try_parse(|input| input.expect_string_cloned()) {
        let mut out = String::from("url(");
        cssparser::serialize_string(&string, &mut out).ok()?;
        out.push(')');
        out
    } else {
        let url = crate::stylo::url_data();
        let context = style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::Import), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
        );
        style::url::CssUrl::parse(&context, &mut p).ok()?.to_css_string()
    };
    // The layer and supports() parts as written, the media queries serialized.
    let (head, media) = import_split(prelude);
    let modifiers = head[head.len().min(p.position().byte_index())..].trim().to_owned();
    let modifiers = if head.len() >= p.position().byte_index() { modifiers } else { String::new() };
    for part in [modifiers, if media.is_empty() { String::new() } else { serialize_media_list(&media) }] {
        if !part.is_empty() {
            out.push(' ');
            out.push_str(&part);
        }
    }
    Some(out)
}

/// A `layer()` argument that names a layer: dot-separated identifiers.
pub fn valid_layer_name(inner: &str) -> bool {
    let inner = inner.trim();
    !inner.is_empty()
        && inner.split('.').all(|part| {
            !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_' || !c.is_ascii())
        })
}

/// An `@import` prelude split before its media queries: the URL, `layer`
/// and `supports()` parts, and the media query text.
pub fn import_split(prelude: &str) -> (String, String) {
    let mut p = cssparser::Parser::new(prelude);
    let mut end = p.position();
    let mut first = true;
    loop {
        let state = p.state();
        let Ok(token) = p.next().cloned() else { break };
        let keep = match &token {
            _ if first => true,
            cssparser::Token::Ident(i) => i.eq_ignore_ascii_case("layer"),
            cssparser::Token::Function(f) => f.eq_ignore_ascii_case("layer") || f.eq_ignore_ascii_case("supports"),
            _ => false,
        };
        if !keep {
            p.reset(&state);
            break;
        }
        if let cssparser::Token::Function(f) = &token {
            let inner_start = p.position();
            let _: Result<(), cssparser::ParseError<()>> = p.parse_nested_block(|n| {
                while n.next().is_ok() {}
                Ok(())
            });
            // An invalid `layer()` starts the media queries.
            let inner = p.slice_from(inner_start);
            if !first && f.eq_ignore_ascii_case("layer") && !valid_layer_name(inner.strip_suffix(')').unwrap_or(inner)) {
                p.reset(&state);
                break;
            }
        }
        first = false;
        end = p.position();
    }
    let head = prelude[..end.byte_index()].trim().to_owned();
    let media = prelude[end.byte_index()..].trim().to_owned();
    (head, media)
}



fn stylo_namespaces(namespaces: &Namespaces) -> style::stylesheets::Namespaces {
    let mut result = style::stylesheets::Namespaces::default();
    for (prefix, namespace) in namespaces {
        if prefix.is_empty() { result.default = Some(namespace.as_str().into()); }
        else { result.prefixes.insert(prefix.as_str().into(), namespace.as_str().into()); }
    }
    result
}

/// A `<supports-condition>` with each `at-rule(@name)` serialized as CSSOM does (CSS Conditional 5
/// § 2.2): the at-keyword alone between the parentheses, its name as an identifier (whitespace
/// around it gone, escapes normalised). Anything else of the text is kept as it is; an `at-rule(`
/// whose argument is no at-keyword is left too (it never parses as the condition).
fn serialize_at_rule_conditions(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut rest = 0;
    while let Some(found) = lower[rest..].find("at-rule(") {
        let open = rest + found + "at-rule(".len();
        out.push_str(&text[rest..open]);
        let mut parser = Parser::new(&text[open..]);
        let keyword = match parser.next() {
            Ok(cssparser::Token::AtKeyword(name)) => Some(name.to_string()),
            _ => None,
        };
        let closes = keyword.is_some() && matches!(parser.next(), Ok(cssparser::Token::CloseParenthesis) | Err(_));
        match (keyword, closes) {
            (Some(name), true) => {
                // (The close parenthesis stays: the text after the argument is copied as it is.)
                let mut serialized = String::from("@");
                let _ = cssparser::serialize_identifier(&name, &mut serialized);
                out.push_str(&serialized);
                let end = open + text[open..].find(')').map_or(text.len() - open, |i| i);
                rest = end;
            }
            _ => rest = open,
        }
    }
    out.push_str(&text[rest..]);
    out
}

fn parse_at_rule_with(
    p: &mut Parser<'_>,
    name: &str,
    namespaces: &mut Namespaces,
    relative: ParseRelative,
    kind: NestingKind,
    in_style: bool,
) -> Option<ParsedRule> {
    let lower = name.to_ascii_lowercase();
    let start = p.position();
    let allowed = match kind {
        NestingKind::Normal if !in_style => {
            !matches!(lower.as_str(), "result" | "apply" | "contents" | "private")
        }
        NestingKind::Normal => matches!(
            lower.as_str(),
            "media" | "supports" | "container" | "navigation" | "layer" | "scope" | "starting-style" | "apply" | "private"
        ),
        NestingKind::Mixin => matches!(
            lower.as_str(),
            "media" | "supports" | "container" | "navigation" | "result" | "apply" | "scope" | "starting-style"
        ),
        NestingKind::MixinResult => matches!(
            lower.as_str(),
            "media" | "supports" | "container" | "navigation" | "scope" | "starting-style" | "apply" | "contents"
        ),
        NestingKind::Private => matches!(lower.as_str(), "media" | "supports" | "container"),
    };
    if !allowed {
        parse_prelude_and_block(p, start, raw_block);
        return None;
    }
    if matches!(lower.as_str(), "media" | "supports") {
        let mut inner = namespaces.clone();
        let (condition, rules) = parse_prelude_and_block(p, start, |n| parse_list_with(n, &mut inner, false, relative, kind, in_style));
        let condition = if lower == "media" { serialize_media_list(&condition) } else { serialize_at_rule_conditions(&collapse(&condition)) };
        return Some(ParsedRule::Group { name: lower, condition, rules: rules? });
    }
    if lower == "navigation" {
        let mut inner = namespaces.clone();
        let (condition, rules) = parse_prelude_and_block(p, start, |n| parse_list_with(n, &mut inner, false, relative, kind, in_style));
        let condition = crate::stylo::navigation_condition(&condition)?;
        return Some(ParsedRule::Group { name: lower, condition, rules: rules? });
    }
    let (prelude, block) = parse_prelude_and_block(p, start, raw_block);
    if lower == "mixin" {
        use style::stylesheets::{CssRuleType, MixinRule, Origin};
        use style_traits::ToCss as StyleToCss;
        let block = block?;
        let url = crate::stylo::url_data();
        let context = style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::Mixin), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
        );
        let mut pre_parser = Parser::new(&prelude);
        let has_parens = prelude.contains('(');
        let pre_loc = pre_parser.current_source_location();
        let parsed = MixinRule::parse_prelude(&context, &mut pre_parser, pre_loc).ok()?;
        let params = parsed.parameters.iter().map(|param| FunctionParam {
            name: format!("--{}", param.name),
            kind: if param.syntax.is_universal() { "*".into() } else { param.syntax.to_css_string() },
            default_value: param.default.as_ref().map(|d| d.css.clone()),
        }).collect();
        let rules = parse_list_with(
            &mut Parser::new(&block),
            &mut namespaces.clone(),
            false,
            ParseRelative::ForNesting,
            NestingKind::Mixin,
            true,
        );
        return Some(ParsedRule::Mixin {
            name: parsed.name.to_string(),
            params,
            has_parens,
            rules,
        });
    }
    if lower == "result" {
        if !Parser::new(&prelude).is_exhausted() {
            return None;
        }
        let block = block?;
        let rules = parse_list_with(
            &mut Parser::new(&block),
            &mut namespaces.clone(),
            false,
            ParseRelative::ForNesting,
            NestingKind::MixinResult,
            true,
        );
        return Some(ParsedRule::Result { rules });
    }
    if lower == "apply" {
        use style::stylesheets::{ApplyRule, CssRuleType, Origin};
        let url = crate::stylo::url_data();
        let context = style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::Apply), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
        );
        let mut pre_parser = Parser::new(&prelude);
        let loc = pre_parser.current_source_location();
        let parsed = ApplyRule::parse_prelude(&context, &mut pre_parser, loc).ok()?;
        let inner_kind = if kind == NestingKind::Mixin { NestingKind::MixinResult } else { kind };
        let contents = block.map(|b| {
            parse_list_with(&mut Parser::new(&b), &mut namespaces.clone(), false, ParseRelative::ForNesting, inner_kind, true)
        });
        let args = parsed.arguments.iter().map(|a| a.css.clone()).collect();
        return Some(ParsedRule::Apply {
            name: parsed.name.to_string(),
            args,
            has_parens: parsed.has_parens,
            contents,
        });
    }
    if lower == "contents" {
        if !Parser::new(&prelude).is_exhausted() {
            return None;
        }
        let fallback = block.map(|b| {
            parse_list_with(&mut Parser::new(&b), &mut namespaces.clone(), false, ParseRelative::ForNesting, kind, in_style)
        });
        return Some(ParsedRule::Contents { fallback });
    }
    if lower == "private" {
        if !Parser::new(&prelude).is_exhausted() {
            return None;
        }
        let block_src = block?;
        let mut rules = parse_list_with(
            &mut Parser::new(&block_src),
            &mut namespaces.clone(),
            false,
            ParseRelative::ForNesting,
            NestingKind::Private,
            true,
        );
        let mut decl_text = String::new();
        if let Some(ParsedRule::PrivateDeclarations(text)) = rules.first_mut() {
            decl_text = std::mem::take(text);
            rules.remove(0);
        }
        return Some(ParsedRule::Private { block: decl_text, rules });
    }
    if block.is_some() && matches!(lower.as_str(), "namespace" | "import") { return None; }
    if lower == "counter-style" {
        let name = Parser::new(&prelude).parse_entirely(style::counter_style::parse_counter_style_name_definition).ok()?;
        let block = block?;
        let mut input = Parser::new(&block);
        let location = input.current_source_location();
        return Some(ParsedRule::Counter(CounterRule(CounterRule::with_context(|context| {
            style::counter_style::CounterStyleRule::parse_for_cssom(name, context, &mut input, location)
        }))));
    }
    if lower == "view-transition" {
        use style::shared_lock::{SharedRwLock, ToCssWithGuard};
        use style::stylesheets::{CssRuleType, Origin, ViewTransitionRule};
        use style_traits::ToCss as StyleToCss;

        Parser::new(&prelude).expect_exhausted().ok()?;
        let url = crate::stylo::url_data();
        let context = style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::ViewTransition), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
        );
        let block = block?;
        let mut input = Parser::new(&block);
        let location = input.current_source_location();
        let rule = ViewTransitionRule::parse(&context, &mut input, location);
        return Some(ParsedRule::ViewTransition {
            navigation: rule.descriptors.navigation.to_css_string(),
            types: rule.descriptors.types.iter().flat_map(|types| types.iter()).map(|ident| ident.0.to_string()).collect(),
            text: rule.to_css_string(&SharedRwLock::new().read()),
        });
    }
    if lower == "location" {
        use style::shared_lock::{SharedRwLock, ToCssWithGuard};
        use style::stylesheets::{CssRuleType, LocationRule, Origin};

        let mut input = Parser::new(&prelude);
        let ident = input.expect_ident_cloned().ok()?;
        input.expect_exhausted().ok()?;
        let name = style::values::DashedIdent::from_ident(&ident).ok()?;
        let url = crate::stylo::url_data();
        let context = style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::Location), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
        );
        let block = block?;
        let mut input = Parser::new(&block);
        let location = input.current_source_location();
        let rule = LocationRule::parse(&context, name, &mut input, location);
        return Some(ParsedRule::Other { rule_type: 0, text: rule.to_css_string(&SharedRwLock::new().read()) });
    }
    if lower == "font-palette-values" {
        use style::shared_lock::{SharedRwLock, ToCssWithGuard};
        use style::stylesheets::{CssRuleType, FontPaletteValuesRule, Origin};
        use style_traits::ToCss as StyleToCss;

        let mut input = Parser::new(&prelude);
        let ident = input.expect_ident_cloned().ok()?;
        input.expect_exhausted().ok()?;
        let name = style::values::DashedIdent::from_ident(&ident).ok()?;
        let url = crate::stylo::url_data();
        let context = style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::FontPaletteValues), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
        );
        let block = block?;
        let mut input = Parser::new(&block);
        let location = input.current_source_location();
        let rule = FontPaletteValuesRule::parse(&context, &mut input, name, location);
        return Some(ParsedRule::Palette(PaletteRule {
            name: ident.to_string(),
            font_family: if rule.family_names.is_empty() { String::new() } else { rule.family_names.to_css_string() },
            base_palette: rule.base_palette.as_ref().map(StyleToCss::to_css_string).unwrap_or_default(),
            override_colors: if rule.override_colors.is_empty() { String::new() } else { rule.override_colors.to_css_string() },
            text: rule.to_css_string(&SharedRwLock::new().read()),
        }));
    }
    if lower == "custom-media" {
        if block.is_some() {
            return None;
        }
        use style::stylesheets::{CssRuleType, Origin};
        use style_traits::ToCss as StyleToCss;

        let url = crate::stylo::url_data();
        let mut context = style::parser::ParserContext::new(
            Origin::Author,
            &url,
            Some(CssRuleType::CustomMedia),
            style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks,
            Default::default(),
            None,
            None,
            Default::default(),
        );
        let mut input = Parser::new(&prelude);
        let name = <style::values::DashedIdent as style::parser::Parse>::parse(&context, &mut input).ok()?;
        let query = if let Ok(kw) = input.try_parse(|i| -> Result<String, cssparser::ParseError<()>> {
            let ident = i.expect_ident()?.clone();
            if ident.eq_ignore_ascii_case("true") {
                Ok("true".to_owned())
            } else if ident.eq_ignore_ascii_case("false") {
                Ok("false".to_owned())
            } else {
                Err(i.new_error_for_next_token())
            }
        }) {
            input.expect_exhausted().ok()?;
            kw
        } else {
            style::media_queries::MediaList::parse(&mut context, &mut input).to_css_string()
        };
        return Some(ParsedRule::CustomMedia {
            name: name.to_css_string(),
            query,
        });
    }
    if lower == "property" {
        return parse_property_rule(&prelude, &block?);
    }
    if lower == "scope" {
        use selectors::parser::ParseRelative;
        use style::stylesheets::{scope_rule::ScopeBounds, CssRuleType, Origin};
        let url = crate::stylo::url_data();
        let context = style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::Scope), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, std::borrow::Cow::Owned(stylo_namespaces(namespaces)), None, None, Default::default(),
        );
        let bounds = Parser::new(&prelude).parse_entirely(|input| ScopeBounds::parse(&context, input, relative)).ok()?;
        let block = block?;
        let mut block_parser = Parser::new(&block);
        block_parser.set_nested_block_limit(255);
        let rules = parse_list_with(&mut block_parser, &mut namespaces.clone(), false, ParseRelative::ForScope, kind, in_style);
        return Some(ParsedRule::Scope { start: bounds.start.map(|s| s.to_css_string()), end: bounds.end.map(|s| s.to_css_string()), rules });
    }
    if lower == "container" {
        let block = block?;
        let conditions = container_conditions(&prelude)?;
        let condition = conditions.into_iter().map(|(name, query)| {
            if name.is_empty() { query } else if query.is_empty() { name } else { format!("{name} {query}") }
        }).collect::<Vec<_>>().join(", ");
        let rules = parse_list_with(&mut Parser::new(&block), &mut namespaces.clone(), false, relative, kind, in_style);
        return Some(ParsedRule::Group { name: lower, condition, rules });
    }
    if lower == "font-feature-values" {
        use style::stylesheets::{font_feature_values_rule::parse_family_name_list, CssRuleType, FontFeatureValuesRule, Origin};
        use style_traits::ToCss;
        let url = crate::stylo::url_data();
        let context = style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::FontFeatureValues), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
        );
        let families = Parser::new(&prelude).parse_entirely(|input| parse_family_name_list(&context, input)).ok()?;
        let block = block?;
        let mut input = Parser::new(&block);
        let location = input.current_source_location();
        let rule = FontFeatureValuesRule::parse(&context, &mut input, families, location);
        let mut maps: [FeatureMap; 7] = Default::default();
        for (map, entries) in maps.iter_mut().zip([rule.swash, rule.stylistic, rule.ornaments, rule.annotation]) {
            for entry in entries { map.set(entry.name.to_string(), vec![entry.value.0]); }
        }
        for entry in rule.character_variant {
            maps[4].set(entry.name.to_string(), std::iter::once(entry.value.0).chain(entry.value.1).collect());
        }
        for entry in rule.styleset { maps[5].set(entry.name.to_string(), entry.value.0); }
        for entry in rule.historical_forms { maps[6].set(entry.name.to_string(), vec![entry.value.0]); }
        return Some(ParsedRule::Features(FeatureRule {
            family: rule.family_names.to_css_string(), display: rule.font_display.map(|v| v.to_css_string()), maps,
        }));
    }
    if lower == "layer" {
        use style::parser::Parse;
        use style::stylesheets::{layer_rule::LayerName, CssRuleType, Origin, UrlExtraData};
        use style_traits::ToCss;

        let url = UrlExtraData(style::servo_arc::Arc::new(url::Url::parse("about:blank").ok()?));
        let context = style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::LayerBlock), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
        );
        let mut parser = Parser::new(&prelude);
        if let Some(block) = block {
            let condition = if parser.is_exhausted() {
                String::new()
            } else {
                parser.parse_entirely(|p| LayerName::parse(&context, p)).ok()?.to_css_string()
            };
            let rules = parse_list_with(&mut Parser::new(&block), &mut namespaces.clone(), false, relative, kind, in_style);
            return Some(ParsedRule::Group { name: lower, condition, rules });
        }
        let names = parser.parse_comma_separated(|p| LayerName::parse(&context, p)).ok()?;
        let names = names.iter().map(ToCss::to_css_string).collect::<Vec<_>>().join(", ");
        return Some(ParsedRule::Other { rule_type: 0, text: format!("@layer {names};") });
    }
    if matches!(lower.as_str(), "keyframes" | "-webkit-keyframes") {
        use style::parser::Parse;
        use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
        use style::values::KeyframesName;
        use style_traits::ToCss;

        let block = block?;
        let url = UrlExtraData(style::servo_arc::Arc::new(url::Url::parse("about:blank").ok()?));
        let context = style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::Keyframes), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
        );
        let name = Parser::new(&prelude).parse_entirely(|input| KeyframesName::parse(&context, input)).ok()?;
        let mut parser = Parser::new(&block);
        let mut rules = Vec::new();
        while !parser.is_exhausted() {
            rules.extend(read_keyframe(&mut parser));
        }
        return Some(ParsedRule::Group { name: lower, condition: name.to_css_string(), rules });
    }
    if lower == "function" {
        use style::stylesheets::{CssRuleType, FunctionRule, Origin};
        use style_traits::ToCss as StyleToCss;

        let url = crate::stylo::url_data();
        let context = style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::Function), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
        );
        let rule = FunctionRule::from_css(&context, &prelude, &block?).ok()?;
        let name = rule.name.to_string();
        let params = rule.parameters.iter().map(|p| FunctionParam {
            name: format!("--{}", p.name),
            kind: if p.syntax.is_universal() { "*".into() } else { p.syntax.to_css_string() },
            default_value: p.default.as_ref().map(|d| d.css.clone()),
        }).collect();
        let return_type = if rule.returns.is_universal() { "*".into() } else { rule.returns.to_css_string() };
        let rules = parse_function_statements(&rule.statements);
        return Some(ParsedRule::Function { name, params, return_type, rules });
    }
    if lower == "position-try" {
        let mut parser = Parser::new(&prelude);
        let ident = parser.expect_ident().ok()?.clone();
        if !ident.starts_with("--") || parser.expect_exhausted().is_err() {
            return None;
        }
        let mut text = String::from("@position-try ");
        cssparser::serialize_identifier(&ident, &mut text).ok()?;
        text.push_str(" { ");
        let descriptors = crate::stylo::declarations::DeclarationBlock::position_try(&block?).source_text();
        if !descriptors.is_empty() {
            text.push_str(&descriptors);
            text.push(' ');
        }
        text.push('}');
        return Some(ParsedRule::Other { rule_type: 0, text });
    }
    // `@starting-style` takes no prelude (css-transitions-2: `@starting-style { <rule-list> }`).
    if lower == "starting-style" {
        if !cssparser::Parser::new(&prelude).is_exhausted() { return None; }
    }
    let rule_type = match lower.as_str() {
        "import" => 3,
        "font-face" => 5,
        "page" => 6,
        "namespace" => 10,
        "starting-style" => 0,
        _ => return None,
    };
    if lower == "namespace" {
        let (prefix, url) = parse_namespace(&prelude)?;
        // CSSOM "serialize a CSS rule": `@namespace`, the prefix, `url()` with the URL as a
        // string (an unterminated string keeps its closing quote: WPT css-namespaces `syntax-013`).
        let mut text = String::from("@namespace ");
        if !prefix.is_empty() {
            cssparser::serialize_identifier(&prefix, &mut text).ok()?;
            text.push(' ');
        }
        text.push_str("url(");
        cssparser::serialize_string(&url, &mut text).ok()?;
        text.push_str(");");
        namespaces.push((prefix, url));
        return Some(ParsedRule::Other { rule_type: 10, text });
    }
    // pyro: an `@page` with an invalid page selector list (`:visited`) is dropped, and so is every
    // at-rule in its block but a margin rule (css-page-3 §4: only margin at-rules nest in `@page`).
    let (prelude, block) = if lower == "page" {
        let sel = page_selector(&prelude)?;
        (sel, block.map(|b| strip_foreign_page_rules(&b)))
    } else {
        let prelude = if lower == "import" { import_url_form(prelude.trim())? } else { collapse(&prelude) };
        (prelude, block)
    };
    // `@name prelude {block}`, without a second space when the prelude is empty.
    let head = if prelude.is_empty() { format!("@{name}") } else { format!("@{name} {prelude}") };
    let text = match block {
        // An empty descriptor block serializes as `{ }`.
        Some(block)
            if block.trim().is_empty()
                && matches!(lower.as_str(), "page" | "font-face" | "font-palette-values" | "position-try") =>
        {
            format!("{head} {{ }}")
        }
        // An empty grouping block serializes as `{\n}` (as `CSSStartingStyleRule.cssText` does in Chrome).
        Some(block) if block.trim().is_empty() && lower == "starting-style" => format!("{head} {{\n}}"),
        Some(block) => format!("{head} {{{block}}}"),
        None => format!("{head};"),
    };
    Some(ParsedRule::Other { rule_type, text })
}

/// The margin at-rule names of `@page` (CSS Paged Media 3 §4.2).
pub const PAGE_MARGIN_RULES: &[&str] = &[
    "top-left-corner", "top-left", "top-center", "top-right", "top-right-corner", "bottom-left-corner",
    "bottom-left", "bottom-center", "bottom-right", "bottom-right-corner", "left-top", "left-middle",
    "left-bottom", "right-top", "right-middle", "right-bottom",
];

/// A page selector list as `CSSPageRule.selectorText` serializes it (`name:first`, pseudo-pages
/// lowercased), or `None` when it is invalid.
pub fn page_selector(text: &str) -> Option<String> {
    use style::parser::{Parse as _, ParserContext};
    use style::stylesheets::{CssRuleType, Origin, PageSelectors};
    use style_traits::ToCss as _;
    let mut parser = Parser::new(text);
    if parser.is_exhausted() {
        return Some(String::new());
    }
    let url = crate::stylo::url_data();
    let ctx = ParserContext::new(
        Origin::Author,
        &url,
        Some(CssRuleType::Page),
        style_traits::ParsingMode::DEFAULT,
        style::context::QuirksMode::NoQuirks,
        Default::default(),
        None,
        None,
        Default::default(),
    );
    let parsed = PageSelectors::parse(&ctx, &mut parser).ok()?;
    if parser.expect_exhausted().is_err() {
        return None;
    }
    Some(parsed.to_css_string())
}

/// The end (exclusive) of the string or comment token starting at `i` of `b`, or `i` when none starts there.
fn skip_string_or_comment(b: &[u8], i: usize) -> usize {
    match b[i] {
        q @ (b'"' | b'\'') => {
            let mut j = i + 1;
            while j < b.len() && b[j] != q {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            (j + 1).min(b.len())
        }
        b'/' if b.get(i + 1) == Some(&b'*') => {
            let mut j = i + 2;
            while j + 1 < b.len() && !(b[j] == b'*' && b[j + 1] == b'/') {
                j += 1;
            }
            (j + 2).min(b.len())
        }
        _ => i,
    }
}

/// `block` (the inside of an `@page` rule) without the at-rules that are not margin rules.
fn strip_foreign_page_rules(block: &str) -> String {
    let b = block.as_bytes();
    let (mut out, mut copied, mut i) = (String::new(), 0, 0);
    while i < b.len() {
        let skipped = skip_string_or_comment(b, i);
        if skipped != i {
            i = skipped;
            continue;
        }
        if b[i] != b'@' {
            i += 1;
            continue;
        }
        let start = i;
        let name_end = b[i + 1..].iter().position(|c| !(c.is_ascii_alphanumeric() || *c == b'-' || *c == b'_')).map_or(b.len(), |n| i + 1 + n);
        // The at-rule ends at its `;` or at the `}` closing its block.
        let mut j = name_end;
        let mut depth = 0usize;
        while j < b.len() {
            let skipped = skip_string_or_comment(b, j);
            if skipped != j {
                j = skipped;
                continue;
            }
            match b[j] {
                b';' if depth == 0 => {
                    j += 1;
                    break;
                }
                b'{' => depth += 1,
                b'}' if depth > 0 => {
                    depth -= 1;
                    if depth == 0 {
                        j += 1;
                        break;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        let name = block[start + 1..name_end].to_ascii_lowercase();
        if !PAGE_MARGIN_RULES.contains(&name.as_str()) {
            out.push_str(&block[copied..start]);
            copied = j;
        }
        i = j;
    }
    out.push_str(&block[copied..]);
    out
}

/// `@namespace [prefix] "url" | url("url")`.
fn parse_namespace(prelude: &str) -> Option<(String, String)> {
    let mut p = Parser::new(prelude);
    let prefix = p.try_parse(|p| p.expect_ident().cloned()).ok();
    let url = p.expect_url_or_string().ok()?;
    p.expect_exhausted().ok()?;
    Some((prefix.map_or_else(String::new, |n| n.to_string()), url.to_string()))
}

/// CSS Syntax's decode of a style sheet's bytes: a byte order mark decides;
/// else the protocol encoding (`protocol`, the `Content-Type` charset); else
/// an `@charset "label";` the bytes start with (UTF-16 meaning UTF-8); else
/// the environment encoding, the first of `environment` that names one (the
/// referrer's: a `<link charset>`, then its document's encoding; for an
/// imported sheet the importing one's); else UTF-8. Encodings are labels, and
/// one that names none counts as absent. Returns the text, without the mark,
/// and the name of the encoding it was decoded with (the environment of the
/// sheets it imports).
pub fn decode_stylesheet<'a>(
    bytes: &'a [u8],
    protocol: Option<&str>,
    environment: &[&str],
) -> (std::borrow::Cow<'a, str>, &'static str) {
    struct EncodingRs;
    impl cssparser::EncodingSupport for EncodingRs {
        type Encoding = &'static encoding_rs::Encoding;
        fn from_label(label: &[u8]) -> Option<Self::Encoding> {
            encoding_rs::Encoding::for_label(label)
        }
        fn utf8() -> Self::Encoding {
            encoding_rs::UTF_8
        }
        fn is_utf16_be_or_le(encoding: &Self::Encoding) -> bool {
            *encoding == encoding_rs::UTF_16BE || *encoding == encoding_rs::UTF_16LE
        }
    }
    let environment = environment.iter().find_map(|label| encoding_rs::Encoding::for_label(label.trim().as_bytes()));
    let fallback = cssparser::stylesheet_encoding::<EncodingRs>(bytes, protocol.map(str::as_bytes), environment);
    // Decoding sniffs the mark first.
    let (text, used, _) = fallback.decode(bytes);
    (text, used.name())
}

/// [`decode_stylesheet`] as bytes a style sheet parser decodes as they are:
/// UTF-8 behind a byte order mark, which outranks every other source of the
/// encoding (an `@charset` the text still starts with included).
pub fn stylesheet_utf8_bytes(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len() + 3);
    bytes.extend_from_slice(b"\xEF\xBB\xBF");
    bytes.extend_from_slice(text.as_bytes());
    bytes
}

/// The URLs of the `@import` rules a style sheet starts with, as written
/// (to resolve against the sheet's URL), in order: what a browser fetches
/// for the sheet. As in CSS Cascade, an `@import` counts only before every
/// other rule except `@charset` and `@layer` statements, and one whose
/// `supports()` condition fails imports nothing; its media queries do not
/// matter (the sheet is fetched whatever they say). Reads no further than
/// the first other rule, so a sheet without imports costs a token or two.
pub fn leading_imports(text: &str) -> Vec<String> {
    leading_import_requests(text).into_iter().map(|import| import.url).collect()
}

/// pyro: an `@import`'s URL (as written) and the request URL modifiers of its `url()` (CSS
/// Values 5 § 4.5.4), which its fetch honours.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportRequest {
    pub url: String,
    /// `cross-origin()`: `anonymous` or `use-credentials`.
    pub cross_origin: Option<String>,
    /// `integrity()`: the integrity metadata.
    pub integrity: Option<String>,
    /// `referrer-policy()`: the policy keyword.
    pub referrer_policy: Option<String>,
    /// Trailing `@import` media query list, if any.
    pub media: String,
}

impl ImportRequest {
    /// Whether the import's request is made with other than the defaults.
    pub fn is_modified(&self) -> bool {
        self.cross_origin.is_some() || self.integrity.is_some() || self.referrer_policy.is_some()
    }
}

/// pyro: the key of an import's request (its absolute URL and its modifiers): the sheet a request
/// with other modifiers loaded (or failed to) is not this one's.
/// pyro: the key of an imported sheet: its request (`import_key`) under the sheet object that
/// imports it (`parent`: its owner node's identity for a top-level sheet, the parent import's own
/// key for an imported one): two sheets importing the same request (whose responses may differ,
/// their referrers do) have their own.
pub fn imported_sheet_key(parent: &str, request: &str) -> String {
    format!("{parent}\u{1}{request}")
}

/// pyro: the parent identity of a top-level sheet owned by `node` ([`imported_sheet_key`]).
pub fn sheet_owner_identity(node: crate::NodeId) -> String {
    format!("{node:?}")
}

pub fn import_key(url: &str, import: &ImportRequest) -> String {
    if !import.is_modified() {
        return url.to_owned();
    }
    format!(
        "{url} cross-origin={:?} integrity={:?} referrer-policy={:?}",
        import.cross_origin, import.integrity, import.referrer_policy
    )
}

/// pyro: the request of an `@import` rule whose prelude (what follows `@import`) is `prelude`.
pub fn import_request(prelude: &str) -> Option<ImportRequest> {
    leading_import_requests(&format!("@import {prelude};")).into_iter().next()
}

/// [`leading_imports`] with each import's request URL modifiers.
pub fn leading_import_requests(text: &str) -> Vec<ImportRequest> {
    let mut p = Parser::new(text);
    let mut urls = Vec::new();
    loop {
        let Ok(token) = p.next_including_whitespace_and_comments().cloned() else { return urls };
        match token {
            Token::WhiteSpace(_) | Token::Comment(_) | Token::CDO | Token::CDC => {}
            Token::AtKeyword(name) if name.eq_ignore_ascii_case("import") => {
                if let Some(url) = import_prelude(&mut p) {
                    urls.push(url);
                }
            }
            // Statements: `@layer a, b;` (a `@layer` block is a rule, after
            // which imports are invalid).
            Token::AtKeyword(name) if name.eq_ignore_ascii_case("charset") || name.eq_ignore_ascii_case("layer") => {
                if !statement_ends(&mut p) {
                    return urls;
                }
            }
            _ => return urls,
        }
    }
}

/// The rest of an `@import` rule: its URL, unless the rule is invalid (no
/// URL, or a block) or its `supports()` condition fails.
fn import_prelude(p: &mut Parser<'_>) -> Option<ImportRequest> {
    let url = match p.next().cloned() {
        // The rule's end (its block is skipped by the next read).
        Err(_) | Ok(Token::Semicolon | Token::CurlyBracketBlock) => return None,
        Ok(Token::UnquotedUrl(url) | Token::QuotedString(url)) => Some(ImportRequest { url: url.to_string(), ..Default::default() }),
        // pyro: `url(<string> <request-url-modifier>*)`; an invalid modifier makes the rule invalid.
        Ok(Token::Function(name)) if name.eq_ignore_ascii_case("url") => {
            let url: Result<ImportRequest, ParseError<()>> = p.parse_nested_block(|n| {
                let mut import = ImportRequest { url: n.expect_string()?.to_string(), ..Default::default() };
                while !n.is_exhausted() {
                    let name = n.expect_function()?.clone();
                    let value: String = n.parse_nested_block(|v| {
                        let value = match v.next()?.clone() {
                            Token::Ident(i) | Token::QuotedString(i) => i.to_string(),
                            _ => return Err(ParseError { kind: cssparser::ParseErrorKind::Custom(()) }),
                        };
                        Ok(value)
                    })?;
                    let slot = if name.eq_ignore_ascii_case("cross-origin") {
                        &mut import.cross_origin
                    } else if name.eq_ignore_ascii_case("integrity") {
                        &mut import.integrity
                    } else if name.eq_ignore_ascii_case("referrer-policy") {
                        &mut import.referrer_policy
                    } else {
                        return Err(ParseError { kind: cssparser::ParseErrorKind::Custom(()) });
                    };
                    if slot.replace(value).is_some() {
                        return Err(ParseError { kind: cssparser::ParseErrorKind::Custom(()) });
                    }
                }
                Ok(import)
            });
            url.ok()
        }
        _ => None,
    };
    let mut supported = true;
    let mut media_start = p.position();
    let mut saw_media = false;
    loop {
        let before = p.state();
        match p.next().cloned() {
            Err(_) | Ok(Token::Semicolon) => break,
            Ok(Token::CurlyBracketBlock) => return None,
            Ok(Token::Ident(name)) if !saw_media && name.eq_ignore_ascii_case("layer") => {
                media_start = p.position();
            }
            Ok(Token::Function(name))
                if !saw_media
                    && (name.eq_ignore_ascii_case("layer")
                        || name.eq_ignore_ascii_case("scope")) =>
            {
                let _: Result<(), ParseError<()>> = p.parse_nested_block(|n| {
                    while n.next().is_ok() {}
                    Ok(())
                });
                media_start = p.position();
            }
            Ok(Token::Function(name)) if !saw_media && name.eq_ignore_ascii_case("supports") => {
                let condition: Result<String, ParseError<()>> = p.parse_nested_block(|n| Ok(raw_block(n)));
                supported &= condition.is_ok_and(|c| crate::stylo::supports_condition(&c));
                media_start = p.position();
            }
            Ok(_) => {
                if !saw_media {
                    saw_media = true;
                    media_start = before.position();
                }
            }
        }
    }
    let media = if saw_media {
        p.slice_from(media_start).trim_end_matches(';').trim().to_owned()
    } else {
        String::new()
    };
    url.filter(|_| supported).map(|mut u| {
        u.media = media;
        u
    })
}

/// Skips a statement at-rule's prelude: true at its `;` (or the end), false
/// at a block (the parser is then past it).
fn statement_ends(p: &mut Parser<'_>) -> bool {
    loop {
        match p.next() {
            Err(_) | Ok(Token::Semicolon) => return true,
            Ok(Token::CurlyBracketBlock) => return false,
            Ok(_) => {}
        }
    }
}

/// Declaration block for `CSSFunctionDescriptors` (`result` + `--*`, no `!important`).
#[derive(Debug, Default, Clone)]
pub struct FunctionDescriptorBlock {
    declarations: Vec<(String, String)>,
}

impl FunctionDescriptorBlock {
    fn canonical_name(name: &str) -> Option<String> {
        if name.eq_ignore_ascii_case("result") {
            return Some("result".to_owned());
        }
        style::custom_properties::parse_name(name).ok().map(|_| name.to_owned())
    }

    fn set_raw(&mut self, name: String, value: String) {
        self.declarations.retain(|(n, _)| n != &name);
        self.declarations.push((name, value));
    }

    pub fn parse(text: &str) -> Self {
        use style::stylesheets::function_rule::{FunctionRule, FunctionStatement};
        use style::stylesheets::{CssRuleType, Origin};

        let url = crate::stylo::url_data();
        let context = style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::Function), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
        );
        let mut block = Self::default();
        for stmt in FunctionRule::parse_statements(&context, text) {
            match stmt {
                FunctionStatement::Local(name, val) => block.set_raw(format!("--{name}"), val.css.clone()),
                FunctionStatement::Result(val) => block.set_raw("result".to_owned(), val.css.clone()),
                _ => {}
            }
        }
        block
    }

    pub fn is_empty(&self) -> bool { self.declarations.is_empty() }
    pub fn names(&self) -> Vec<String> { self.declarations.iter().map(|(n, _)| n.clone()).collect() }

    pub fn get(&self, name: &str) -> String {
        let Some(canonical) = Self::canonical_name(name) else { return String::new() };
        self.declarations.iter().find(|(n, _)| n == &canonical).map(|(_, v)| v.clone()).unwrap_or_default()
    }

    pub fn set(&mut self, name: &str, value: &str) -> bool {
        use style::custom_properties::VariableValue;
        use style::stylesheets::{CssRuleType, Origin};

        let Some(canonical) = Self::canonical_name(name) else { return false };
        let url = crate::stylo::url_data();
        let context = style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::Function), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
        );
        let mut input = Parser::new(value);
        input.skip_whitespace();
        let Ok(parsed) = input.parse_entirely(|i| VariableValue::parse(&context, i)) else {
            return false;
        };
        if let Some(existing) = self.declarations.iter_mut().find(|(n, _)| n == &canonical) {
            existing.1 = parsed.css;
        } else {
            self.declarations.push((canonical, parsed.css));
        }
        true
    }

    pub fn remove(&mut self, name: &str) -> String {
        let Some(canonical) = Self::canonical_name(name) else { return String::new() };
        let Some(i) = self.declarations.iter().position(|(n, _)| n == &canonical) else {
            return String::new();
        };
        self.declarations.remove(i).1
    }

    pub fn css_text(&self) -> String {
        self.declarations
            .iter()
            .map(|(n, v)| {
                let mut ident = String::with_capacity(n.len());
                let _ = cssparser::serialize_identifier(n, &mut ident);
                format!("{ident}: {v};")
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn parse_function_statements(stmts: &[style::stylesheets::function_rule::FunctionStatement]) -> Vec<ParsedRule> {
    use style::stylesheets::function_rule::FunctionStatement;
    use style_traits::ToCss as StyleToCss;

    let mut rules = Vec::new();
    let mut decls = FunctionDescriptorBlock::default();
    let flush = |decls: &mut FunctionDescriptorBlock, rules: &mut Vec<ParsedRule>| {
        if !decls.is_empty() {
            rules.push(ParsedRule::FunctionDeclarations(std::mem::take(decls).css_text()));
        }
    };
    for stmt in stmts {
        match stmt {
            FunctionStatement::Local(name, val) => decls.set_raw(format!("--{name}"), val.css.clone()),
            FunctionStatement::Result(val) => decls.set_raw("result".to_owned(), val.css.clone()),
            FunctionStatement::Supports(condition, _, body) => {
                flush(&mut decls, &mut rules);
                rules.push(ParsedRule::Group {
                    name: "supports".into(),
                    condition: condition.clone(),
                    rules: parse_function_statements(body),
                });
            }
            FunctionStatement::Media(media, body) => {
                flush(&mut decls, &mut rules);
                rules.push(ParsedRule::Group {
                    name: "media".into(),
                    condition: serialize_media_list(&media.to_css_string()),
                    rules: parse_function_statements(body),
                });
            }
            FunctionStatement::Container(conds, body) => {
                flush(&mut decls, &mut rules);
                let condition = conds.iter().map(|c| c.to_css_string()).collect::<Vec<_>>().join(", ");
                rules.push(ParsedRule::Group {
                    name: "container".into(),
                    condition,
                    rules: parse_function_statements(body),
                });
            }
            FunctionStatement::Navigation(cond, body) => {
                flush(&mut decls, &mut rules);
                rules.push(ParsedRule::Group {
                    name: "navigation".into(),
                    condition: cond.to_css_string(),
                    rules: parse_function_statements(body),
                });
            }
        }
    }
    flush(&mut decls, &mut rules);
    rules
}

fn format_function_type(kind: &str) -> String {
    let bare = kind.strip_suffix(['+', '#']).unwrap_or(kind);
    let simple = Parser::new(bare)
        .parse_entirely(|i| -> Result<(), ParseError<()>> {
            match i.next()? {
                Token::Ident(_) => Ok(()),
                Token::Delim('<') => {
                    i.expect_ident()?;
                    i.expect_delim('>')?;
                    Ok(())
                }
                _ => Err(ParseError { kind: cssparser::ParseErrorKind::Custom(()) }),
            }
        })
        .is_ok();
    if simple { kind.to_owned() } else { format!("type({kind})") }
}

fn needs_curly_default(s: &str) -> bool {
    let (mut depth, mut quote) = (0usize, None);
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' { let _ = chars.next(); continue; }
            if c == q { quote = None; }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' | ';' if depth == 0 => return true,
            _ => {}
        }
    }
    false
}

/// Serializes `@function <name>(...) [returns ...]`.
pub fn format_function_head(name: &str, params: &[FunctionParam], return_type: &str) -> String {
    let mut out = String::from("@function ");
    let _ = cssparser::serialize_identifier(name, &mut out);
    out.push('(');
    for (i, p) in params.iter().enumerate() {
        if i > 0 { out.push_str(", "); }
        let _ = cssparser::serialize_identifier(&p.name, &mut out);
        if p.kind != "*" {
            out.push(' ');
            out.push_str(&format_function_type(&p.kind));
        }
        if let Some(def) = &p.default_value {
            out.push_str(": ");
            if needs_curly_default(def) {
                out.push('{');
                out.push_str(def);
                out.push('}');
            } else {
                out.push_str(def);
            }
        }
    }
    out.push(')');
    if return_type != "*" {
        out.push_str(" returns ");
        out.push_str(&format_function_type(return_type));
    }
    out
}

/// Declaration block for `CSSPrivateRule` (`--name [<type>]: <val>`, no `!important`).
#[derive(Debug, Default, Clone)]
pub struct PrivateBlock {
    block: style::stylesheets::mixin_rule::PrivateDeclarationBlock,
}

impl PrivateBlock {
    pub fn parse(text: &str) -> Self {
        use style::stylesheets::mixin_rule::PrivateDeclarationBlock;
        use style::stylesheets::{CssRuleType, Origin};

        let url = crate::stylo::url_data();
        let context = style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::Private), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
        );
        let mut block = PrivateDeclarationBlock::default();
        let mut input = Parser::new(text);
        while !input.is_exhausted() {
            let parsed = input.parse_until_before(cssparser::Delimiter::Semicolon, |i| {
                i.skip_whitespace();
                PrivateDeclarationBlock::parse_one(&context, i)
            });
            if let Ok(decl) = parsed {
                block.set(decl);
            }
            let _ = input.expect_semicolon();
        }
        Self { block }
    }

    pub fn is_valid_name(name: &str) -> bool {
        style::custom_properties::parse_name(name).is_ok()
    }

    pub fn is_empty(&self) -> bool { self.block.declarations.is_empty() }

    pub fn names(&self) -> Vec<String> {
        self.block.declarations.iter().map(|d| format!("--{}", d.name)).collect()
    }

    pub fn get(&self, name: &str) -> String {
        let Ok(parsed_name) = style::custom_properties::parse_name(name) else { return String::new() };
        self.block.declarations.iter()
            .find(|d| &*d.name == parsed_name)
            .map(|d| d.value.css.clone())
            .unwrap_or_default()
    }

    pub fn set(&mut self, name: &str, value: &str) -> bool {
        use style::properties_and_values::syntax::Descriptor;
        use style::stylesheets::mixin_rule::{parse_value_no_bang, validate_typed_value, PrivateDeclaration};
        use style::stylesheets::{CssRuleType, Origin};

        let Ok(parsed_name) = style::custom_properties::parse_name(name) else { return false };
        let url = crate::stylo::url_data();
        let context = style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::Private), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
        );
        let mut input = Parser::new(value);
        input.skip_whitespace();
        let Ok(val) = parse_value_no_bang(&context, &mut input) else { return false };
        if val.css.is_empty() && !val.preserve_whitespace {
            return false;
        }
        let atom = style::Atom::from(parsed_name);
        let syntax = self.block.declarations
            .iter()
            .find(|d| d.name == atom)
            .map(|d| d.syntax.clone())
            .unwrap_or_else(Descriptor::universal);
        if !validate_typed_value(&context, &val, &syntax) {
            return false;
        }
        self.block.set(PrivateDeclaration {
            name: atom,
            syntax,
            value: style::servo_arc::Arc::new(val),
        });
        true
    }

    pub fn remove(&mut self, name: &str) -> String {
        let Ok(parsed_name) = style::custom_properties::parse_name(name) else { return String::new() };
        let Some(pos) = self.block.declarations.iter().position(|d| &*d.name == parsed_name) else {
            return String::new();
        };
        self.block.declarations.remove(pos).value.css.clone()
    }

    pub fn css_text(&self) -> String {
        self.block.declarations
            .iter()
            .filter_map(|d| {
                let mut s = String::new();
                d.to_css_decl(&mut s).ok()?;
                s.push(';');
                Some(s)
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Serializes `@mixin <name>[(...)]`.
pub fn format_mixin_head(name: &str, params: &[FunctionParam], _has_parens: bool) -> String {
    let mut out = String::from("@mixin ");
    let _ = cssparser::serialize_identifier(name, &mut out);
    if !params.is_empty() {
        out.push('(');
        for (i, p) in params.iter().enumerate() {
            if i > 0 { out.push_str(", "); }
            let _ = cssparser::serialize_identifier(&p.name, &mut out);
            if p.kind != "*" {
                out.push(' ');
                out.push_str(&format_function_type(&p.kind));
            }
            if let Some(def) = &p.default_value {
                out.push_str(": ");
                if needs_curly_default(def) {
                    out.push('{');
                    out.push_str(def);
                    out.push('}');
                } else {
                    out.push_str(def);
                }
            }
        }
        out.push(')');
    }
    out
}

/// Serializes `@apply <name>[(args...)]`.
pub fn format_apply_head(name: &str, args: &[String], has_parens: bool) -> String {
    let mut out = String::from("@apply ");
    let _ = cssparser::serialize_identifier(name, &mut out);
    if has_parens || !args.is_empty() {
        out.push('(');
        for (i, arg) in args.iter().enumerate() {
            if i > 0 { out.push_str(", "); }
            if needs_curly_default(arg) {
                out.push('{');
                out.push_str(arg);
                out.push('}');
            } else {
                out.push_str(arg);
            }
        }
        out.push(')');
    }
    out
}

pub enum FunctionInsertError {
    Syntax,
    Hierarchy,
}

/// Parses one rule or declaration block inserted into `@function` or a conditional rule inside `@function`.
pub fn parse_one_rule_in_function(text: &str) -> Result<ParsedRule, FunctionInsertError> {
    use style::stylesheets::{
        container_rule::ContainerCondition, supports_rule::SupportsCondition, CssRuleType, FunctionRule, Origin,
    };
    use style_traits::ToCss as StyleToCss;

    let mut p = Parser::new(text);
    p.skip_whitespace();
    if let Ok(Token::AtKeyword(name)) = p.next().cloned() {
        let lower = name.to_ascii_lowercase();
        let url = crate::stylo::url_data();
        let context = style::parser::ParserContext::new(
            Origin::Author, &url, Some(CssRuleType::Function), style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks, Default::default(), None, None, Default::default(),
        );
        if matches!(lower.as_str(), "media" | "supports" | "container") {
            let start = p.position();
            let (prelude, block) = parse_prelude_and_block(&mut p, start, raw_block);
            if let Some(block) = block.filter(|_| p.is_exhausted()) {
                let condition = match lower.as_str() {
                    "supports" => Parser::new(&prelude)
                        .parse_entirely(SupportsCondition::parse)
                        .map_err(|_| FunctionInsertError::Syntax)?
                        .to_css_string(),
                    "media" => serialize_media_list(&prelude),
                    "container" => {
                        let conds = Parser::new(&prelude)
                            .parse_entirely(|i| i.parse_comma_separated(|i| ContainerCondition::parse(&context, i)))
                            .map_err(|_| FunctionInsertError::Syntax)?;
                        if conds.is_empty() { return Err(FunctionInsertError::Syntax); }
                        conds.iter().map(|c| c.to_css_string()).collect::<Vec<_>>().join(", ")
                    }
                    _ => unreachable!(),
                };
                let rules = parse_function_statements(&FunctionRule::parse_statements(&context, &block));
                return Ok(ParsedRule::Group { name: lower, condition, rules });
            }
        }
        return Err(if parse_one_rule(text, &mut Vec::new()).is_ok() {
            FunctionInsertError::Hierarchy
        } else {
            FunctionInsertError::Syntax
        });
    }
    if parse_one_rule(text, &mut Vec::new()).is_ok() {
        return Err(FunctionInsertError::Hierarchy);
    }
    let block = FunctionDescriptorBlock::parse(text);
    if block.is_empty() {
        return Err(FunctionInsertError::Syntax);
    }
    Ok(ParsedRule::FunctionDeclarations(block.css_text()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An `@import` whose `url()` has request URL modifiers is an import (CSS Values 5 § 4.5.4),
    /// with them: the scanner dropped it, so CSSOM never had its sheet. An unknown or repeated
    /// modifier makes the rule invalid.
    #[test]
    fn imports_keep_their_request_url_modifiers() {
        let imports = leading_import_requests(
            "@import url(\"a.css\" cross-origin(anonymous) integrity(\"sha256-x\") referrer-policy(no-referrer));\
             @import url(\"b.css\" bogus(x));\
             @import url(\"c.css\" integrity(\"x\") integrity(\"y\"));\
             @import \"d.css\";",
        );
        assert_eq!(
            imports,
            vec![
                ImportRequest {
                    url: "a.css".into(),
                    cross_origin: Some("anonymous".into()),
                    integrity: Some("sha256-x".into()),
                    referrer_policy: Some("no-referrer".into()),
                    ..Default::default()
                },
                ImportRequest { url: "d.css".into(), ..Default::default() },
            ]
        );
        assert_eq!(leading_imports("@import url(\"a.css\" cross-origin(anonymous));"), vec!["a.css".to_owned()]);
    }

    fn style(selector: &str, block: &str) -> ParsedRule {
        ParsedRule::Style { selector: selector.into(), block: block.into(), rules: Vec::new() }
    }

    #[test]
    fn feature_value_rules_drop_invalid_entries_and_merge_named_values() {
        let parse = |source| parse_one_rule(source, &mut Namespaces::new());
        assert!(parse("@font-feature-values serif { }").is_err());
        assert!(parse("@font-feature-values Demo;").is_err());
        let ParsedRule::Features(rule) = parse("@font-feature-values Demo { @styleset { first: 1; bad: -1; second: 2; } font-display: swap; @styleset { first: 3; } }").unwrap() else { panic!() };
        assert_eq!(rule.text(), "@font-feature-values Demo { font-display: swap; @styleset { first: 3; second: 2; } }");
    }

    /// CSS Syntax's order (WPT css/CSS2/syntax/at-charset-*): byte order mark, protocol
    /// encoding, `@charset`, environment encoding, UTF-8.
    #[test]
    fn style_sheets_decode_by_mark_protocol_charset_rule_and_environment() {
        const SHIFT_JIS: &str = "Shift_JIS";
        const UTF_8: &str = "UTF-8";
        const WINDOWS_1252: &str = "windows-1252";
        // `.平和` in Shift_JIS.
        let sjis = b".\x95\xbd\x98\x61{}";
        let with_rule = |label: &str, body: &[u8]| [format!("@charset \"{label}\";").as_bytes(), body].concat();
        let decode = |bytes: &[u8], protocol, environment: Option<&str>| {
            let (text, used) = decode_stylesheet(bytes, protocol, environment.as_slice());
            (text.into_owned(), used)
        };
        // The protocol encoding wins over `@charset` and the environment.
        let (text, used) = decode(&with_rule("windows-1252", sjis), Some("shift_jis"), Some(WINDOWS_1252));
        assert_eq!((text.ends_with(".平和{}"), used), (true, SHIFT_JIS));
        // `@charset` over the environment (a `<link charset>`).
        let (text, used) = decode(&with_rule("shift-JIS", sjis), None, Some(WINDOWS_1252));
        assert_eq!((text.ends_with(".平和{}"), used), (true, SHIFT_JIS));
        // ISO-8859-1 is windows-1252: `.t\xE9st`.
        let (text, _) = decode(&with_rule("iso-8859-1", b".t\xe9st{}"), Some(""), None);
        assert!(text.ends_with(".tést{}"), "{text}");
        // The environment, then UTF-8.
        assert_eq!(decode(sjis, None, Some(SHIFT_JIS)), (".平和{}".into(), SHIFT_JIS));
        assert_eq!(decode(".平和{}".as_bytes(), None, None), (".平和{}".into(), UTF_8));
        // `@charset "UTF-16..."` means UTF-8; a UTF-16 environment decodes as UTF-16.
        assert_eq!(decode(&with_rule("utf-16be", "a{}".as_bytes()), None, None).1, UTF_8);
        let utf16: Vec<u8> = "b{}".encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(decode(&utf16, None, Some("UTF-16BE")).0, "b{}");
        // A label that names no encoding is no environment: the next one is.
        assert_eq!(decode(".é{}".as_bytes(), None, Some("no-such-encoding")).1, UTF_8);
        assert_eq!(decode_stylesheet(sjis, None, &["", "x-unknown", "shift-jis"]).1, SHIFT_JIS);
        // A byte order mark outranks all of them, and goes.
        let marked = [b"\xEF\xBB\xBF".as_slice(), &with_rule("shift-JIS", ".é{}".as_bytes())].concat();
        let (text, used) = decode(&marked, Some("Shift_JIS"), Some(SHIFT_JIS));
        assert_eq!((text.as_str(), used), ("@charset \"shift-JIS\";.é{}", UTF_8));
        // As bytes for a parser that decodes them itself: UTF-8 behind a mark.
        assert_eq!(stylesheet_utf8_bytes("é"), b"\xEF\xBB\xBF\xC3\xA9");
    }

    #[test]
    fn scoped_declarations_keep_their_order_around_style_rules() {
        let ParsedRule::Scope { rules, .. } = parse_one_rule("@scope { color: red; color: invalid; width:1px; a:hover {} --blocks: {a:b}; }", &mut Vec::new()).unwrap() else { panic!() };
        assert_eq!(rules, [ParsedRule::Declarations("color: red;width:1px;".into()), style("a:hover", ""), ParsedRule::Declarations("--blocks: {a:b};".into())]);
    }

    #[test]
    fn scope_bounds_resolve_namespaces_and_retain_relative_children() {
        let mut namespaces = vec![("svg".into(), "http://www.w3.org/2000/svg".into())];
        let parsed = parse_one_rule("@scope (svg|g) to (> .limit) { > .child { color:red } }", &mut namespaces).unwrap();
        let ParsedRule::Scope { start, end, rules } = parsed else { panic!() };
        assert_eq!(start.as_deref(), Some("svg|g"));
        assert_eq!(end.as_deref(), Some("> .limit"));
        assert_eq!(rules, [style("> .child", " color:red ")]);
        assert!(parse_one_rule("@scope (unknown|g) {}", &mut namespaces).is_err());
        assert!(parse_one_rule("@scope (a::before) {}", &mut namespaces).is_err());
    }

    #[test]
    fn counter_style_rule_recovers_after_invalid_descriptors() {
        let parse = |source| parse_one_rule(source, &mut Namespaces::new());
        assert!(parse("@counter-style Disclosure-Closed {}").is_err());
        assert!(parse("@counter-style a b {}").is_err());
        assert!(parse("@counter-style a;").is_err());
        let ParsedRule::Counter(rule) = parse(r#"@counter-style a\ b { prefix: 'x;y'; prefix: 12; speak-as: SPELL-OUT; symbols: url(pic.png) }"#).unwrap() else { panic!() };
        let text = rule.text();
        assert!(text.starts_with(r"@counter-style a\ b { "));
        assert!(text.contains(r#"prefix: "x;y";"#));
        assert!(text.contains(r#"symbols: url("pic.png");"#));
        assert!(text.contains("speak-as: spell-out;"));
        let ParsedRule::Counter(empty) = parse("@counter-style a { prefix: initial }").unwrap() else { panic!() };
        assert_eq!(empty.text(), "@counter-style a { }");
    }

    #[test]
    fn palette_rule_exposes_only_accepted_descriptors() {
        let mut namespaces = Namespaces::new();
        assert!(parse_one_rule("@font-palette-values plain {}", &mut namespaces).is_err());
        let ParsedRule::Palette(empty) = parse_one_rule("@font-palette-values --empty {}", &mut namespaces).unwrap() else { panic!() };
        assert_eq!(empty.text, "@font-palette-values --empty { }");
        let ParsedRule::Palette(rule) = parse_one_rule(r"@font-palette-values --a\ b { base-palette: 2; base-palette: bogus; override-colors: invalid }", &mut namespaces).unwrap() else { panic!() };
        assert_eq!(rule.name, "--a b");
        assert_eq!(rule.base_palette, "2");
        assert!(rule.font_family.is_empty() && rule.override_colors.is_empty());
    }

    #[test]
    fn property_rules_require_valid_descriptors_and_keep_specified_values() {
        let mut namespaces = Namespaces::new();
        for text in ["@property x { syntax:'*'; inherits:true }", "@property --x { syntax:'*' }", "@property --x { syntax:'<length>'; inherits:true; initial-value:1em }"] {
            assert!(parse_one_rule(text, &mut namespaces).is_err());
        }
        let ParsedRule::Property(rule) = parse_one_rule(r"@property --a\ b {inherits:true; syntax:' * '}", &mut namespaces).unwrap() else { panic!() };
        assert_eq!(rule.name, "--a b");
        assert_eq!(rule.syntax, " * ");
        assert!(rule.inherits);
        assert_eq!(rule.initial_value, None);
    }

    #[test]
    fn container_groups_keep_children_and_reject_invalid_preludes() {
        assert_eq!(parse_rules("@container (width), { b {} } @container sidebar (width) { p {color:red} }", &mut Vec::new()), [
            ParsedRule::Group { name: "container".into(), condition: "sidebar (width)".into(), rules: vec![style("p", "color:red")] },
        ]);
        assert!(parse_one_rule("@container sidebar;", &mut Vec::new()).is_err());
    }

    #[test]
    fn rules_are_parsed_and_invalid_ones_dropped() {
        let rules = parse_rules(
            "<!-- a{color:red} /* c */ b,, c{} [x y]{} [z]:not(q){} @foo bar; @media  all  { d{} e!{} } {} f",
            &mut Vec::new(),
        );
        assert_eq!(
            rules,
            [
                style("a", "color:red"),
                style("[z]:not(q)", ""),
                ParsedRule::Group { name: "media".into(), condition: "all".into(), rules: vec![style("d", "")] },
            ]
        );
    }

    /// `@position-try` and `@view-transition` are known at-rules (WPT css-anchor-position
    /// chrome-377324991-crash inserts one with `insertRule`).
    #[test]
    fn position_try_and_view_transition_rules_are_kept() {
        let rules = parse_rules("@position-try --opt {} @view-transition { navigation: auto }", &mut Vec::new());
        assert_eq!(
            rules,
            [
                ParsedRule::Other { rule_type: 0, text: "@position-try --opt { }".into() },
                ParsedRule::ViewTransition { navigation: "auto".into(), types: vec![], text: "@view-transition { navigation: auto; }".into() },
            ]
        );
    }

    #[test]
    fn selectors_serialize_canonically() {
        let ns = Vec::new();
        for (input, expected) in [
            ("[foo='bar' /**/ I]", "[foo=\"bar\" i]"),
            ("[*|foo='bar' s]", "[*|foo=\"bar\" s]"),
            (":nth-child(1n+0)", ":nth-child(n)"),
            (":nth-child(+n+3)", ":nth-child(n+3)"),
            (":nth-child( 23n\n\n+\n\n123 )", ":nth-child(23n+123)"),
            (":NTH-LAST-OF-TYPE(-n\n- 1)", ":nth-last-of-type(-n-1)"),
        ] {
            assert_eq!(normalize_selector(input, &ns).as_deref(), Some(expected), "{input}");
        }
        for input in ["", ":nth-child(n- 1 2)", ":nth-child(-n+n)", "[foo='bar' i i]", "[foo='bar' *]"] {
            assert_eq!(normalize_selector(input, &ns), None, "{input}");
        }
    }

    /// Selectors the pseudo-element and pseudo-class tables of Stylo's parser take (WPT css-forms
    /// `parsing/*-pseudo-element`, css-shadow `slotted-parsing`, `part/pseudo-*-after-part`,
    /// css-pseudo `highlight-pseudos-search-text`, css/selectors `webkit-pseudo-element`).
    #[test]
    fn pseudo_element_and_state_selectors_parse_and_serialize() {
        let ns = Vec::new();
        for (input, expected) in [
            ("::slotted(*)::checkmark", "::slotted(*)::checkmark"),
            ("::slotted(*)::picker-icon", "::slotted(*)::picker-icon"),
            ("::slotted(select)::picker(select)", "::slotted(select)::picker(select)"),
            ("::slotted(*)::scroll-button(up)", "::slotted(*)::scroll-button(up)"),
            ("::picker(select)::before", "::picker(select)::before"),
            ("::picker(select)::picker(select)", "::picker(select)::picker(select)"),
            ("::search-text:current", "::search-text:current"),
            ("::search-text:not(:current)", "::search-text:not(:current)"),
            ("::part(a)::cue", "::part(a)::cue"),
            ("span::-webkit-foo:hover", "span::-webkit-foo:hover"),
            ("::-WeBkIt-sOmEtHiNg", "::-webkit-something"),
            ("::-webkit-\\ escaped", "::-webkit-\\ escaped"),
        ] {
            assert_eq!(normalize_selector(input, &ns).as_deref(), Some(expected), "{input}");
        }
        for input in [
            "::search-text:hover",
            "::search-text:current(*)",
            "::part(a):current",
            "::picker(select) *",
            "::slotted(*)::picker(select)::slotted(*)",
            "::slotted(select)::picker",
            "::before::picker(select)",
            "::-webkit-foo::before",
            "::-webkitfoo",
        ] {
            assert_eq!(normalize_selector(input, &ns), None, "{input}");
        }
    }

    #[test]
    fn leading_imports_are_the_ones_a_browser_fetches() {
        assert_eq!(
            leading_imports(
                "<!-- @charset 'utf-8'; /* x */ @import url(a.css); @IMPORT 'b.css' print; @layer x, y;\n\
                 @import url( \"c.css\" ) layer(x) supports(display: grid) screen and (min-width: 1px);\
                 @import url(d.css) supports(nonsense: 1); @import; @import e.css; @import 'f.css' {}\
                 @import \"g.css\"; p { color: red } @import 'h.css';"
            ),
            ["a.css", "b.css", "c.css", "g.css"]
        );
        // A rule, a `@layer` block or `@namespace` ends them; none at all.
        assert_eq!(leading_imports("@layer x {} @import 'a.css';"), Vec::<String>::new());
        assert_eq!(leading_imports("@namespace svg url(x); @import 'a.css';"), Vec::<String>::new());
        assert_eq!(leading_imports("body { color: red }"), Vec::<String>::new());
        assert_eq!(leading_imports(""), Vec::<String>::new());
        // The last rule may end with the sheet.
        assert_eq!(leading_imports("@import url(last.css)"), ["last.css"]);
    }

    #[test]
    fn import_url_serialization_preserves_string_spaces_and_orders_modifiers() {
        let rule = parse_one_rule(r#"@import url("a  b" referrer-policy(no-referrer) cross-origin(anonymous)) screen;"#, &mut Namespaces::new()).unwrap();
        assert_eq!(rule, ParsedRule::Other { rule_type: 3, text: r#"@import url("a  b" cross-origin(anonymous) referrer-policy(no-referrer)) screen;"#.into() });
    }

    #[test]
    fn ignored_prologue_rules_do_not_register_namespaces() {
        let mut namespaces = Namespaces::new();
        let rules = parse_rules("@import supports(display:grid); @namespace ok 'urn:ok'; @import 'late.css'; @media all { @namespace nested 'urn:nested'; b {} } @namespace late 'urn:late';", &mut namespaces);
        assert_eq!(namespaces, [("ok".into(), "urn:ok".into())]);
        assert_eq!(rules.len(), 2);
        assert!(matches!(&rules[1], ParsedRule::Group { rules, .. } if rules == &[style("b", "")]));
    }

    #[test]
    fn namespace_rules_declare_prefixes() {
        let mut ns = Vec::new();
        let rules = parse_rules("@namespace x 'a'; [x|foo='' i]{} [y|foo]{}", &mut ns);
        assert_eq!(ns, [("x".to_owned(), "a".to_owned())]);
        assert_eq!(
            rules,
            [ParsedRule::Other { rule_type: 10, text: "@namespace x url(\"a\");".into() }, style("[x|foo=\"\" i]", "")]
        );
    }
}

/// A media query list as CSSOM serializes it (`MediaList.mediaText`): parsed
/// by the style engine, so keywords lowercase, whitespace collapses and an
/// invalid query becomes `not all`.
pub fn serialize_media_list(text: &str) -> String {
    use style_traits::ToCss;
    parse_media_list(text).to_css_string()
}

pub fn media_queries(text: &str) -> Vec<String> {
    use style_traits::ToCss;
    parse_media_list(text).media_queries.iter().map(ToCss::to_css_string).collect()
}

fn parse_media_list(text: &str) -> style::media_queries::MediaList {
    use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
    crate::stylo::enable_features();
    let url = url::Url::parse("about:blank").expect("static URL");
    let url = UrlExtraData(style::servo_arc::Arc::new(url));
    let mut context = style::parser::ParserContext::new(
        Origin::Author,
        &url,
        Some(CssRuleType::Media),
        style_traits::ParsingMode::DEFAULT,
        style::context::QuirksMode::NoQuirks,
        Default::default(),
        None,
        None,
        Default::default(),
    );
    let mut parser = Parser::new(text);
    style::media_queries::MediaList::parse(&mut context, &mut parser)
}

pub struct MediaQueryList(style::media_queries::MediaList);

impl MediaQueryList {
    pub fn parse(text: &str) -> Self {
        Self(parse_media_list(text))
    }

    pub fn media(&self) -> String {
        use style_traits::ToCss;
        self.0.to_css_string()
    }

    pub fn matches(&self, device: &style::device::Device) -> bool {
        self.0.evaluate(device, style::context::QuirksMode::NoQuirks, &mut style::stylesheets::CustomMediaEvaluator::none())
    }
}

#[cfg(test)]
mod media_list_tests {
    #[test]
    fn media_lists_serialize_as_cssom_does() {
        use super::serialize_media_list as m;
        assert_eq!(m("SCREEN"), "screen");
        assert_eq!(m("  screen  ,  print  "), "screen, print");
        assert_eq!(m("NOT  PRINT"), "not print");
        assert_eq!(m("screen, bad$"), "screen, not all");
        assert_eq!(m(""), "");
    }
}

/// The conditions of an `@container` prelude as CSSOM serializes them:
/// `(name, query)` of each, parsed by the style engine (`None` when it does
/// not parse). An empty name or query is the empty string.
pub fn container_conditions(prelude: &str) -> Option<Vec<(String, String)>> {
    use style::stylesheets::container_rule::ContainerCondition;
    use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
    use style_traits::ToCss;
    crate::stylo::enable_features();
    let url = UrlExtraData(style::servo_arc::Arc::new(url::Url::parse("about:blank").ok()?));
    let context = style::parser::ParserContext::new(
        Origin::Author,
        &url,
        Some(CssRuleType::Container),
        style_traits::ParsingMode::DEFAULT,
        style::context::QuirksMode::NoQuirks,
        Default::default(),
        None,
        None,
        Default::default(),
    );
    let mut parser = Parser::new(prelude);
    let conditions = parser.parse_entirely(|i| i.parse_comma_separated(|i| ContainerCondition::parse(&context, i))).ok()?;
    Some(
        conditions
            .iter()
            .map(|c| {
                // No name serializes as `none`.
                let name = c.name().to_css_string();
                let name = if name == "none" { String::new() } else { name };
                let query = c.query_condition().map(|q| q.to_css_string()).unwrap_or_default();
                (name, query)
            })
            .collect(),
    )
}

/// A parsed `Element.matchContainer(query)` list and its CSSOM-serialized query string.
pub struct ContainerQueryList {
    conditions: Vec<style::stylesheets::container_rule::ContainerCondition>,
    query: String,
}

impl ContainerQueryList {
    pub fn parse(input: &str) -> Option<Self> {
        use style::stylesheets::container_rule::ContainerCondition;
        use style::stylesheets::{CssRuleType, Origin};
        use style_traits::ToCss;
        crate::stylo::enable_features();
        let url = crate::stylo::url_data();
        let context = style::parser::ParserContext::new(
            Origin::Author,
            &url,
            Some(CssRuleType::Container),
            style_traits::ParsingMode::DEFAULT,
            style::context::QuirksMode::NoQuirks,
            Default::default(),
            None,
            None,
            Default::default(),
        );
        let mut parser = Parser::new(input);
        let conditions = parser
            .parse_entirely(|i| i.parse_comma_separated(|i| ContainerCondition::parse(&context, i)))
            .ok()?;
        if conditions.is_empty() {
            return None;
        }
        let query = conditions.iter().map(|c| c.to_css_string()).collect::<Vec<_>>().join(", ");
        Some(Self { conditions, query })
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn conditions(&self) -> &[style::stylesheets::container_rule::ContainerCondition] {
        &self.conditions
    }
}
