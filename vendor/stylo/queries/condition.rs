/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! A query condition:
//!
//! https://drafts.csswg.org/mediaqueries-4/#typedef-media-condition
//! https://drafts.csswg.org/css-contain-3/#typedef-container-condition

use super::{FeatureFlags, FeatureType, QueryFeatureExpression, QueryStyleRange};
use crate::computed_value_flags::ComputedValueFlags;
use crate::context::QuirksMode;
use crate::custom_properties;
use crate::derives::*;
use crate::dom::AttributeTracker;
use crate::properties::CSSWideKeyword;
use crate::properties_and_values::rule::Descriptors as PropertyDescriptors;
use crate::properties_and_values::value::{
    AllowComputationallyDependent, ComputedValue as ComputedRegisteredValue,
    SpecifiedValue as SpecifiedRegisteredValue,
};
use crate::stylesheets::container_rule::AttrReferenceSet;
use crate::stylesheets::{CssRuleType, CustomMediaEvaluator, Origin, UrlExtraData};
use crate::stylist::Stylist;
use crate::substitution;
use crate::substitution::AttrTaint;
use crate::values::{AtomString, DashedIdent, computed};
use crate::values::computed::ToComputedValue;
use super::anchored::AnchoredQuery;
use crate::{error_reporting::ContextualParseError, parser::Parse, parser::ParserContext};
use cssparser::{
    Parser, SourceLocation, SourcePosition, Token, match_ignore_ascii_case, parse_important,
};
use selectors::kleene_value::KleeneValue;
use servo_arc::Arc;
use std::borrow::Cow;
use std::fmt::{self, Write};
use style_traits::{CssWriter, ParseError, ParsingMode, StyleParseErrorKind, ToCss};

/// A binary `and` or `or` operator.
#[derive(Clone, Copy, Debug, Eq, MallocSizeOf, Parse, PartialEq, ToCss, ToShmem)]
#[allow(missing_docs)]
pub enum Operator {
    And,
    Or,
}

/// Whether to allow an `or` condition or not during parsing.
#[derive(Clone, Copy, Debug, Eq, MallocSizeOf, PartialEq, ToCss)]
enum AllowOr {
    Yes,
    No,
}

#[derive(Clone, Debug, PartialEq, ToShmem)]
enum StyleFeatureValue {
    /// A registered inline style-query operand parsed in its declaration’s early random scope.
    Typed(Arc<SpecifiedRegisteredValue>),
    Value(Option<Arc<custom_properties::SpecifiedValue>>),
    Keyword(CSSWideKeyword),
}

/// Trait for query elements that parse a series of conditions separated by
/// AND or OR operators, or prefixed with NOT.
///
/// This is used by both QueryCondition and StyleQuery as they support similar
/// syntax for combining multiple conditions with a boolean operator.
trait OperationParser: Sized {
    /// https://drafts.csswg.org/mediaqueries-5/#typedef-media-condition or
    /// https://drafts.csswg.org/mediaqueries-5/#typedef-media-condition-without-or
    /// (depending on `allow_or`).
    fn parse_internal(
        context: &ParserContext,
        input: &mut Parser,
        feature_type: FeatureType,
        allow_or: AllowOr,
    ) -> Result<Self, ParseError> {
        if input.try_parse(|i| i.expect_ident_matching("not")).is_ok() {
            let inner_condition = Self::parse_in_parens(context, input, feature_type)?;
            return Ok(Self::new_not(Box::new(inner_condition)));
        }

        let first_condition = Self::parse_in_parens(context, input, feature_type)?;
        let operator = match input.try_parse(Operator::parse) {
            Ok(op) => op,
            Err(..) => return Ok(first_condition),
        };

        if allow_or == AllowOr::No && operator == Operator::Or {
            return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
        }

        let mut conditions = vec![];
        conditions.push(first_condition);
        conditions.push(Self::parse_in_parens(context, input, feature_type)?);

        let delim = match operator {
            Operator::And => "and",
            Operator::Or => "or",
        };

        loop {
            if input.try_parse(|i| i.expect_ident_matching(delim)).is_err() {
                return Ok(Self::new_operation(conditions.into_boxed_slice(), operator));
            }

            conditions.push(Self::parse_in_parens(context, input, feature_type)?);
        }
    }

    // Parse a condition in parentheses, or `<general-enclosed>`.
    fn parse_in_parens(
        context: &ParserContext,
        input: &mut Parser,
        feature_type: FeatureType,
    ) -> Result<Self, ParseError>;

    // Helpers to create the appropriate enum variant of the implementing type:
    // Create a Not result that encapsulates the `inner` condition.
    fn new_not(inner: Box<Self>) -> Self;

    // Create an Operation result with the given list of `conditions` using `operator`.
    fn new_operation(conditions: Box<[Self]>, operator: Operator) -> Self;
}

fn try_parse_block<'i, T, F>(
    context: &ParserContext,
    input: &mut Parser<'i>,
    start: SourcePosition,
    start_location: SourceLocation,
    parse: F,
) -> Option<T>
where
    F: FnOnce(&mut Parser<'i>) -> Result<T, ParseError>,
{
    input
        .try_parse(|input| {
            let result = input.parse_nested_block(parse);
            if let Err(ref e) = result
                && context.error_reporting_enabled()
            {
                // We're about to swallow the error in a `<general-enclosed>` condition, so report
                // it while we can.
                let error =
                    ContextualParseError::InvalidMediaRule(input.slice_from(start), e.clone());
                context.log_css_error(start_location, error);
            }
            result
        })
        .ok()
}

/// https://drafts.csswg.org/css-conditional-5/#typedef-style-query
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToShmem)]
pub enum StyleQuery {
    /// A negation of a condition.
    Not(Box<StyleQuery>),
    /// A set of joint operations.
    Operation(Box<[StyleQuery]>, Operator),
    /// A condition wrapped in parenthesis.
    InParens(Box<StyleQuery>),
    /// A feature query (`--foo: bar` or just `--foo`).
    Feature(StyleFeature),
    /// An unknown "general-enclosed" term.
    GeneralEnclosed(String),
}

impl ToCss for StyleQuery {
    fn to_css<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: fmt::Write,
    {
        match *self {
            StyleQuery::Not(ref c) => {
                dest.write_str("not ")?;
                c.maybe_parenthesized(dest)
            },
            StyleQuery::Operation(ref list, op) => {
                let mut iter = list.iter();
                let item = iter.next().unwrap();
                item.maybe_parenthesized(dest)?;
                for item in iter {
                    dest.write_char(' ')?;
                    op.to_css(dest)?;
                    dest.write_char(' ')?;
                    item.maybe_parenthesized(dest)?;
                }
                Ok(())
            },
            StyleQuery::InParens(ref c) => match &**c {
                StyleQuery::Feature(_) | StyleQuery::InParens(_) => {
                    dest.write_char('(')?;
                    c.to_css(dest)?;
                    dest.write_char(')')
                },
                _ => c.to_css(dest),
            },
            StyleQuery::Feature(ref f) => f.to_css(dest),
            StyleQuery::GeneralEnclosed(ref s) => dest.write_str(s),
        }
    }
}

impl StyleQuery {
    // Helper for to_css when handling values within boolean operators:
    // GeneralEnclosed includes its parens in the string, so we don't need to
    // wrap the value with an additional set here.
    fn maybe_parenthesized<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: fmt::Write,
    {
        if let StyleQuery::GeneralEnclosed(s) = self {
            dest.write_str(s)
        } else {
            dest.write_char('(')?;
            self.to_css(dest)?;
            dest.write_char(')')
        }
    }

    fn enabled(feature_type: FeatureType) -> bool {
        crate::pref!("layout.css.style-queries.enabled") && feature_type == FeatureType::Container
    }

    fn parse(
        context: &ParserContext,
        input: &mut Parser,
        feature_type: FeatureType,
    ) -> Result<Self, ParseError> {
        if let Ok(feature) = input.try_parse(|input| StyleFeature::parse(context, input)) {
            return Ok(Self::Feature(feature));
        }

        let inner = Self::parse_internal(context, input, feature_type, AllowOr::Yes)?;
        Ok(Self::InParens(Box::new(inner)))
    }

    fn parse_in_parenthesis_block(
        context: &ParserContext,
        input: &mut Parser,
    ) -> Result<Self, ParseError> {
        // Base case. Make sure to preserve this error as it's more generally
        // relevant.
        let feature_error = match input.try_parse(|input| StyleFeature::parse(context, input)) {
            Ok(feature) => return Ok(Self::Feature(feature)),
            Err(e) => e,
        };

        if let Ok(inner) = Self::parse(context, input, FeatureType::Container) {
            return Ok(inner);
        }

        Err(feature_error)
    }

    fn matches(
        &self,
        ctx: &computed::Context,
        attribute_tracker: &mut AttributeTracker,
    ) -> KleeneValue {
        ctx.builder
            .add_flags(ComputedValueFlags::DEPENDS_ON_CONTAINER_STYLE_QUERY);
        self.evaluate(&mut |feature| feature.matches(ctx, attribute_tracker))
    }

    fn evaluate(&self, feature: &mut impl FnMut(&StyleFeature) -> KleeneValue) -> KleeneValue {
        match self {
            Self::Feature(f) => feature(f),
            Self::Not(c) => !c.evaluate(feature),
            Self::InParens(c) => c.evaluate(feature),
            Self::Operation(conditions, Operator::And) =>
                KleeneValue::any_false(conditions.iter(), |c| c.evaluate(feature)),
            Self::Operation(conditions, Operator::Or) =>
                KleeneValue::any(conditions.iter(), |c| c.evaluate(feature)),
            Self::GeneralEnclosed(_) => KleeneValue::Unknown,
        }
    }

    fn collect_attribute_references(&self, references: &mut AttrReferenceSet) {
        match self {
            Self::Feature(c) => c.collect_attribute_references(references),
            Self::GeneralEnclosed(_) => {},
            Self::InParens(c) => c.collect_attribute_references(references),
            Self::Not(c) => c.collect_attribute_references(references),
            Self::Operation(c, _) => c
                .iter()
                .for_each(|c| c.collect_attribute_references(references)),
        }
    }
}

impl OperationParser for StyleQuery {
    fn parse_in_parens(
        context: &ParserContext,
        input: &mut Parser,
        feature_type: FeatureType,
    ) -> Result<Self, ParseError> {
        assert!(feature_type == FeatureType::Container);
        input.skip_whitespace();
        let start = input.position();
        let start_location = input.current_source_location();
        match *input.next()? {
            Token::ParenthesisBlock => {
                if let Some(nested) = try_parse_block(context, input, start, start_location, |i| {
                    Self::parse_in_parenthesis_block(context, i)
                }) {
                    return Ok(nested);
                }
                // Accept <ident>: <any-value> as a GeneralEnclosed (which evaluates
                // to false, but does not invalidate the query as a whole).
                input.parse_nested_block(|i| {
                    i.expect_ident()?;
                    i.expect_colon()?;
                    consume_any_value(i)
                })?;
                Ok(Self::GeneralEnclosed(input.slice_from(start).to_owned()))
            },
            _ => Err(ParseError::unexpected_token()),
        }
    }

    fn new_not(inner: Box<Self>) -> Self {
        Self::Not(inner)
    }

    fn new_operation(conditions: Box<[Self]>, operator: Operator) -> Self {
        Self::Operation(conditions, operator)
    }
}

/// A style query feature:
/// https://drafts.csswg.org/css-conditional-5/#typedef-style-feature
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToCss, ToShmem)]
pub enum StyleFeature {
    /// A property name and optional value to match.
    Plain(StyleFeaturePlain),
    /// A style query range expression.
    Range(QueryStyleRange),
}

impl StyleFeature {
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        if let Ok(range) = input.try_parse(|i| QueryStyleRange::parse(context, i)) {
            return Ok(Self::Range(range));
        }

        Ok(Self::Plain(StyleFeaturePlain::parse(context, input)?))
    }

    fn matches(
        &self,
        ctx: &computed::Context,
        attribute_tracker: &mut AttributeTracker,
    ) -> KleeneValue {
        match self {
            Self::Plain(plain) => plain.matches(ctx, attribute_tracker),
            Self::Range(range) => range.evaluate(ctx, attribute_tracker),
        }
    }

    fn collect_attribute_references(&self, references: &mut AttrReferenceSet) {
        match self {
            Self::Plain(plain) => plain.collect_attribute_references(references),
            Self::Range(range) => range.collect_attribute_references(references),
        }
    }
}

/// A style feature consisting of a custom property name and (optionally) value.
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToShmem)]
pub struct StyleFeaturePlain {
    name: custom_properties::Name,
    #[ignore_malloc_size_of = "StyleFeatureValue has an Arc variant"]
    value: StyleFeatureValue,
}

impl ToCss for StyleFeaturePlain {
    fn to_css<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: fmt::Write,
    {
        dest.write_str("--")?;
        crate::values::serialize_atom_identifier(&self.name, dest)?;
        match self.value {
            StyleFeatureValue::Typed(ref value) => {
                dest.write_str(": ")?;
                value.to_css(dest)?;
            },
            StyleFeatureValue::Keyword(k) => {
                dest.write_str(": ")?;
                k.to_css(dest)?;
            },
            StyleFeatureValue::Value(Some(ref v)) => {
                dest.write_str(": ")?;
                v.to_css(dest)?;
            },
            StyleFeatureValue::Value(None) => (),
        }
        Ok(())
    }
}

fn with_powerless_as_missing(mut c: crate::color::AbsoluteColor) -> crate::color::AbsoluteColor {
    use crate::color::{ColorFlags, ColorSpace, convert};
    match c.color_space {
        ColorSpace::Lch if c.c1().is_some_and(|chroma| chroma <= convert::LCH_CHROMA_EPSILON) => {
            c.components.2 = 0.0;
            c.flags.insert(ColorFlags::C2_IS_NONE);
        },
        ColorSpace::Oklch if c.c1().is_some_and(|chroma| chroma <= convert::OKLCH_CHROMA_EPSILON) => {
            c.components.2 = 0.0;
            c.flags.insert(ColorFlags::C2_IS_NONE);
        },
        ColorSpace::Hsl if c.c1().is_some_and(|s| s == 0.0)
            || c.c2().is_some_and(|l| l == 0.0 || l == 100.0) =>
        {
            c.components.0 = 0.0;
            c.flags.insert(ColorFlags::C0_IS_NONE);
        },
        ColorSpace::Hwb if c.c1().zip(c.c2()).is_some_and(|(w, b)| w + b >= 100.0) => {
            c.components.0 = 0.0;
            c.flags.insert(ColorFlags::C0_IS_NONE);
        },
        _ => {},
    }
    c
}

fn computed_color_matches(a: &computed::Color, b: &computed::Color) -> bool {
    if let (Some(aa), Some(ab)) = (a.as_absolute(), b.as_absolute()) {
        if aa.color_space == ab.color_space {
            return with_powerless_as_missing(*aa) == with_powerless_as_missing(*ab);
        }
    }
    a == b
}

fn computed_component_matches(
    a: &crate::properties_and_values::value::ComputedValueComponent,
    b: &crate::properties_and_values::value::ComputedValueComponent,
) -> bool {
    use crate::properties_and_values::value::GenericValueComponent as C;
    match (a, b) {
        (C::Color(ca), C::Color(cb)) => computed_color_matches(ca, cb),
        _ => a == b,
    }
}

fn registered_values_match(
    a: Option<&ComputedRegisteredValue>,
    b: Option<&ComputedRegisteredValue>,
) -> bool {
    use crate::properties_and_values::value::ValueInner;
    let (Some(a), Some(b)) = (a, b) else {
        return a.is_none() && b.is_none();
    };
    match (&a.v, &b.v) {
        (ValueInner::Component(ca), ValueInner::Component(cb)) => computed_component_matches(ca, cb),
        (ValueInner::List(la), ValueInner::List(lb)) => {
            la.multiplier == lb.multiplier
                && la.components.len() == lb.components.len()
                && la
                    .components
                    .iter()
                    .zip(lb.components.iter())
                    .all(|(ca, cb)| computed_component_matches(ca, cb))
        },
        _ => a == b,
    }
}

impl StyleFeaturePlain {
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        let ident = input.expect_ident()?;
        // TODO(emilio): Maybe support non-custom properties?
        let name = match custom_properties::parse_name(ident.as_ref()) {
            Ok(name) => custom_properties::Name::from(name),
            Err(()) => return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError)),
        };
        let value = if input.try_parse(|i| i.expect_colon()).is_ok() {
            input.skip_whitespace();
            if let Ok(keyword) = input.try_parse(|i| CSSWideKeyword::parse(i)) {
                StyleFeatureValue::Keyword(keyword)
            } else if let Some(syntax) = context.property_declaration_context.inline_style_syntax(&name).filter(|s| !s.is_universal())
                && let Ok(value) = input.try_parse(|i| i.parse_until_before(cssparser::Delimiter::Bang,
                    |i| SpecifiedRegisteredValue::parse_with_context(context, i, syntax)))
            {
                let _ = input.try_parse(parse_important);
                StyleFeatureValue::Typed(Arc::new(value))
            } else {
                let value = custom_properties::SpecifiedValue::parse(context, input)?;
                // `!important` is allowed (but ignored) after the value.
                let _ = input.try_parse(parse_important);
                StyleFeatureValue::Value(Some(Arc::new(value)))
            }
        } else {
            StyleFeatureValue::Value(None)
        };
        Ok(Self { name, value })
    }

    fn matches_element(&self, context: &substitution::SubstitutionReplacementContext, attr_tainted: &mut bool) -> bool {
        let ctx = context.computed_context;
        let registration = context.stylist.get_custom_property_registration(&self.name);
        let current = context.substitution_functions.get_var(registration, &self.name);
        *attr_tainted |= current.is_some_and(|v| v.attr_tainted);
        let initial = context.stylist.get_custom_property_initial_values().get(registration, &self.name);
        let inherited = ctx.builder.inherited_style.custom_properties().get(registration, &self.name);
        match &self.value {
            StyleFeatureValue::Typed(value) => {
                registered_values_match(current, Some(&value.as_ref().to_computed_value(ctx)))
            },
            StyleFeatureValue::Value(None) => !registered_values_match(current, initial),
            StyleFeatureValue::Value(Some(value)) => {
                let query = custom_properties::compute_variable_value(value, registration, ctx, None);
                query.is_some() && registered_values_match(query.as_ref(), current)
            },
            StyleFeatureValue::Keyword(CSSWideKeyword::Initial) => {
                registered_values_match(current, initial)
            },
            StyleFeatureValue::Keyword(CSSWideKeyword::Inherit) => {
                *attr_tainted |= inherited.is_some_and(|v| v.attr_tainted);
                registered_values_match(current, inherited)
            },
            StyleFeatureValue::Keyword(CSSWideKeyword::Unset) if registration.inherits() => {
                *attr_tainted |= inherited.is_some_and(|v| v.attr_tainted);
                registered_values_match(current, inherited)
            },
            StyleFeatureValue::Keyword(CSSWideKeyword::Unset) => {
                registered_values_match(current, initial)
            },
            StyleFeatureValue::Keyword(_) => false,
        }
    }

    // Substitute custom-property references in `value`, then re-parse and compute it,
    // and compare against `current_value`.
    fn substitute_and_compare(
        value: &Arc<custom_properties::SpecifiedValue>,
        registration: &PropertyDescriptors,
        stylist: &Stylist,
        ctx: &computed::Context,
        attribute_tracker: &mut AttributeTracker,
        current_value: Option<&ComputedRegisteredValue>,
    ) -> bool {
        let substitution_functions = custom_properties::ComputedSubstitutionFunctions::new(
            Some(ctx.inherited_custom_properties().clone()),
            None,
        );
        let substitution::SubstitutionResult { css, attr_taint } = match substitution::substitute(
            value,
            /* property_id */ None,
            &substitution_functions,
            stylist,
            ctx,
            attribute_tracker,
        ) {
            Ok(sub) => sub,
            Err(_) => return current_value.is_none(),
        };
        if registration.is_universal() {
            return match current_value {
                Some(v) => v.as_universal().is_some_and(|v| v.css == css),
                None => css.is_empty(),
            };
        }
        let mut parser = Parser::new(&css);
        let computed = SpecifiedRegisteredValue::compute(
            &mut parser,
            registration,
            &value.url_data,
            ctx,
            AllowComputationallyDependent::Yes,
            attr_taint,
            /* property_id */ None,
        )
        .ok();
        registered_values_match(computed.as_ref(), current_value)
    }

    fn matches(
        &self,
        ctx: &computed::Context,
        attribute_tracker: &mut AttributeTracker,
    ) -> KleeneValue {
        // FIXME(emilio): Confirm this is the right style to query.
        let registration = match ctx.builder.stylist {
            Some(s) => s.get_custom_property_registration(&self.name),
            None => PropertyDescriptors::unregistered(),
        };
        let current_value = ctx
            .inherited_custom_properties()
            .get(registration, &self.name);
        KleeneValue::from(match self.value {
            StyleFeatureValue::Typed(ref value) => {
                registered_values_match(current_value, Some(&value.as_ref().to_computed_value(ctx)))
            },
            StyleFeatureValue::Value(Some(ref v)) => {
                if ctx.container_info.is_none() {
                    // If no container, custom props are guaranteed-unknown.
                    false
                } else if v.has_references() {
                    let Some(stylist) = ctx.builder.stylist else {
                        return KleeneValue::False;
                    };
                    // If there are --var() references in the query value,
                    // try to substitute them before comparing to current.
                    Self::substitute_and_compare(
                        v,
                        registration,
                        stylist,
                        ctx,
                        attribute_tracker,
                        current_value,
                    )
                } else {
                    registered_values_match(
                        custom_properties::compute_variable_value(
                            v,
                            registration,
                            ctx,
                            /* property_id */ None,
                        )
                        .as_ref(),
                        current_value,
                    )
                }
            },
            StyleFeatureValue::Value(None) => current_value.is_some(),
            StyleFeatureValue::Keyword(kw) => {
                match kw {
                    CSSWideKeyword::Unset => current_value.is_none(),
                    CSSWideKeyword::Initial => {
                        if let Some(initial) = &registration.initial_value {
                            let v = custom_properties::compute_variable_value(
                                initial,
                                registration,
                                ctx,
                                /* property_id */ None,
                            );
                            registered_values_match(v.as_ref(), current_value)
                        } else {
                            current_value.is_none()
                        }
                    },
                    CSSWideKeyword::Inherit => {
                        if let Some(inherited) = ctx
                            .container_info
                            .as_ref()
                            .expect("queries should provide container info")
                            .inherited_style()
                        {
                            inherited.custom_properties().get(registration, &self.name)
                                == current_value
                        } else {
                            false
                        }
                    },
                    // Cascade-dependent keywords, such as revert and revert-layer,
                    // are invalid as values in a style feature, and cause the
                    // container style query to be false.
                    // https://drafts.csswg.org/css-conditional-5/#evaluate-a-style-range
                    CSSWideKeyword::Revert
                    | CSSWideKeyword::RevertLayer
                    | CSSWideKeyword::RevertRule => false,
                }
            },
        })
    }

    fn collect_attribute_references(&self, references: &mut AttrReferenceSet) {
        if let StyleFeatureValue::Value(Some(v)) = &self.value {
            v.collect_attribute_references(references)
        }
    }
}

/// A boolean value for a pref query.
#[derive(
    Clone,
    Debug,
    MallocSizeOf,
    PartialEq,
    Eq,
    Parse,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToShmem,
)]
#[repr(u8)]
#[allow(missing_docs)]
pub enum BoolValue {
    False,
    True,
}

/// Simple values we support for -moz-pref(). We don't want to deal with calc() and other
/// shenanigans for now.
#[derive(
    Clone,
    Debug,
    Eq,
    MallocSizeOf,
    Parse,
    PartialEq,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToShmem,
)]
#[repr(u8)]
pub enum MozPrefFeatureValue<I> {
    /// No pref value, implicitly bool, but also used to represent missing prefs.
    #[css(skip)]
    None,
    /// A bool value.
    Boolean(BoolValue),
    /// An integer value, useful for int prefs.
    Integer(I),
    /// A string pref value.
    String(crate::values::AtomString),
}

type SpecifiedMozPrefFeatureValue = MozPrefFeatureValue<crate::values::specified::Integer>;
/// The computed -moz-pref() value.
pub type ComputedMozPrefFeatureValue = MozPrefFeatureValue<crate::values::computed::Integer>;

/// A custom -moz-pref(<name>, <value>) query feature.
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToShmem)]
pub struct MozPrefFeature {
    name: crate::values::AtomString,
    value: SpecifiedMozPrefFeatureValue,
}

impl MozPrefFeature {
    fn parse(
        context: &ParserContext,
        input: &mut Parser,
        feature_type: FeatureType,
    ) -> Result<Self, ParseError> {
        use crate::parser::Parse;
        if !context.chrome_rules_enabled() || feature_type != FeatureType::Media {
            return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
        }
        let name = AtomString::parse(context, input)?;
        let value = if input.try_parse(|i| i.expect_comma()).is_ok() {
            SpecifiedMozPrefFeatureValue::parse(context, input)?
        } else {
            SpecifiedMozPrefFeatureValue::None
        };
        Ok(Self { name, value })
    }

    #[cfg(feature = "gecko")]
    fn matches(&self, ctx: &computed::Context) -> KleeneValue {
        use crate::values::computed::ToComputedValue;
        let value = self.value.to_computed_value(ctx);
        KleeneValue::from(unsafe {
            crate::gecko_bindings::bindings::Gecko_EvalMozPrefFeature(self.name.as_ptr(), &value)
        })
    }

    #[cfg(feature = "servo")]
    fn matches(&self, _: &computed::Context) -> KleeneValue {
        KleeneValue::Unknown
    }
}

impl ToCss for MozPrefFeature {
    fn to_css<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: fmt::Write,
    {
        self.name.to_css(dest)?;
        if !matches!(self.value, MozPrefFeatureValue::None) {
            dest.write_str(", ")?;
            self.value.to_css(dest)?;
        }
        Ok(())
    }
}

/// Represents a condition.
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToShmem)]
pub enum QueryCondition {
    /// A simple feature expression, implicitly parenthesized.
    Feature(QueryFeatureExpression),
    /// A custom media query reference in a boolean context, implicitly parenthesized.
    Custom(DashedIdent),
    /// A negation of a condition.
    Not(Box<QueryCondition>),
    /// A set of joint operations.
    Operation(Box<[QueryCondition]>, Operator),
    /// A condition wrapped in parenthesis.
    InParens(Box<QueryCondition>),
    /// A <style> query.
    Style(StyleQuery),
    /// pyro: an `anchored()` query on the applied fallback option (CSS Anchor Positioning 2).
    Anchored(AnchoredQuery),
    /// pyro: a `scroll-state()` query: its condition, and whether that is a bare
    /// `<scroll-state-feature>` (`scroll-state(scrollable: top)`), which serializes without
    /// parentheses.
    ScrollState(Box<QueryCondition>, bool),
    /// A -moz-pref() query.
    MozPref(MozPrefFeature),
    /// [ <function-token> <any-value>? ) ] | [ ( <any-value>? ) ]
    GeneralEnclosed(String, UrlExtraData, FeatureFlags),
}

impl ToCss for QueryCondition {
    fn to_css<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: fmt::Write,
    {
        match *self {
            // NOTE(emilio): QueryFeatureExpression already includes the
            // parenthesis.
            Self::Feature(ref f) => f.to_css(dest),
            Self::Custom(ref name) => {
                dest.write_char('(')?;
                name.to_css(dest)?;
                dest.write_char(')')
            },
            Self::Not(ref c) => {
                dest.write_str("not ")?;
                c.to_css(dest)
            },
            Self::InParens(ref c) => {
                dest.write_char('(')?;
                c.to_css(dest)?;
                dest.write_char(')')
            },
            Self::Style(ref c) => {
                dest.write_str("style(")?;
                c.to_css(dest)?;
                dest.write_char(')')
            },
            Self::Anchored(ref query) => {
                dest.write_str("anchored(")?;
                query.to_css(dest)?;
                dest.write_char(')')
            },
            Self::ScrollState(ref c, bare) => {
                dest.write_str("scroll-state(")?;
                match **c {
                    Self::Feature(ref f) if bare => f.to_css_unparenthesized(dest)?,
                    ref c => c.to_css(dest)?,
                }
                dest.write_char(')')
            },
            Self::MozPref(ref c) => {
                dest.write_str("-moz-pref(")?;
                c.to_css(dest)?;
                dest.write_char(')')
            },
            Self::Operation(ref list, op) => {
                let mut iter = list.iter();
                iter.next().unwrap().to_css(dest)?;
                for item in iter {
                    dest.write_char(' ')?;
                    op.to_css(dest)?;
                    dest.write_char(' ')?;
                    item.to_css(dest)?;
                }
                Ok(())
            },
            Self::GeneralEnclosed(ref s, ..) => dest.write_str(s),
        }
    }
}

/// <https://drafts.csswg.org/css-syntax-3/#typedef-any-value>
fn consume_any_value(input: &mut Parser) -> Result<(), ParseError> {
    input.expect_no_error_token().map_err(Into::into)
}

impl QueryCondition {
    /// Parse a single condition.
    pub fn parse(
        context: &ParserContext,
        input: &mut Parser,
        feature_type: FeatureType,
    ) -> Result<Self, ParseError> {
        Self::parse_internal(context, input, feature_type, AllowOr::Yes)
    }

    fn visit<F>(&self, visitor: &mut F)
    where
        F: FnMut(&Self),
    {
        visitor(self);
        match *self {
            Self::Custom(..)
            | Self::Feature(..)
            | Self::GeneralEnclosed(..)
            | Self::Style(..)
            | Self::Anchored(..)
            | Self::ScrollState(..)
            | Self::MozPref(..) => {},
            Self::Not(ref cond) => cond.visit(visitor),
            Self::Operation(ref conds, _op) => {
                for cond in conds.iter() {
                    cond.visit(visitor);
                }
            },
            Self::InParens(ref cond) => cond.visit(visitor),
        }
    }

    /// pyro: whether the condition has an unknown or unsupported part: a `<general-enclosed>`,
    /// except one with substitution references (`var()`, `attr()`, `env()`), which is parsed
    /// again once they are substituted at match time (`matches_general`). A container query with
    /// one selects no query container (CSS Conditional 5 § 7.1).
    pub fn contains_unknown(&self, context: &ParserContext) -> bool {
        let mut unknown = false;
        self.visit(&mut |condition| {
            if let Self::GeneralEnclosed(ref text, ..) = *condition
                && !unknown
            {
                let references = custom_properties::SpecifiedValue::parse(context, &mut Parser::new(text))
                    .is_ok_and(|value| value.has_references());
                unknown = !references;
            }
        });
        unknown
    }

    /// Returns the union of all flags in the expression. This is useful for
    /// container queries.
    pub fn cumulative_flags(&self) -> FeatureFlags {
        let mut result = FeatureFlags::empty();
        self.visit(&mut |condition| match condition {
            Self::Style(..) => result.insert(FeatureFlags::STYLE),
            Self::Anchored(..) => result.insert(FeatureFlags::ANCHORED),
            Self::ScrollState(..) => result.insert(FeatureFlags::SCROLL_STATE),
            Self::Feature(f) => result.insert(f.feature_flags()),
            Self::GeneralEnclosed(_, _, flags) => result.insert(*flags),
            _ => {},
        });
        result
    }

    /// Parse a single condition, disallowing `or` expressions.
    ///
    /// To be used from the legacy query syntax.
    pub fn parse_disallow_or(
        context: &ParserContext,
        input: &mut Parser,
        feature_type: FeatureType,
    ) -> Result<Self, ParseError> {
        Self::parse_internal(context, input, feature_type, AllowOr::No)
    }

    fn parse_in_parenthesis_block(
        context: &ParserContext,
        input: &mut Parser,
        feature_type: FeatureType,
    ) -> Result<Self, ParseError> {
        // Base case. Make sure to preserve this error as it's more generally
        // relevant.
        let feature_error = match input.try_parse(|input| {
            QueryFeatureExpression::parse_in_parenthesis_block(context, input, feature_type)
        }) {
            Ok(expr) => return Ok(Self::Feature(expr)),
            Err(e) => e,
        };
        if crate::pref!("layout.css.custom-media.enabled")
            && let Ok(custom) = input.try_parse(|input| DashedIdent::parse(context, input))
        {
            return Ok(Self::Custom(custom));
        }
        if let Ok(inner) = Self::parse(context, input, feature_type) {
            return Ok(Self::InParens(Box::new(inner)));
        }
        Err(feature_error)
    }

    /// Whether this condition matches the device and quirks mode.
    /// https://drafts.csswg.org/mediaqueries/#evaluating
    /// https://drafts.csswg.org/mediaqueries/#typedef-general-enclosed
    /// Kleene 3-valued logic is adopted here due to the introduction of
    /// <general-enclosed>.
    pub fn matches(
        &self,
        context: &computed::Context,
        custom: &mut CustomMediaEvaluator,
        attribute_tracker: &mut AttributeTracker,
    ) -> KleeneValue {
        match *self {
            Self::Custom(ref f) => custom.matches(f, context),
            Self::Feature(ref f) => f.matches(context),
            Self::GeneralEnclosed(ref str, ref url_data, _) => {
                self.matches_general(str, url_data, context, custom, attribute_tracker)
            },
            Self::InParens(ref c) => c.matches(context, custom, attribute_tracker),
            Self::Not(ref c) => !c.matches(context, custom, attribute_tracker),
            Self::Style(ref c) => c.matches(context, attribute_tracker),
            Self::Anchored(ref query) => context.container_info.as_ref().map_or(KleeneValue::Unknown, |info| {
                query.matches(info.fallback.as_ref(), info.wm, info.anchored_cb_wm).into()
            }),
            // pyro: its features read the container's scroll state (`ContainerInfo::scrollable`).
            Self::ScrollState(ref c, _) => c.matches(context, custom, attribute_tracker),
            Self::MozPref(ref c) => c.matches(context),
            Self::Operation(ref conditions, op) => {
                debug_assert!(!conditions.is_empty(), "We never create an empty op");
                match op {
                    Operator::And => KleeneValue::any_false(conditions.iter(), |c| {
                        c.matches(context, custom, attribute_tracker)
                    }),
                    Operator::Or => KleeneValue::any(conditions.iter(), |c| {
                        c.matches(context, custom, attribute_tracker)
                    }),
                }
            },
        }
    }

    /// For a condition that was parsed as GeneralEnclosed, try applying custom-property
    /// substitution and re-parse the result.
    fn matches_general(
        &self,
        css_text: &str,
        url_data: &UrlExtraData,
        context: &computed::Context,
        custom: &mut CustomMediaEvaluator,
        attribute_tracker: &mut AttributeTracker,
    ) -> KleeneValue {
        // This only applies (currently, at least) to container queries.
        if !context.in_container_query {
            return KleeneValue::Unknown;
        }

        let stylist = context
            .builder
            .stylist
            .expect("container query should provide a Stylist");

        // TODO(Bug 2087381) - Need to propagate the stylesheet's namespaces through here
        // in order to support namespaced `attr()` functions in container query conditions.
        let mut parser_context = ParserContext::new(
            Origin::Author,
            url_data,
            Some(CssRuleType::Container),
            ParsingMode::DEFAULT,
            QuirksMode::NoQuirks,
            /* namespaces = */ Default::default(),
            /* error_reporter = */ None,
            /* use_counters = */ None,
            AttrTaint::default(),
        );

        // Parse the text as a custom-property value to identify references.
        let value = match custom_properties::SpecifiedValue::parse(
            &parser_context,
            &mut Parser::new(css_text),
        ) {
            Ok(val) => val,
            Err(_) => return KleeneValue::Unknown,
        };

        // If no references, we're not going to end up with a new result, just bail out.
        if !value.has_references() {
            return KleeneValue::Unknown;
        }

        // Substitute var() functions if possible.
        let substitution_functions = custom_properties::ComputedSubstitutionFunctions::new(
            Some(context.inherited_custom_properties().clone()),
            None,
        );
        let substitution::SubstitutionResult { css, attr_taint } = match substitution::substitute(
            &value,
            /* property_id */ None,
            &substitution_functions,
            stylist,
            context,
            attribute_tracker,
        ) {
            Ok(sub) => sub,
            Err(_) => return KleeneValue::Unknown,
        };
        parser_context.attr_tainted_regions = Cow::Owned(attr_taint);

        // Re-parse the result as a query-condition, and evaluate it.
        match Self::parse(
            &parser_context,
            &mut Parser::new(&css),
            FeatureType::Container,
        ) {
            Ok(Self::GeneralEnclosed(..)) => {
                // If the result is still GeneralEnclosed, the query is unknown.
                KleeneValue::Unknown
            },
            Ok(query) => query.matches(context, custom, attribute_tracker),
            Err(_) => KleeneValue::Unknown,
        }
    }

    /// Collect the attribute references in this query condition, if any.
    pub fn collect_attribute_references(&self, references: &mut AttrReferenceSet) {
        if let QueryCondition::Style(c) = self {
            c.collect_attribute_references(references)
        }
    }
}

impl OperationParser for QueryCondition {
    /// Parse a condition in parentheses, or `<general-enclosed>`.
    ///
    /// https://drafts.csswg.org/mediaqueries/#typedef-media-in-parens
    fn parse_in_parens(
        context: &ParserContext,
        input: &mut Parser,
        feature_type: FeatureType,
    ) -> Result<Self, ParseError> {
        input.skip_whitespace();
        let start = input.position();
        let start_location = input.current_source_location();
        let mut flags = FeatureFlags::empty();
        match *input.next()? {
            Token::ParenthesisBlock => {
                let nested = try_parse_block(context, input, start, start_location, |input| {
                    Self::parse_in_parenthesis_block(context, input, feature_type)
                });
                if let Some(nested) = nested {
                    return Ok(nested);
                }
            },
            Token::Function(ref name) => {
                match_ignore_ascii_case! { name,
                    "anchored" if feature_type == FeatureType::Container => {
                        if let Some(query) = try_parse_block(context, input, start, start_location, |input| {
                            AnchoredQuery::parse(context, input)
                        }) { return Ok(Self::Anchored(query)); }
                        flags.insert(FeatureFlags::ANCHORED);
                    },
                    // pyro: CSS Conditional 5 § 7.3: `scroll-state( <scroll-state-query> )`, a
                    // condition of scroll-state features or a bare one.
                    "scroll-state" if feature_type == FeatureType::Container
                        && crate::pref!("layout.css.scroll-state.enabled") =>
                    {
                        let query = try_parse_block(context, input, start, start_location, |input| {
                            if let Ok(feature) = input.try_parse(|input| {
                                QueryFeatureExpression::parse_in_parenthesis_block(
                                    context,
                                    input,
                                    FeatureType::ScrollState,
                                )
                            }) {
                                return Ok(Self::ScrollState(Box::new(Self::Feature(feature)), true));
                            }
                            let condition = Self::parse(context, input, FeatureType::ScrollState)?;
                            Ok(Self::ScrollState(Box::new(condition), false))
                        });
                        if let Some(query) = query {
                            return Ok(query);
                        }
                        flags.insert(FeatureFlags::SCROLL_STATE);
                    },
                    "style" if StyleQuery::enabled(feature_type) => {
                        let query = try_parse_block(context, input, start, start_location, |input| {
                            StyleQuery::parse(context, input, feature_type)
                        });
                        if let Some(query) = query {
                            return Ok(Self::Style(query));
                        }
                        flags.insert(FeatureFlags::STYLE);
                    },
                    "-moz-pref" => {
                        let feature = try_parse_block(context, input, start, start_location, |input| {
                            MozPrefFeature::parse(context, input, feature_type)
                        });
                        if let Some(feature) = feature {
                            return Ok(Self::MozPref(feature));
                        }
                    },
                    _ => {},
                }
            },
            _ => return Err(ParseError::unexpected_token()),
        }
        input.parse_nested_block(consume_any_value)?;
        Ok(Self::GeneralEnclosed(
            input.slice_from(start).to_owned(),
            context.url_data.clone(),
            flags,
        ))
    }

    fn new_not(inner: Box<Self>) -> Self {
        Self::Not(inner)
    }

    fn new_operation(conditions: Box<[Self]>, operator: Operator) -> Self {
        Self::Operation(conditions, operator)
    }
}

/// A computed-time if() test. Its tokens have already undergone arbitrary substitution.
pub(crate) enum IfCondition {
    Else,
    Not(Box<Self>),
    Operation(Box<[Self]>, Operator),
    Style(StyleQuery),
    Media(QueryCondition),
    Supports(crate::stylesheets::supports_rule::SupportsCondition),
    Navigation(crate::stylesheets::NavigationCondition),
    Unknown,
}

impl IfCondition {
    pub(crate) fn parse(cx: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        if input.try_parse(|i| i.expect_ident_matching("else")).is_ok() {
            return Ok(Self::Else);
        }
        Self::parse_internal(cx, input, FeatureType::Container, AllowOr::Yes)
    }

    /// Walks only the predicates needed to determine the result. The cascade uses the
    /// same walk as substitution so untaken boolean arms add no cycle edges.
    pub(crate) fn evaluate(&self, f: &mut impl FnMut(IfPredicate) -> KleeneValue) -> KleeneValue {
        match self {
            Self::Else => KleeneValue::True,
            Self::Unknown => KleeneValue::Unknown,
            Self::Not(c) => !c.evaluate(f),
            Self::Operation(conditions, Operator::And) =>
                KleeneValue::any_false(conditions.iter(), |c| c.evaluate(f)),
            Self::Operation(conditions, Operator::Or) =>
                KleeneValue::any(conditions.iter(), |c| c.evaluate(f)),
            Self::Style(q) => q.evaluate(&mut |feature| f(IfPredicate::Style(feature))),
            Self::Media(q) => f(IfPredicate::Media(q)),
            Self::Supports(q) => f(IfPredicate::Supports(q)),
            Self::Navigation(q) => f(IfPredicate::Navigation(q)),
        }
    }
}

pub(crate) enum IfPredicate<'a> {
    Style(&'a StyleFeature),
    Media(&'a QueryCondition),
    Supports(&'a crate::stylesheets::supports_rule::SupportsCondition),
    Navigation(&'a crate::stylesheets::NavigationCondition),
}

impl IfPredicate<'_> {
    pub(crate) fn for_each_property(&self, f: &mut impl FnMut(custom_properties::Name)) {
        match self {
            Self::Style(StyleFeature::Plain(p)) => f(p.name.clone()),
            Self::Style(StyleFeature::Range(r)) => r.for_each_custom_property(f),
            _ => {},
        }
    }

    pub(crate) fn matches(
        &self,
        source: &custom_properties::VariableValue,
        cx: &mut substitution::SubstitutionReplacementContext,
        attr_tainted: &mut bool,
        cyclic: &mut bool,
    ) -> KleeneValue {
        match self {
            Self::Style(feature) => {
                let active_frame = cx.function_frame.clone().or_else(|| {
                    cx.mixin_frame.clone().filter(|f| match feature {
                        StyleFeature::Plain(p) => f.has_binding(&p.name),
                        StyleFeature::Range(r) => {
                            let mut found = false;
                            r.for_each_custom_property(&mut |n| found |= f.has_binding(&n));
                            found
                        },
                    })
                });
                if let Some(frame) = active_frame {
                    return match feature {
                        StyleFeature::Plain(p) => {
                            if frame.guarded(&p.name) {
                                *cyclic = true;
                                return KleeneValue::False;
                            }
                            let current = frame.query_value(&p.name, cx);
                            *attr_tainted |= current.as_ref().is_some_and(|(_, taint)| *taint);
                            let current = current.as_ref().map(|(v, _)| v.css.as_str());
                            match &p.value {
                                StyleFeatureValue::Value(None) => {
                                    // Boolean style(--x): true iff `--x` is not its initial value.
                                    // For a local or parameter in the call stack, the guaranteed-invalid
                                    // value (`None`) is initial; otherwise fall back to `@property`'s initial.
                                    match frame.effective_syntax(&p.name) {
                                        Some(_) => current.is_some(),
                                        None => {
                                            let reg = cx.stylist.get_custom_property_registration(&p.name);
                                            let initial = reg.initial_value.as_ref().map(|v| v.css.as_str());
                                            current != initial
                                        },
                                    }
                                },
                                StyleFeatureValue::Value(Some(v)) => {
                                    let syntax = match frame.effective_syntax(&p.name) {
                                        Some(s) => s,
                                        None => {
                                            let reg = cx.stylist.get_custom_property_registration(&p.name);
                                            if reg.is_universal() { None } else { reg.syntax.as_ref() }
                                        },
                                    };
                                    if let Some(syntax) = syntax.filter(|s| !s.is_universal()) {
                                        let parser_cx = cx.parser_context(&v.url_data);
                                        let computed_expected = crate::properties_and_values::value::SpecifiedValue::parse_with_context(
                                            &parser_cx,
                                            &mut Parser::new(&v.css),
                                            syntax,
                                        )
                                        .ok()
                                        .map(|sv| sv.to_computed_value(cx.computed_context).to_css_string());
                                        current == computed_expected.as_deref()
                                    } else {
                                        current == Some(v.css.as_str())
                                    }
                                },
                                StyleFeatureValue::Typed(v) => current == Some(v.as_ref().to_computed_value(cx.computed_context).to_css_string().as_str()),
                                StyleFeatureValue::Keyword(CSSWideKeyword::Initial) => current == frame.initial(&p.name).as_ref().map(|(v, _)| v.css.as_str()),
                                StyleFeatureValue::Keyword(CSSWideKeyword::Inherit | CSSWideKeyword::Unset) => {
                                    let outer = frame.outer(&p.name, cx);
                                    *attr_tainted |= outer.as_ref().is_some_and(|(_, taint)| *taint);
                                    current == outer.as_ref().map(|(v, _)| v.css.as_str())
                                }
                                StyleFeatureValue::Keyword(_) => false,
                            }.into()
                        },
                        StyleFeature::Range(r) => {
                            let mut values = cx.substitution_functions.clone();
                            let mut guarded = false;
                            r.for_each_custom_property(&mut |name| {
                                let reg = cx.stylist.get_custom_property_registration(&name);
                                if frame.guarded(&name) { guarded = true; return; }
                                if let Some((v, tainted)) = frame.query_value(&name, cx) {
                                    let mut value = ComputedRegisteredValue::universal(Arc::new(v));
                                    value.attr_tainted |= tainted;
                                    values.insert_var(reg, &name, value);
                                } else { values.remove_var(reg, &name); }
                            });
                            if guarded {
                                *cyclic = true;
                                KleeneValue::False
                            } else {
                                r.evaluate_with_properties(cx.computed_context, cx.attribute_tracker, &values.custom_properties, attr_tainted)
                            }
                        },
                    };
                }
                // Active properties still contain their specified substitutions. Other
                // properties queried by this predicate have been visited before this call.
                let mut guarded = false;
                self.for_each_property(&mut |name| {
                    let registration = cx.stylist.get_custom_property_registration(&name);
                    guarded |= cx.seen.contains(&name)
                        || matches!(cx.property_id, Some(crate::properties::PropertyIdRef::Custom(n)) if *n == name)
                        || cx.substitution_functions.get_var(registration, &name)
                            .and_then(|v| v.as_universal()).is_some_and(|v| v.has_references());
                });
                if guarded {
                    return KleeneValue::False;
                }
                match feature {
                    StyleFeature::Plain(p) => p.matches_element(cx, attr_tainted).into(),
                    StyleFeature::Range(r) => r.evaluate_with_properties(
                        cx.computed_context, cx.attribute_tracker, &cx.substitution_functions.custom_properties, attr_tainted),
                }
            },
            Self::Media(q) => {
                #[cfg(feature = "servo")]
                cx.stylist.device().note_style_media_condition();
                cx.computed_context.builder.add_flags(ComputedValueFlags::USES_VIEWPORT_UNITS);
                computed::Context::for_media_query_evaluation(cx.stylist.device(), cx.computed_context.quirks_mode,
                    |ctx| q.matches(ctx, &mut CustomMediaEvaluator::none(), cx.attribute_tracker))
            },
            Self::Supports(q) => cx.parser_context(&source.url_data)
                .nest_for_rule(CssRuleType::Style, |parser| q.eval(parser)).into(),
            Self::Navigation(q) => {
                q.evaluate(cx.stylist.device(), Some(cx.stylist.cascade_data()))
            },
        }
    }
}

impl OperationParser for IfCondition {
    fn parse_in_parens(cx: &ParserContext, input: &mut Parser, feature_type: FeatureType) -> Result<Self, ParseError> {
        match input.next()?.clone() {
            Token::ParenthesisBlock => input.parse_nested_block(|i| Self::parse_internal(cx, i, feature_type, AllowOr::Yes)),
            Token::Function(name) => input.parse_nested_block(|i| {
                match_ignore_ascii_case! { &name,
                    "style" => StyleQuery::parse(cx, i, FeatureType::Container).map(Self::Style),
                    "supports" => crate::stylesheets::supports_rule::parse_condition_or_declaration(i).map(Self::Supports),
                    "navigation" => crate::stylesheets::NavigationCondition::parse_in_if(cx, i).map(Self::Navigation),
                    "media" => {
                        if let Ok(f) = i.try_parse(|i| i.parse_entirely(|i| QueryFeatureExpression::parse_in_parenthesis_block(cx, i, FeatureType::Media))) {
                            Ok(Self::Media(QueryCondition::Feature(f)))
                        } else {
                            QueryCondition::parse(cx, i, FeatureType::Media).map(Self::Media)
                        }
                    },
                    _ => { consume_any_value(i)?; Ok(Self::Unknown) }
                }
            }),
            _ => Err(ParseError::unexpected_token()),
        }
    }

    fn new_not(inner: Box<Self>) -> Self { Self::Not(inner) }
    fn new_operation(conditions: Box<[Self]>, operator: Operator) -> Self { Self::Operation(conditions, operator) }
}
