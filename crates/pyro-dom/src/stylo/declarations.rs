//! CSSOM declaration blocks (`CSSStyleDeclaration` of `element.style` and
//! of style rules) over Stylo's `PropertyDeclarationBlock`: values are
//! parsed and validated as the cascade parses them, shorthands expand into
//! their longhands, and values and blocks serialize as CSSOM says.

use style::context::QuirksMode;
use style::properties::{
    Importance, PropertyDeclarationBlock, PropertyId, SourcePropertyDeclaration, SourcePropertyDeclarationUpdate,
};
pub use style::stylesheets::CssRuleType;
use style::stylesheets::Origin;
use style_traits::ParsingMode;

use super::{property_id, url_data};

/// Specified serializations supplied by typed objects, shared across DOM clones.
pub type TypedStyleValues = std::sync::Arc<Vec<(String, String)>>;

/// The declarations of `text` as the cascade parses a `style` attribute
/// (invalid ones dropped).
#[allow(dead_code)]
pub(crate) fn parse_block(text: &str) -> PropertyDeclarationBlock {
    super::enable_features();
    style::properties::parse_style_attribute(text, &url_data(), None, QuirksMode::NoQuirks, CssRuleType::Style)
}

/// Parses one `property: value` declaration directly without formatting `"property: value"`.
pub(crate) fn parse_single_declaration(property: &str, value: &str) -> Option<PropertyDeclarationBlock> {
    super::enable_features();
    let id = PropertyId::parse_enabled_for_all_content(property).ok()?;
    let mut decls = SourcePropertyDeclaration::default();
    style::properties::parse_one_declaration_into(
        &mut decls,
        id,
        value,
        Origin::Author,
        &url_data(),
        None,
        ParsingMode::DEFAULT,
        QuirksMode::NoQuirks,
        CssRuleType::Style,
    )
    .ok()?;
    let mut block = PropertyDeclarationBlock::new();
    let mut updates = SourcePropertyDeclarationUpdate::default();
    if block.prepare_for_update(&decls, Importance::Normal, &mut updates) {
        block.update(decls.drain(), Importance::Normal, &mut updates);
    }
    Some(block)
}

/// One declaration block, parsed from its text.
pub struct DeclarationBlock(PropertyDeclarationBlock);

impl DeclarationBlock {
    pub fn parse_in_rule(text: &str, rule: CssRuleType) -> Self {
        super::enable_features();
        Self(style::properties::parse_style_attribute(text, &url_data(), None, QuirksMode::NoQuirks, rule))
    }

    pub fn keyframe(text: &str) -> Self {
        Self::parse_in_rule(text, CssRuleType::Keyframe)
    }

    pub fn page(text: &str) -> Self {
        Self::parse_in_rule(text, CssRuleType::Page)
    }

    pub fn position_try(text: &str) -> Self {
        Self::parse_in_rule(text, CssRuleType::PositionTry)
    }

    pub fn allowed_in_rule(name: &str, rule: CssRuleType) -> bool {
        property_id(name).is_some_and(|id| id.allowed_in_rule(rule.into()))
    }

    pub fn keyframe_allows(name: &str) -> bool { Self::allowed_in_rule(name, CssRuleType::Keyframe) }

    pub fn page_allows(name: &str) -> bool { Self::allowed_in_rule(name, CssRuleType::Page) }

    pub fn position_try_allows(name: &str) -> bool { Self::allowed_in_rule(name, CssRuleType::PositionTry) }

    /// The declarations of `text` (a `style` attribute or a rule's block);
    /// invalid ones are dropped.
    pub fn parse(text: &str) -> DeclarationBlock {
        Self::parse_with_quirks(text, false)
    }

    /// Like [`Self::parse`], parsing in `QuirksMode::Quirks` when `quirks` is true.
    pub fn parse_with_quirks(text: &str, quirks: bool) -> DeclarationBlock {
        if text.trim().is_empty() {
            return DeclarationBlock(PropertyDeclarationBlock::new());
        }
        super::enable_features();
        let url = url_data();
        let mode = if quirks { QuirksMode::Quirks } else { QuirksMode::NoQuirks };
        DeclarationBlock(style::properties::parse_style_attribute(
            text,
            &url,
            None,
            mode,
            CssRuleType::Style,
        ))
    }

    /// The number of declarations: longhands (a shorthand counts as each of
    /// its longhands) and custom properties.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The property name of the `index`th declaration.
    pub fn item(&self, index: usize) -> Option<String> {
        self.0.declarations().get(index).map(|d| d.id().name().into_owned())
    }

    /// The property names, in order.
    pub fn names(&self) -> Vec<String> {
        self.0.declarations().iter().map(|d| d.id().name().into_owned()).collect()
    }

    /// `getPropertyValue(name)`: a longhand's or custom property's value, a
    /// shorthand's when its longhands make one; `""` otherwise.
    pub fn value(&self, name: &str) -> String {
        let Some(id) = property_id(name) else { return String::new() };
        let mut out = String::new();
        if self.0.property_value_to_css(&id, &mut out).is_err() {
            out.clear();
        }
        out
    }

    /// `getPropertyPriority(name) == "important"`.
    pub fn important(&self, name: &str) -> bool {
        property_id(name).is_some_and(|id| self.0.property_priority(&id).important())
    }

    /// `setProperty(name, value, important)` with a non-empty `value`.
    /// `None`: `name` is no property or `value` is invalid for it, and the
    /// block is unchanged; else whether the block changed.
    pub fn set(&mut self, name: &str, value: &str, important: bool) -> Option<bool> {
        self.set_with_quirks(name, value, important, false)
    }

    pub fn set_with_quirks(&mut self, name: &str, value: &str, important: bool, quirks: bool) -> Option<bool> {
        self.set_in_rule_with_quirks(name, value, important, CssRuleType::Style, quirks)
    }

    pub fn set_page(&mut self, name: &str, value: &str, important: bool) -> Option<bool> {
        self.set_in_rule(name, value, important, CssRuleType::Page)
    }

    pub fn set_in_rule(&mut self, name: &str, value: &str, important: bool, rule: CssRuleType) -> Option<bool> {
        self.set_in_rule_with_quirks(name, value, important, rule, false)
    }

    fn set_in_rule_with_quirks(
        &mut self,
        name: &str,
        value: &str,
        important: bool,
        rule: CssRuleType,
        quirks: bool,
    ) -> Option<bool> {
        let id = property_id(name)?;
        if !id.allowed_in_rule(rule.into()) { return None; }
        super::enable_features();
        let mut source = SourcePropertyDeclaration::default();
        let url = url_data();
        let mode = if quirks { QuirksMode::Quirks } else { QuirksMode::NoQuirks };
        style::properties::parse_one_declaration_into(
            &mut source,
            id,
            value,
            Origin::Author,
            &url,
            None,
            ParsingMode::DEFAULT,
            mode,
            rule,
        )
        .ok()?;
        let importance = if important { Importance::Important } else { Importance::Normal };
        let mut updates = SourcePropertyDeclarationUpdate::default();
        if !self.0.prepare_for_update(&source, importance, &mut updates) {
            return Some(false);
        }
        self.0.update(source.drain(), importance, &mut updates);
        Some(true)
    }

    /// `removeProperty(name)`: whether a declaration was removed.
    pub fn remove(&mut self, name: &str) -> bool {
        let Some(id) = property_id(name) else { return false };
        match self.0.first_declaration_to_remove(&id) {
            Some(first) => {
                self.0.remove_property(&id, first);
                true
            }
            None => false,
        }
    }

    /// An alternate representation only when CSSOM shorthand or number serialization
    /// would lose a negative zero in the parsed longhands.
    pub fn css_for_reparse(&self) -> Option<String> {
        self.0.css_for_reparse().ok().flatten()
    }

    pub fn css_with_typed_values(&self, typed: &[(String, String)]) -> String {
        if typed.is_empty() { return self.css_text() }
        let mut out = String::new();
        self.0.to_css_with_typed_values(&mut out, typed).expect("writing CSS to a string");
        out
    }

    /// Text suitable for the stylesheet parser, including hidden signed-zero operands.
    pub fn source_text(&self) -> String {
        self.css_for_reparse().unwrap_or_else(|| self.css_text())
    }

    /// The block serialized (`cssText`), shorthands where the longhands
    /// make one.
    pub fn css_text(&self) -> String {
        let mut out = String::new();
        if self.0.to_css(&mut out).is_err() {
            out.clear();
        }
        out
    }
}

/// Whether raw CSS contains a numeric token already rounded to negative zero, a math
/// function that could produce it, or a `cubic-bezier()` with a number its six-significant-digit
/// serialization does not give back (pyro: kept at full
/// precision for reparsing, as Chromium samples the curve it parsed; other numbers' last digits
/// are not worth a reparse backing on every script write). Strings, comments and URL payloads
/// are opaque.
pub fn may_need_signed_zero_backing(text: &str) -> bool {
    use cssparser::{Parser, Token};
    use style::values::specified::calc::MathFunction;

    fn math(name: &str) -> bool {
        MathFunction::from_ident(name).is_ok() || name.eq_ignore_ascii_case("calc-size")
            || name.eq_ignore_ascii_case("calc-mix")
    }
    // An easing function's numbers are sampled as they parse (a script's interpolation easing).
    fn easing(name: &str) -> bool {
        name.eq_ignore_ascii_case("cubic-bezier")
    }
    // hsl()/hwb() serialize publicly as 8-bit rgb(), which loses precision, saturation at L=100%,
    // and powerless hue information needed for relative colors and color-mix().
    fn legacy_polar_color(name: &str) -> bool {
        name.eq_ignore_ascii_case("hsl")
            || name.eq_ignore_ascii_case("hsla")
            || name.eq_ignore_ascii_case("hwb")
    }
    // A plain number six significant digits do not give back, at this level.
    fn lossy_number(input: &mut Parser) -> bool {
        let state = input.state();
        let mut found = false;
        while let Ok(token) = input.next() {
            if let Token::Number { value, .. } = token {
                if value.is_finite() && format!("{value:.5e}").parse::<f32>().is_ok_and(|back| back != *value) {
                    found = true;
                    break;
                }
            }
        }
        input.reset(&state);
        found
    }
    fn candidate(input: &mut Parser) -> bool {
        while let Ok(token) = input.next() {
            match token {
                Token::Number { value, .. } | Token::Dimension { value, .. }
                | Token::Percentage { unit_value: value, .. } if value.to_bits() == (-0.0_f32).to_bits() => return true,
                Token::Function(name) if math(name) || legacy_polar_color(name) => return true,
                Token::Function(name) if easing(name) => {
                    if input.parse_nested_block(|p| {
                        if lossy_number(p) || candidate(p) { Err(cssparser::ParseError::<()>::custom(())) } else { Ok(()) }
                    }).is_err() { return true; }
                }
                Token::Function(name) if name.eq_ignore_ascii_case("path") => {
                    if input.parse_nested_block(|p| {
                        if matches!(p.next(), Ok(Token::QuotedString(s)) if more_than_six_digits(s.as_bytes())) {
                            Err(cssparser::ParseError::<()>::custom(()))
                        } else {
                            Ok(())
                        }
                    }).is_err() { return true; }
                }
                Token::Function(_) | Token::ParenthesisBlock | Token::SquareBracketBlock | Token::CurlyBracketBlock => {
                    // An Err stops the walk as soon as a candidate is found (or the parser's depth limit is hit).
                    if input.parse_nested_block(|p| {
                        if candidate(p) { Err(cssparser::ParseError::<()>::custom(())) } else { Ok(()) }
                    }).is_err() { return true; }
                }
                _ => {}
            }
        }
        false
    }

    let bytes = text.as_bytes();
    let possible = memchr::memchr3_iter(b'(', b'-', b'\\', bytes).any(|i| match bytes[i] {
        b'-' => bytes.get(i + 1).is_some_and(|b| b.is_ascii_digit() || *b == b'.'),
        b'(' => {
            let start = bytes[..i].iter().rposition(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
                .map_or(0, |at| at + 1);
            math(&text[start..i]) || legacy_polar_color(&text[start..i])
        }
        // The tokenizer decodes escaped identifiers (including their optional trailing whitespace).
        _ => true,
    }) || more_than_six_digits(bytes);
    possible && candidate(&mut Parser::new(text))
}

/// Whether `bytes` has a run of more than six digits (`.`s within it skipped): a number that may
/// have more significant digits than its serialization keeps (screen for [`may_need_signed_zero_backing`]).
fn more_than_six_digits(bytes: &[u8]) -> bool {
    let mut run = 0;
    for &b in bytes {
        if b.is_ascii_digit() {
            run += 1;
            if run > 6 {
                return true;
            }
        } else if b != b'.' {
            run = 0;
        }
    }
    false
}

/// `name: value` (with `!important`) as a block of that one declaration
/// serializes (`margin: 1px 2px;`, `color: rgb(255, 0, 0);`); `None` when
/// `name` is no property or `value` is invalid for it.
pub fn declaration_text(name: &str, value: &str, important: bool) -> Option<String> {
    declaration_text_with_quirks(name, value, important, false)
}

pub fn declaration_text_with_quirks(name: &str, value: &str, important: bool, quirks: bool) -> Option<String> {
    let mut block = DeclarationBlock(PropertyDeclarationBlock::new());
    block.set_with_quirks(name, value, important, quirks)?;
    Some(block.css_text())
}

/// Whether editing this explicit longhand can change the shorthand serialization
/// or the relative order of another declaration (including logical/physical pairs).
pub fn serializes_independently<'a>(name: &str, others: impl Iterator<Item = &'a str>) -> bool {
    use style::properties::{PropertyDeclarationId as Id, ShorthandId};
    let Some(id) = property_id(name) else { return false };
    let Some(Id::Longhand(target)) = id.as_shorthand().err() else { return false };
    if target.name() != name { return false }
    let related = |other: style::properties::LonghandId| {
        other == target || (target.logical_group().is_some() && target.logical_group() == other.logical_group())
            || target.shorthands().any(|s| s != ShorthandId::All && other.is_longhand_of(s))
    };
    for other in others.filter(|&p| p != name) {
        let Some(id) = property_id(other) else { return false };
        match id.as_shorthand() {
            Ok(s) if s == ShorthandId::All || s.longhands().any(related) => return false,
            Err(Id::Longhand(id)) if related(id) => return false,
            _ => {}
        }
    }
    true
}

/// Whether properties `a` and `b` set a longhand in common (`margin` and
/// `margin-top`, `border` and `border-color`, a property and itself): in a
/// block, a declaration of one can change what the other reads.
pub fn overlaps(a: &str, b: &str) -> bool {
    use style::properties::PropertyDeclarationId as Id;
    if a == b {
        return true;
    }
    let (Some(x), Some(y)) = (property_id(a), property_id(b)) else { return false };
    let same_or_logical = |l: style::properties::LonghandId, m: style::properties::LonghandId| {
        l == m || (l.logical_group().is_some() && l.logical_group() == m.logical_group())
    };
    match (x.as_shorthand(), y.as_shorthand()) {
        (Err(Id::Longhand(l)), Err(Id::Longhand(m))) => same_or_logical(l, m),
        (Err(Id::Longhand(l)), Ok(s)) | (Ok(s), Err(Id::Longhand(l))) => {
            l.is_longhand_of(s) || s.longhands().any(|m| same_or_logical(l, m))
        }
        (Ok(s), Ok(t)) => {
            s == t || s.longhands().any(|l| l.is_longhand_of(t) || t.longhands().any(|m| same_or_logical(l, m)))
        }
        _ => false,
    }
}

/// Cascade priority for keyframe declaration ordering (lower comes first, higher wins).
pub fn keyframe_priority(name: &str) -> i32 {
    use style::properties::PropertyDeclarationId as Id;
    let Some(id) = property_id(name) else { return 3 };
    match id.as_shorthand() {
        Ok(s) => {
            let count = s.longhands().count() as i32;
            let logical = s.longhands().any(|l| l.is_logical());
            if logical { -1000 - count } else { -count }
        }
        Err(Id::Longhand(l)) => if l.is_logical() { 1 } else { 2 },
        Err(Id::Custom(_)) => 3,
    }
}

/// The canonical name of the property `name` names (`float`, `--x`), if the
/// engine knows it.
pub fn property_name(name: &str) -> Option<String> {
    let id = property_id(name)?;
    Some(match id {
        PropertyId::NonCustom(id) => id.name().to_owned(),
        PropertyId::Custom(_) => name.to_owned(),
    })
}

/// What the property `name` names: its canonical name and whether it is a longhand (0), a
/// shorthand (1) or a custom property (2) (CSS Typed OM).
pub fn property_kind(name: &str) -> Option<(String, u8)> {
    let id = property_id(name)?;
    Some(match &id {
        PropertyId::NonCustom(n) => (n.name().to_owned(), if n.as_shorthand().is_some() { 1 } else { 0 }),
        PropertyId::Custom(_) => (name.to_owned(), 2),
    })
}

/// Expands `name` (longhand, shorthand, logical, or custom) into its physical longhand names
/// given `writing_mode` and `direction`.
pub fn physical_longhands(name: &str, writing_mode: &str, direction: &str) -> Vec<String> {
    use style::logical_geometry::WritingMode;
    use style::properties::PropertyDeclarationId as Id;
    let Some(id) = property_id(name) else { return Vec::new() };
    let mut wm = WritingMode::empty();
    let rtl = direction.eq_ignore_ascii_case("rtl");
    match writing_mode {
        "vertical-rl" => wm.insert(WritingMode::WRITING_MODE_VERTICAL_RL),
        "vertical-lr" => wm.insert(WritingMode::WRITING_MODE_VERTICAL_LR),
        "sideways-rl" => wm.insert(WritingMode::WRITING_MODE_SIDEWAYS_RL),
        "sideways-lr" => wm.insert(WritingMode::WRITING_MODE_SIDEWAYS_LR),
        _ => {}
    }
    if rtl {
        wm.insert(WritingMode::RTL);
        if !writing_mode.eq_ignore_ascii_case("sideways-lr") {
            wm.insert(WritingMode::INLINE_REVERSED);
        }
    } else if writing_mode.eq_ignore_ascii_case("sideways-lr") {
        wm.insert(WritingMode::INLINE_REVERSED);
    }
    match id.as_shorthand() {
        Ok(s) => s.longhands().map(|l| l.to_physical(wm).name().to_owned()).collect(),
        Err(Id::Longhand(l)) => vec![l.to_physical(wm).name().to_owned()],
        Err(Id::Custom(_)) => vec![name.to_owned()],
    }
}

/// `value` parsed as the property `name` and serialized as a declaration block of it alone
/// serializes the property (CSS Typed OM `CSSStyleValue.parse`): `None` when `name` is no property
/// or `value` is invalid for it; `Some("")` when a shorthand's value has no serialization.
pub fn normalized_value(name: &str, value: &str) -> Option<String> {
    let mut block = DeclarationBlock(PropertyDeclarationBlock::new());
    block.set(name, value, false)?;
    Some(block.value(name))
}

/// Rewrites relative CSS `url(...)` references in `css` against `base`, keeping `#fragment`
/// and invalid/empty URLs intact. Used for cascade-only inline declarations when `<base>` changes.
pub fn freeze_css_urls(css: &str, base: &str) -> String {
    if !crate::Dom::contains_css_url_icase(css) {
        return css.to_owned();
    }
    let Ok(base_url) = url::Url::parse(base) else {
        return css.to_owned();
    };
    let mut parser = cssparser::Parser::new(css);
    let mut out = String::new();
    let mut last = 0usize;
    rewrite_urls_in_block(css, &base_url, &mut parser, &mut last, &mut out);
    if out.is_empty() {
        return css.to_owned();
    }
    out.push_str(&css[last..]);
    out
}

fn rewrite_urls_in_block(
    css: &str,
    base_url: &url::Url,
    parser: &mut cssparser::Parser<'_>,
    last: &mut usize,
    out: &mut String,
) {
    use cssparser::Token;
    loop {
        let token_start = parser.position().byte_index();
        let Ok(token) = parser.next_including_whitespace_and_comments().cloned() else {
            break;
        };
        match token {
            Token::UnquotedUrl(raw) => {
                if !raw.is_empty() && !raw.starts_with('#') {
                    if let Ok(resolved) = base_url.join(&raw) {
                        if out.is_empty() {
                            out.reserve(css.len() + 64);
                        }
                        out.push_str(&css[*last..token_start]);
                        out.push_str("url(");
                        let _ = cssparser::serialize_string(resolved.as_str(), out);
                        out.push(')');
                        *last = parser.position().byte_index();
                    }
                }
            },
            Token::Function(ref name) if name.eq_ignore_ascii_case("url") => {
                let mut replacement: Option<(String, usize)> = None;
                let _ = parser.parse_nested_block(|nested| {
                    while let Ok(t) = nested.next_including_whitespace_and_comments().cloned() {
                        match t {
                            Token::WhiteSpace(_) | Token::Comment(_) => continue,
                            Token::QuotedString(raw) => {
                                let after_str = nested.position().byte_index();
                                if !raw.is_empty() && !raw.starts_with('#') {
                                    if let Ok(resolved) = base_url.join(&raw) {
                                        let mut serialized = String::from("url(");
                                        let _ = cssparser::serialize_string(resolved.as_str(), &mut serialized);
                                        replacement = Some((serialized, after_str));
                                    }
                                }
                                break;
                            },
                            _ => break,
                        }
                    }
                    while nested.next_including_whitespace_and_comments().is_ok() {}
                    Ok::<_, cssparser::ParseError<()>>(())
                });
                if let Some((serialized, after_str)) = replacement {
                    if out.is_empty() {
                        out.reserve(css.len() + 64);
                    }
                    out.push_str(&css[*last..token_start]);
                    out.push_str(&serialized);
                    let end = parser.position().byte_index();
                    out.push_str(&css[after_str..end]);
                    *last = end;
                }
            },
            Token::Function(_)
            | Token::ParenthesisBlock
            | Token::SquareBracketBlock
            | Token::CurlyBracketBlock => {
                let _ = parser.parse_nested_block(|nested| {
                    rewrite_urls_in_block(css, base_url, nested, last, out);
                    Ok::<_, cssparser::ParseError<()>>(())
                });
            },
            _ => {},
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_zero_screen_recognizes_math_and_numeric_underflow() {
        for css in [
            r#"background-image: url("calc(-0px)"); color: rgba(0,0,0,.3); transform: translate(-20px, 10px)"#,
            r#"--text: "min(-0px)"; width: var(--width, 10px); /* calc(-0px) */"#,
            "transform: translateX(1e-10px)",
            r#"transform: tr\61 nslate(20px)"#,
        ] {
            assert!(!may_need_signed_zero_backing(css), "{css}");
        }
        for css in [
            "margin: -0em", "margin: -1e-9999px", "width: -.00000000000000000000000000000000000000000000000000001%",
            "z-index: sIgN(1em - 1px)", r#"transform: translate(c\61 lc(1px / -infinity))"#,
            // An easing's numbers six significant digits do not give back.
            "animation-timing-function: cubic-bezier(0, 1.8333333333333333, 1, 1.8333333333333333)",
            "transition: opacity 1s CUBIC-BEZIER(0.1234567, 0, 1, 1)",
        ] {
            assert!(may_need_signed_zero_backing(css), "{css}");
        }
        // Six significant digits, more digits than the f32 keeps, or numbers outside an easing.
        for css in [
            "animation-timing-function: cubic-bezier(0.1000000, 0, 1, 1)", "opacity: 0.12345678",
            "transform: translateX(37.28374658px)", "width: 33.3333333%",
        ] {
            assert!(!may_need_signed_zero_backing(css), "{css}");
        }
    }

    /// A number six significant digits do not give back is kept at full precision for reparsing
    /// (the style attribute shows six), so the inline style's value is the one script set.
    #[test]
    fn reparse_text_keeps_numbers_at_full_precision() {
        let block = DeclarationBlock::parse("animation-timing-function: cubic-bezier(0, 1.8333333333333333, 1, 1.8333333333333333)");
        assert_eq!(block.css_text(), "animation-timing-function: cubic-bezier(0, 1.83333, 1, 1.83333);");
        assert_eq!(
            block.css_for_reparse().as_deref(),
            Some("animation-timing-function: cubic-bezier(0, 1.8333334, 1, 1.8333334);")
        );
        assert_eq!(DeclarationBlock::parse("width: 1.5px").css_for_reparse(), None);
        // Lengths, numbers outside an easing, and a calc()'s numbers (results of simplification
        // in f32) keep six digits.
        assert_eq!(DeclarationBlock::parse("width: 12.3456789px").css_for_reparse(), None);
        assert_eq!(DeclarationBlock::parse("opacity: 0.123456789").css_for_reparse(), None);
        assert_eq!(DeclarationBlock::parse("animation-timing-function: steps(3, jump-start), linear(0, 0.5 50%, 1), ease").css_text(),
            "animation-timing-function: steps(3, jump-start), linear(0, 0.5 50%, 1), ease;");
        assert_eq!(
            DeclarationBlock::parse("max-height: calc-size(fit-content, (100px + size) * 1.3 + (200px + size) * -0.3)").css_for_reparse(),
            None
        );
    }

    #[test]
    fn shorthands_expand_and_values_are_validated_and_serialized() {
        let mut block = DeclarationBlock::parse("margin: 1px 2px; color: #f00; width: 10; --x: { a }");
        assert_eq!(block.value("margin-top"), "1px");
        assert_eq!(block.value("margin-left"), "2px");
        assert_eq!(block.value("margin"), "1px 2px");
        assert_eq!(block.value("width"), "");
        assert_eq!(block.len(), 6);
        assert_eq!(block.item(0).as_deref(), Some("margin-top"));
        assert_eq!(block.set("width", "10", false), None);
        assert_eq!(block.set("width", "10px", true), Some(true));
        assert!(block.important("width"));
        assert_eq!(block.set("nope", "1", false), None);
        assert!(block.remove("margin"));
        assert_eq!(block.value("margin-top"), "");
        let text = block.css_text();
        assert!(text.contains("width: 10px !important;"), "{text}");
        assert!(!text.contains("margin"), "{text}");
        assert_eq!(property_name("float").as_deref(), Some("float"));
        assert_eq!(property_name("-moz-appearance"), None);
    }
}
