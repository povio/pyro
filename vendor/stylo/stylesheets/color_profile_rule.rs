/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The [`@color-profile`][color-profile] at-rule.
//!
//! [color-profile]: https://drafts.csswg.org/css-color-5/#at-profile

use crate::derives::*;
use crate::error_reporting::ContextualParseError;
use crate::parser::{Parse, ParserContext};
use crate::shared_lock::{SharedRwLockReadGuard, ToCssWithGuard};
use crate::values::specified::url::SpecifiedUrl;
use crate::values::{CustomIdent, DashedIdent};
use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, Parser, ParserState, QualifiedRuleParser,
    RuleBodyItemParser, RuleBodyParser, SourceLocation, match_ignore_ascii_case,
};
use selectors::parser::SelectorParseErrorKind;
use std::fmt::{self, Write};
use style_traits::{CssStringWriter, CssWriter, ParseError, StyleParseErrorKind, ToCss};

/// The name of an `@color-profile` rule: a `<dashed-ident>` or `device-cmyk`.
#[derive(Clone, Debug, Eq, Hash, MallocSizeOf, PartialEq, ToAnimatedValue, ToShmem)]
pub enum ColorProfileName {
    /// A custom dashed identifier (`--foo`).
    DashedIdent(DashedIdent),
    /// The `device-cmyk` profile name.
    DeviceCmyk,
}

impl ColorProfileName {
    /// Parse a `@color-profile` name.
    pub fn parse<'i>(
        context: &ParserContext,
        input: &mut Parser<'i>,
    ) -> Result<Self, ParseError> {
        if input.try_parse(|i| i.expect_ident_matching("device-cmyk")).is_ok() {
            return Ok(Self::DeviceCmyk);
        }
        DashedIdent::parse(context, input).map(Self::DashedIdent)
    }

    /// Returns the dashed ident name if this is a `--name` profile.
    pub fn as_dashed_ident(&self) -> Option<&DashedIdent> {
        match self {
            Self::DashedIdent(ident) => Some(ident),
            Self::DeviceCmyk => None,
        }
    }
}

impl ToCss for ColorProfileName {
    fn to_css<W: Write>(&self, dest: &mut CssWriter<W>) -> fmt::Result {
        match self {
            Self::DashedIdent(ident) => ident.to_css(dest),
            Self::DeviceCmyk => dest.write_str("device-cmyk"),
        }
    }
}

/// The `rendering-intent` descriptor of an `@color-profile` rule.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, MallocSizeOf, Parse, PartialEq, ToCss, ToShmem)]
pub enum ColorProfileRenderingIntent {
    /// Relative colorimetric (default).
    #[default]
    RelativeColorimetric,
    /// Absolute colorimetric.
    AbsoluteColorimetric,
    /// Perceptual.
    Perceptual,
    /// Saturation.
    Saturation,
}

/// A `@color-profile` rule: `@color-profile --name { ... }`.
#[derive(Clone, Debug, PartialEq, ToShmem)]
pub struct ColorProfileRule {
    /// Profile name (`--name` or `device-cmyk`).
    pub name: ColorProfileName,
    /// The `src: <url>` descriptor.
    pub src: Option<SpecifiedUrl>,
    /// The `rendering-intent` descriptor.
    pub rendering_intent: Option<ColorProfileRenderingIntent>,
    /// The `components` descriptor.
    pub components: Vec<CustomIdent>,
    /// The source location of the rule.
    pub source_location: SourceLocation,
}

impl ColorProfileRule {
    /// Parses a `@color-profile` rule block.
    pub fn parse(
        context: &ParserContext,
        input: &mut Parser,
        name: ColorProfileName,
        location: SourceLocation,
    ) -> Self {
        let mut rule = Self {
            name,
            src: None,
            rendering_intent: None,
            components: vec![],
            source_location: location,
        };
        let mut parser = ColorProfileDeclarationParser {
            context,
            rule: &mut rule,
        };
        let iter = RuleBodyParser::new(input, &mut parser);
        for declaration in iter {
            if let Err((error, slice, location)) = declaration {
                context.log_css_error(
                    location,
                    ContextualParseError::UnsupportedRule(slice, error),
                );
            }
        }
        rule
    }

    fn value_to_css<W: Write>(&self, dest: &mut CssWriter<W>) -> fmt::Result {
        if let Some(src) = &self.src {
            dest.write_str("src: ")?;
            src.to_css(dest)?;
            dest.write_str("; ")?;
        }
        if let Some(intent) = &self.rendering_intent {
            dest.write_str("rendering-intent: ")?;
            intent.to_css(dest)?;
            dest.write_str("; ")?;
        }
        if !self.components.is_empty() {
            dest.write_str("components: ")?;
            for (i, component) in self.components.iter().enumerate() {
                if i > 0 {
                    dest.write_str(", ")?;
                }
                component.to_css(dest)?;
            }
            dest.write_str("; ")?;
        }
        Ok(())
    }
}

impl ToCssWithGuard for ColorProfileRule {
    fn to_css(&self, _guard: &SharedRwLockReadGuard, dest: &mut CssStringWriter) -> fmt::Result {
        dest.write_str("@color-profile ")?;
        self.name.to_css(&mut CssWriter::new(dest))?;
        dest.write_str(" { ")?;
        self.value_to_css(&mut CssWriter::new(dest))?;
        dest.write_char('}')
    }
}

struct ColorProfileDeclarationParser<'a, 'b> {
    context: &'b ParserContext<'a>,
    rule: &'b mut ColorProfileRule,
}

impl<'a, 'b, 'i> AtRuleParser<'i> for ColorProfileDeclarationParser<'a, 'b> {
    type Prelude = ();
    type AtRule = ();
    type Error = StyleParseErrorKind;
}

impl<'a, 'b, 'i> QualifiedRuleParser<'i> for ColorProfileDeclarationParser<'a, 'b> {
    type Prelude = ();
    type QualifiedRule = ();
    type Error = StyleParseErrorKind;
}

impl<'a, 'b, 'i> DeclarationParser<'i> for ColorProfileDeclarationParser<'a, 'b> {
    type Declaration = ();
    type Error = StyleParseErrorKind;

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _declaration_start: &ParserState,
    ) -> Result<(), ParseError> {
        match_ignore_ascii_case! { &*name,
            "src" => {
                self.rule.src = Some(input.parse_entirely(|i| SpecifiedUrl::parse(self.context, i))?);
            },
            "rendering-intent" => {
                self.rule.rendering_intent = Some(input.parse_entirely(ColorProfileRenderingIntent::parse)?);
            },
            "components" => {
                self.rule.components = input.parse_entirely(|i| {
                    i.parse_comma_separated(|i| CustomIdent::parse(i, &[]))
                })?;
            },
            _ => return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent)),
        }
        Ok(())
    }
}

impl<'a, 'b, 'i> RuleBodyItemParser<'i, (), StyleParseErrorKind>
    for ColorProfileDeclarationParser<'a, 'b>
{
    fn parse_declarations(&self) -> bool {
        true
    }
    fn parse_qualified(&self) -> bool {
        false
    }
}
