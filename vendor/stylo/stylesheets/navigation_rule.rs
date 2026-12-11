/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The [`@navigation`][nav] at-rule and `if(navigation(...))` condition.
//!
//! [nav]: https://drafts.csswg.org/css-navigation-1/#at-navigation

use crate::Atom;
use crate::derives::*;
use crate::device::Device;
use crate::parser::{Parse, ParserContext};
use crate::shared_lock::{DeepCloneWithLock, Locked, SharedRwLock, SharedRwLockReadGuard, ToCssWithGuard};
use crate::stylesheets::location_rule::{url_matches_name, url_matches_pattern_str};
use crate::stylesheets::{CssRules, LocationRule, UrlExtraData};
use crate::values::DashedIdent;
use cssparser::{Parser, SourceLocation, Token, match_ignore_ascii_case, serialize_string};
use selectors::kleene_value::KleeneValue;
use servo_arc::Arc;
use std::fmt::{self, Write};
use style_traits::{CssStringWriter, CssWriter, ParseError, StyleParseErrorKind, ToCss};

/// A location target inside `@navigation (...)`: `--name`, `url(...)`, or `url-pattern(...)`.
#[derive(Clone, Debug, MallocSizeOf, ToShmem)]
pub enum NavigationLocation {
    /// A `--custom-ident` referencing `@location --name`.
    Name(DashedIdent),
    /// `url("...")` matched against `url_data` base.
    Url {
        /// Original specified URL string (for canonical serialization).
        raw: Box<str>,
        /// Stylesheet / declaration base URL.
        #[ignore_malloc_size_of = "Arc"]
        url_data: UrlExtraData,
    },
    /// `url-pattern("...")` matched against `url_data` base.
    UrlPattern {
        /// Pattern constructor string.
        raw: Box<str>,
        /// Stylesheet / declaration base URL.
        #[ignore_malloc_size_of = "Arc"]
        url_data: UrlExtraData,
    },
}

impl ToCss for NavigationLocation {
    fn to_css<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: Write,
    {
        match self {
            Self::Name(ident) => ident.to_css(dest),
            Self::Url { raw, .. } => {
                dest.write_str("url(")?;
                serialize_string(raw, dest)?;
                dest.write_char(')')
            },
            Self::UrlPattern { raw, .. } => {
                dest.write_str("url-pattern(")?;
                serialize_string(raw, dest)?;
                dest.write_char(')')
            },
        }
    }
}

impl NavigationLocation {
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        if let Ok(ident) = input.try_parse(|i| DashedIdent::parse(context, i)) {
            return Ok(Self::Name(ident));
        }
        if let Ok(url) = input.try_parse(|i| i.expect_url()) {
            return Ok(Self::Url {
                raw: url.as_ref().to_owned().into_boxed_str(),
                url_data: context.url_data.clone(),
            });
        }
        let pat = input.try_parse(|i| {
            i.expect_function_matching("url-pattern")?;
            i.parse_nested_block(|p| Ok(p.expect_string()?.as_ref().to_owned()))
        })?;
        Ok(Self::UrlPattern {
            raw: pat.into_boxed_str(),
            url_data: context.url_data.clone(),
        })
    }

    fn matches<'a>(&self, target: &::url::Url, lookup: &impl Fn(&Atom) -> Option<&'a LocationRule>) -> bool {
        match self {
            Self::Name(ident) => lookup(&ident.0).is_some_and(|rule| {
                crate::stylesheets::location_rule::url_matches_location_rule(target, rule)
            }),
            Self::Url { raw, url_data } => {
                let Ok(expected) = url_data.0.join(raw) else {
                    return false;
                };
                *target == expected
            },
            Self::UrlPattern { raw, url_data } => {
                url_matches_pattern_str(target, raw, Some((*url_data.0).clone()))
            },
        }
    }
}

/// A single test predicate inside `@navigation`: `at:`, `from:`, `to:`, or `between:`.
#[derive(Clone, Debug, MallocSizeOf, ToShmem)]
pub enum NavigationTest {
    /// `(at: <location>)`
    At(NavigationLocation),
    /// `(from: <location>)`
    From(NavigationLocation),
    /// `(to: <location>)`
    To(NavigationLocation),
    /// `(between: <location> and <location>)`
    Between(NavigationLocation, NavigationLocation),
}

impl ToCss for NavigationTest {
    fn to_css<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: Write,
    {
        match self {
            Self::At(loc) => {
                dest.write_str("at: ")?;
                loc.to_css(dest)
            },
            Self::From(loc) => {
                dest.write_str("from: ")?;
                loc.to_css(dest)
            },
            Self::To(loc) => {
                dest.write_str("to: ")?;
                loc.to_css(dest)
            },
            Self::Between(a, b) => {
                dest.write_str("between: ")?;
                a.to_css(dest)?;
                dest.write_str(" and ")?;
                b.to_css(dest)
            },
        }
    }
}

impl NavigationTest {
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        let ident = input.expect_ident_cloned()?;
        input.expect_colon()?;
        match_ignore_ascii_case! { &ident,
            "at" => Ok(Self::At(NavigationLocation::parse(context, input)?)),
            "from" => Ok(Self::From(NavigationLocation::parse(context, input)?)),
            "to" => Ok(Self::To(NavigationLocation::parse(context, input)?)),
            "between" => {
                let first = NavigationLocation::parse(context, input)?;
                input.expect_ident_matching("and")?;
                let second = NavigationLocation::parse(context, input)?;
                Ok(Self::Between(first, second))
            },
            _ => Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError)),
        }
    }

    fn matches<'a>(&self, device: &Device, lookup: &impl Fn(&Atom) -> Option<&'a LocationRule>) -> bool {
        let urls = device.navigation_urls();
        match self {
            Self::At(loc) => urls.at.as_deref().is_some_and(|u| loc.matches(u, lookup)),
            Self::From(loc) => urls.from.as_deref().is_some_and(|u| loc.matches(u, lookup)),
            Self::To(loc) => urls.to.as_deref().is_some_and(|u| loc.matches(u, lookup)),
            Self::Between(a, b) => match (urls.from.as_deref(), urls.to.as_deref()) {
                (Some(from), Some(to)) => {
                    (a.matches(from, lookup) && b.matches(to, lookup))
                        || (b.matches(from, lookup) && a.matches(to, lookup))
                },
                _ => false,
            },
        }
    }
}

/// Boolean operator combining navigation conditions.
#[derive(Clone, Copy, Debug, Eq, MallocSizeOf, PartialEq, ToShmem)]
pub enum NavigationOperator {
    /// `and`
    And,
    /// `or`
    Or,
}

/// Boolean navigation condition tree for `@navigation` and `if(navigation(...))`.
#[derive(Clone, Debug, MallocSizeOf, ToShmem)]
pub enum NavigationCondition {
    /// `(<navigation-test>)`
    Test(NavigationTest),
    /// `(<nested-condition>)`
    Parenthesized(Box<Self>),
    /// `not <condition>`
    Not(Box<Self>),
    /// `<cond> and/or <cond> ...`
    Operation(Box<[Self]>, NavigationOperator),
    /// `<general-enclosed>`: valid syntax that evaluates to `Unknown` (never matches).
    Unknown(String),
}

impl ToCss for NavigationCondition {
    fn to_css<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: Write,
    {
        match self {
            Self::Test(t) => {
                dest.write_char('(')?;
                t.to_css(dest)?;
                dest.write_char(')')
            },
            Self::Parenthesized(inner) => {
                dest.write_char('(')?;
                inner.to_css(dest)?;
                dest.write_char(')')
            },
            Self::Not(inner) => {
                dest.write_str("not ")?;
                inner.to_css(dest)
            },
            Self::Operation(items, op) => {
                let sep = match op {
                    NavigationOperator::And => " and ",
                    NavigationOperator::Or => " or ",
                };
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        dest.write_str(sep)?;
                    }
                    item.to_css(dest)?;
                }
                Ok(())
            },
            Self::Unknown(raw) => {
                dest.write_char('(')?;
                dest.write_str(raw)?;
                dest.write_char(')')
            },
        }
    }
}

fn consume_any_value(input: &mut Parser) -> Result<(), ParseError> {
    input.expect_no_error_token().map_err(|err| err.into())
}

impl NavigationCondition {
    /// Parses a `@navigation <condition>` prelude.
    pub fn parse_prelude(
        context: &ParserContext,
        input: &mut Parser,
    ) -> Result<Self, ParseError> {
        let cond = Self::parse_condition(context, input)?;
        input.expect_exhausted()?;
        Ok(cond)
    }

    /// Parses the inside of `navigation(...)` inside `if()`, allowing a bare `<navigation-test>`.
    pub fn parse_in_if(
        context: &ParserContext,
        input: &mut Parser,
    ) -> Result<Self, ParseError> {
        if let Ok(test) = input.try_parse(|i| -> Result<Self, ParseError> {
            let t = NavigationTest::parse(context, i)?;
            i.expect_exhausted()?;
            Ok(Self::Test(t))
        }) {
            return Ok(test);
        }
        Self::parse_prelude(context, input)
    }

    fn parse_condition(
        context: &ParserContext,
        input: &mut Parser,
    ) -> Result<Self, ParseError> {
        if input.try_parse(|i| i.expect_ident_matching("not")).is_ok() {
            let inner = Self::parse_in_parens(context, input)?;
            return Ok(Self::Not(Box::new(inner)));
        }
        let first = Self::parse_in_parens(context, input)?;
        let Ok(op_kw) = input.try_parse(|i| i.expect_ident_cloned()) else {
            return Ok(first);
        };
        let op = match_ignore_ascii_case! { &op_kw,
            "and" => NavigationOperator::And,
            "or" => NavigationOperator::Or,
            _ => return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError)),
        };
        let mut items = vec![first, Self::parse_in_parens(context, input)?];
        loop {
            let state = input.state();
            let Ok(next_kw) = input.try_parse(|i| i.expect_ident_cloned()) else {
                break;
            };
            let next_op = match_ignore_ascii_case! { &next_kw,
                "and" => NavigationOperator::And,
                "or" => NavigationOperator::Or,
                _ => {
                    input.reset(&state);
                    break;
                },
            };
            if next_op != op {
                return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
            }
            items.push(Self::parse_in_parens(context, input)?);
        }
        Ok(Self::Operation(items.into_boxed_slice(), op))
    }

    fn parse_in_parens(
        context: &ParserContext,
        input: &mut Parser,
    ) -> Result<Self, ParseError> {
        let token = input.next()?.clone();
        match token {
            Token::ParenthesisBlock => input.parse_nested_block(|i| {
                if let Ok(test) = i.try_parse(|i| -> Result<Self, ParseError> {
                    let t = NavigationTest::parse(context, i)?;
                    i.expect_exhausted()?;
                    Ok(Self::Test(t))
                }) {
                    return Ok(test);
                }
                if let Ok(cond) = i.try_parse(|i| -> Result<Self, ParseError> {
                    let c = Self::parse_condition(context, i)?;
                    i.expect_exhausted()?;
                    Ok(Self::Parenthesized(Box::new(c)))
                }) {
                    return Ok(cond);
                }
                let start = i.position();
                let _ = consume_any_value(i);
                Ok(Self::Unknown(i.slice_from(start).trim().to_owned()))
            }),
            _ => Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError)),
        }
    }

    /// Evaluates the condition with Kleene 3-valued logic.
    pub fn evaluate_with<'a>(
        &self,
        device: &Device,
        lookup: &impl Fn(&Atom) -> Option<&'a LocationRule>,
    ) -> KleeneValue {
        match self {
            Self::Test(t) => KleeneValue::from(t.matches(device, lookup)),
            Self::Parenthesized(inner) => inner.evaluate_with(device, lookup),
            Self::Not(inner) => !inner.evaluate_with(device, lookup),
            Self::Operation(items, NavigationOperator::And) => {
                KleeneValue::any_false(items.iter(), |c| c.evaluate_with(device, lookup))
            },
            Self::Operation(items, NavigationOperator::Or) => {
                KleeneValue::any(items.iter(), |c| c.evaluate_with(device, lookup))
            },
            Self::Unknown(_) => KleeneValue::Unknown,
        }
    }

    /// Evaluates the condition against `DocumentCascadeData`.
    pub fn evaluate<'a>(
        &self,
        device: &Device,
        cascade_data: Option<&'a crate::stylist::DocumentCascadeData>,
    ) -> KleeneValue {
        self.evaluate_with(device, &|name| {
            cascade_data.and_then(|d| d.lookup_location(name)).map(|r| &**r)
        })
    }

    /// Evaluates the condition against a single `CascadeData` (plus optional document fallback).
    pub fn matches_in_cascade_data<'a>(
        &self,
        device: &Device,
        cascade_data: &'a crate::stylist::CascadeData,
        doc_cascade_data: Option<&'a crate::stylist::DocumentCascadeData>,
    ) -> bool {
        self.evaluate_with(device, &|name| {
            cascade_data
                .lookup_location(name)
                .or_else(|| doc_cascade_data.and_then(|d| d.lookup_location(name)))
                .map(|r| &**r)
        })
        .to_bool(false)
    }

    /// Evaluates `url_matches_name` convenience helper (kept for symmetry with location_rule).
    pub fn url_matches_name(
        target: &::url::Url,
        name: &Atom,
        cascade_data: Option<&crate::stylist::DocumentCascadeData>,
    ) -> bool {
        url_matches_name(target, name, cascade_data)
    }
}

/// An `@navigation <condition> { ... }` conditional group rule.
#[derive(Debug, ToShmem)]
pub struct NavigationRule {
    /// The parsed `@navigation` condition.
    pub condition: NavigationCondition,
    /// Nested child rules.
    pub rules: Arc<Locked<CssRules>>,
    /// Source location of the rule.
    pub source_location: SourceLocation,
}

impl ToCssWithGuard for NavigationRule {
    fn to_css(&self, guard: &SharedRwLockReadGuard, dest: &mut CssStringWriter) -> fmt::Result {
        dest.write_str("@navigation ")?;
        self.condition.to_css(&mut CssWriter::new(dest))?;
        self.rules.read_with(guard).to_css_block(guard, dest)
    }
}

impl DeepCloneWithLock for NavigationRule {
    fn deep_clone_with_lock(&self, lock: &SharedRwLock, guard: &SharedRwLockReadGuard) -> Self {
        let rules = self.rules.read_with(guard);
        NavigationRule {
            condition: self.condition.clone(),
            rules: Arc::new(lock.wrap(rules.deep_clone_with_lock(lock, guard))),
            source_location: self.source_location,
        }
    }
}
