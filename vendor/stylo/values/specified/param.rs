/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Common handling for the specified value CSS param() values.

use crate::custom_properties::VariableValue;
use crate::parser::{Parse, ParserContext};
use crate::properties_and_values::{
    syntax::Descriptor,
    value::{AllowComputationallyDependent, ComputedValueComponent, SpecifiedValue, ValueInner},
};
use crate::stylesheets::UrlExtraData;
use crate::values::computed::{Context, ToComputedValue};
use crate::values::CssWriter;
use crate::values::fmt;
use crate::{derives::*, values::DashedIdent};
use cssparser::{Parser, Token};
use std::fmt::Write;
use style_traits::arc_slice::ArcSlice;
use style_traits::owned_str::OwnedStr;
use style_traits::{ParseError, ToCss};

/// A struct to hold a specific '<declaration-value>'.
#[derive(
    Clone,
    Debug,
    MallocSizeOf,
    PartialEq,
    SpecifiedValueInfo,
    ToComputedValue,
    ToResolvedValue,
    ToShmem,
)]
#[repr(transparent)]
pub struct LinkParamValue(pub OwnedStr);

/// A single param(--ident <syntax>?: value) entry: https://drafts.csswg.org/css-link-params-1/#funcdef-param
#[derive(
    Clone,
    Debug,
    MallocSizeOf,
    PartialEq,
    SpecifiedValueInfo,
    ToResolvedValue,
    ToShmem,
)]
#[repr(C)]
pub struct LinkParam {
    /// link-parameters' param name, in the form of an <dashed-ident>: https://drafts.csswg.org/css-values-4/#typedef-dashed-ident
    pub name: DashedIdent,
    /// Optional <syntax> type for typed parameters (e.g. `<color>`).
    pub syntax: Option<OwnedStr>,
    /// link-parameters' value, in the form of a <declaration-value>: https://drafts.csswg.org/css-syntax-3/#typedef-declaration-value
    pub value: LinkParamValue,
}

impl ToComputedValue for LinkParam {
    type ComputedValue = Self;

    fn to_computed_value(&self, context: &Context) -> Self {
        let Some(ref syntax_str) = self.syntax else {
            return self.clone();
        };
        let Some(css) = compute_typed_param_value(syntax_str, &self.value.0, context) else {
            return self.clone();
        };
        Self {
            name: self.name.clone(),
            syntax: self.syntax.clone(),
            value: LinkParamValue(OwnedStr::from(css)),
        }
    }

    fn from_computed_value(computed: &Self) -> Self {
        computed.clone()
    }
}

/// A struct to hold all specified link-parameters: https://drafts.csswg.org/css-link-params-1/
///
/// We treat `none` as an empty slice and vis-versa
#[derive(
    Clone,
    Debug,
    Default,
    MallocSizeOf,
    PartialEq,
    SpecifiedValueInfo,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(C)]
#[css(comma)]
#[typed(skip_derive_fields)]
pub struct LinkParameters(
    /// Slice of specified link-parameters properties: https://drafts.csswg.org/css-link-params-1/#link-param-prop
    #[css(iterable, if_empty = "none")]
    #[ignore_malloc_size_of = "Arc"]
    pub ArcSlice<LinkParam>,
);

impl ToComputedValue for LinkParameters {
    type ComputedValue = Self;

    fn to_computed_value(&self, context: &Context) -> Self {
        if !self.0.iter().any(|p| p.syntax.is_some()) {
            return self.clone();
        }
        let computed: Vec<LinkParam> = self
            .0
            .iter()
            .map(|p| p.to_computed_value(context))
            .collect();
        Self(crate::ArcSlice::from_iter(computed.into_iter()))
    }

    fn from_computed_value(computed: &Self) -> Self {
        computed.clone()
    }
}

impl LinkParameters {
    /// Returns the `none` value.
    pub fn none() -> Self {
        Self(ArcSlice::default())
    }
}

/// Computes a typed parameter's value against `context`, returning the serialized CSS value
/// if `syntax_str` is a valid non-universal syntax descriptor and `value_str` parses under it.
pub fn compute_typed_param_value(
    syntax_str: &str,
    value_str: &str,
    context: &Context,
) -> Option<String> {
    let descriptor = Descriptor::from_str(syntax_str, false).ok()?;
    if descriptor.is_universal() {
        return None;
    }
    #[cfg(feature = "servo")]
    let url_data = UrlExtraData(servo_arc::Arc::new(
        context
            .device()
            .document_url()
            .cloned()
            .unwrap_or_else(|| url::Url::parse("about:blank").unwrap()),
    ));
    #[cfg(feature = "gecko")]
    let url_data = UrlExtraData::dummy();
    let mut parser = Parser::new(value_str);
    let specified = SpecifiedValue::parse(
        &mut parser,
        &descriptor,
        &url_data,
        AllowComputationallyDependent::Yes,
        Default::default(),
        None,
    )
    .ok()?;
    let mut computed = specified.to_computed_value(context);
    let current_color = context.style().get_inherited_text().color;
    match &mut computed.v {
        ValueInner::Component(ComputedValueComponent::Color(c)) => {
            if matches!(c, crate::values::computed::Color::CurrentColor) {
                // Defer `currentcolor` to paint time when the element's own `color` is finalized.
                return None;
            }
            let abs = c.resolve_to_absolute(&current_color);
            return Some(abs.to_css_string());
        }
        ValueInner::List(list) => {
            for item in list.components.iter_mut() {
                if let ComputedValueComponent::Color(c) = item {
                    *c = crate::values::computed::Color::Absolute(
                        c.resolve_to_absolute(&current_color),
                    );
                }
            }
        }
        _ => {}
    }
    Some(computed.to_css_string())
}

/// Parses the inside of a `param(...)` function. Returns `Ok(None)` if a typed value
/// fails validation against its declared `<syntax>` (invalidating only that parameter).
pub fn parse_param_inner(
    context: &ParserContext,
    input: &mut Parser,
) -> Result<Option<LinkParam>, ParseError> {
    let name = if let Ok(ident) = input.try_parse(|i| DashedIdent::parse(context, i)) {
        ident
    } else {
        let ident = input.expect_ident()?;
        if ident.eq_ignore_ascii_case("color") {
            DashedIdent(crate::Atom::from("color"))
        } else if ident.eq_ignore_ascii_case("accent-color") {
            DashedIdent(crate::Atom::from("accent-color"))
        } else {
            return Err(ParseError::custom(style_traits::StyleParseErrorKind::UnspecifiedError));
        }
    };
    let mut syntax = None;
    if input.try_parse(|i| i.expect_colon()).is_err() {
        let start = input.position();
        loop {
            match input.next() {
                Ok(Token::Colon) => break,
                Ok(_) => continue,
                Err(e) => return Err(e.into()),
            }
        }
        // `slice_from(start)` includes the trailing `:` token; strip the last byte.
        let raw = input.slice_from(start);
        let syntax_slice = raw[..raw.len().saturating_sub(1)].trim();
        let (is_type_fn, descriptor_str) = if syntax_slice.len() >= 6
            && syntax_slice[..5].eq_ignore_ascii_case("type(")
            && syntax_slice.ends_with(')')
        {
            (true, syntax_slice[5..syntax_slice.len() - 1].trim())
        } else {
            (false, syntax_slice)
        };
        let descriptor = Descriptor::from_str(descriptor_str, false).map_err(|err| {
            ParseError::custom(style_traits::StyleParseErrorKind::PropertySyntaxField(err))
        })?;
        if !is_type_fn && descriptor.components.len() > 1 {
            return Err(ParseError::custom(style_traits::StyleParseErrorKind::UnspecifiedError));
        }
        if !descriptor.is_universal() && !descriptor_str.is_empty() {
            let serialized = if is_type_fn && descriptor.components.len() > 1 {
                format!("type({descriptor_str})")
            } else {
                descriptor_str.to_string()
            };
            syntax = Some((descriptor, OwnedStr::from(serialized)));
        }
    }

    let value_str = if input.is_exhausted() {
        String::new()
    } else {
        VariableValue::parse(context, input)?.css
    };

    if let Some((ref descriptor, _)) = syntax {
        let mut p = Parser::new(&value_str);
        if SpecifiedValue::parse_with_context(context, &mut p, descriptor).is_err() {
            return Ok(None);
        }
    }

    Ok(Some(LinkParam {
        name,
        syntax: syntax.map(|(_, s)| s),
        value: LinkParamValue(OwnedStr::from(value_str)),
    }))
}

/// Parses a single `param(...)` function. Returns `Ok(None)` if a typed value
/// fails validation against its declared `<syntax>` (invalidating only that parameter).
pub fn parse_single_param(
    context: &ParserContext,
    input: &mut Parser,
) -> Result<Option<LinkParam>, ParseError> {
    input.expect_function_matching("param")?;
    input.parse_nested_block(|input| parse_param_inner(context, input))
}

impl Parse for LinkParameters {
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
            return Ok(Self::none());
        }

        let params: Vec<LinkParam> = input
            .parse_comma_separated(|input| parse_single_param(context, input))?
            .into_iter()
            .flatten()
            .collect();
        Ok(Self(crate::ArcSlice::from_iter(params.into_iter())))
    }
}

impl ToCss for LinkParam {
    fn to_css<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: Write,
    {
        dest.write_str("param(")?;
        self.name.to_css(dest)?;
        if let Some(ref syntax) = self.syntax {
            dest.write_char(' ')?;
            dest.write_str(syntax)?;
        }
        dest.write_str(": ")?;
        if !self.value.0.is_empty() {
            // Don't use to_css, instead write the raw CSS value without extra quoting.
            dest.write_str(&self.value.0)?;
        }
        dest.write_char(')')
    }
}
