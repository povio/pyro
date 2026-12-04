/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Specified types for counter properties.

use crate::counter_style::CounterStyle;
use crate::derives::*;
use crate::parser::{Parse, ParserContext};
use crate::values::{CustomIdent, ToTyped, TypedValue};
use crate::values::generics::counters as generics;
use crate::values::generics::counters::CounterPair;
use crate::values::specified::Integer;
use crate::values::specified::image::Image;
use cssparser::{Parser, Token, match_ignore_ascii_case};
use selectors::parser::SelectorParseErrorKind;
use style_traits::{ParseError, StyleParseErrorKind};

#[derive(PartialEq)]
enum CounterType {
    Increment,
    Set,
    Reset,
}

impl CounterType {
    fn default_value(&self) -> i64 {
        match *self {
            Self::Increment => 1,
            Self::Reset | Self::Set => 0,
        }
    }
}

/// An integer value for counter properties, supporting 64-bit integers for extended counter
/// ranges (e.g. CJK counter styles up to 10^16 - 1) as well as `calc()` expressions.
#[derive(
    Clone,
    Debug,
    MallocSizeOf,
    PartialEq,
    ToShmem,
)]
pub enum CounterInteger {
    /// A literal 64-bit integer.
    Int(i64),
    /// A `calc()` or clamped integer expression.
    Calc(Integer),
}

impl style_traits::SpecifiedValueInfo for CounterInteger {
    fn collect_completion_keywords(f: style_traits::KeywordsCollectFn) {
        Integer::collect_completion_keywords(f);
    }
}

impl style_traits::ToCss for CounterInteger {
    fn to_css<W>(&self, dest: &mut style_traits::CssWriter<W>) -> std::fmt::Result
    where
        W: std::fmt::Write,
    {
        match self {
            Self::Int(v) => std::fmt::Write::write_fmt(dest, format_args!("{v}")),
            Self::Calc(i) => i.to_css(dest),
        }
    }
}

impl PartialEq<i64> for CounterInteger {
    fn eq(&self, other: &i64) -> bool {
        match self {
            Self::Int(v) => v == other,
            Self::Calc(i) => i.get().is_some_and(|v| i64::from(v) == *other),
        }
    }
}

impl crate::values::computed::ToComputedValue for CounterInteger {
    type ComputedValue = generics::CounterInt;

    #[inline]
    fn to_computed_value(&self, context: &crate::values::computed::Context) -> generics::CounterInt {
        generics::CounterInt(match self {
            Self::Int(v) => *v,
            Self::Calc(i) => i64::from(i.to_computed_value(context)),
        })
    }

    #[inline]
    fn from_computed_value(computed: &generics::CounterInt) -> Self {
        Self::Int(computed.0)
    }
}

impl ToTyped for CounterInteger {
    fn to_typed(&self, dest: &mut thin_vec::ThinVec<TypedValue>) -> Result<(), ()> {
        match self {
            Self::Int(v) => ((*v).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32).to_typed(dest),
            Self::Calc(i) => i.to_typed(dest),
        }
    }
}

impl Parse for CounterInteger {
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        if let Ok(v) = input.try_parse(|input| -> Result<i64, ParseError> {
            let start = input.position();
            match input.next()? {
                Token::Number { has_sign: _, value: _, int_value: _ } => {
                    let s = input.slice_from(start).trim();
                    if let Ok(v) = s.parse::<i64>() {
                        return Ok(v);
                    }
                },
                _ => {},
            }
            Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError))
        }) {
            return Ok(Self::Int(v));
        }
        Integer::parse(context, input).map(Self::Calc)
    }
}

/// A specified value for the `counter-increment` property.
pub type CounterIncrement = generics::GenericCounterIncrement<CounterInteger>;

impl Parse for CounterIncrement {
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        Ok(Self::new(parse_counters(
            context,
            input,
            CounterType::Increment,
        )?))
    }
}

/// A specified value for the `counter-set` property.
pub type CounterSet = generics::GenericCounterSet<CounterInteger>;

impl Parse for CounterSet {
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        Ok(Self::new(parse_counters(context, input, CounterType::Set)?))
    }
}

/// A specified value for the `counter-reset` property.
pub type CounterReset = generics::GenericCounterReset<CounterInteger>;

impl Parse for CounterReset {
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        Ok(Self::new(parse_counters(
            context,
            input,
            CounterType::Reset,
        )?))
    }
}

fn parse_counters(
    context: &ParserContext,
    input: &mut Parser,
    counter_type: CounterType,
) -> Result<Vec<CounterPair<CounterInteger>>, ParseError> {
    if input
        .try_parse(|input| input.expect_ident_matching("none"))
        .is_ok()
    {
        return Ok(vec![]);
    }

    let mut counters = Vec::new();
    loop {
        let (name, is_reversed) = match input.next() {
            Ok(Token::Ident(ident)) => (CustomIdent::from_ident(ident, &["none"])?, false),
            Ok(Token::Function(name))
                if counter_type == CounterType::Reset && name.eq_ignore_ascii_case("reversed") =>
            {
                input
                    .parse_nested_block(|input| Ok((CustomIdent::parse(input, &["none"])?, true)))?
            },
            Ok(..) => {
                return Err(ParseError::unexpected_token());
            },
            Err(_) => break,
        };

        let value = match input.try_parse(|input| CounterInteger::parse(context, input)) {
            Ok(start) => {
                if is_reversed && start == i64::MIN {
                    // The spec says that values must be clamped to the valid range,
                    // and we reserve i64::MIN as an internal magic value.
                    // https://drafts.csswg.org/css-lists/#auto-numbering
                    CounterInteger::Int(i64::MIN + 1)
                } else {
                    start
                }
            },
            _ => CounterInteger::Int(if is_reversed {
                i64::MIN
            } else {
                counter_type.default_value()
            }),
        };
        counters.push(CounterPair {
            name,
            value,
            is_reversed,
        });
    }

    if !counters.is_empty() {
        Ok(counters)
    } else {
        Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError))
    }
}

/// The specified value for the `content` property.
pub type Content = generics::GenericContent<Image>;

/// The specified value for a content item in the `content` property.
pub type ContentItem = generics::GenericContentItem<Image>;

impl Content {
    fn parse_counter_style(context: &ParserContext, input: &mut Parser) -> CounterStyle {
        use crate::counter_style::CounterStyleParsingFlags;
        input
            .try_parse(|input| {
                input.expect_comma()?;
                CounterStyle::parse(context, input, CounterStyleParsingFlags::empty())
            })
            .unwrap_or_else(|_| CounterStyle::decimal())
    }
}

impl Parse for Content {
    // normal | none | [ <string> | <counter> | open-quote | close-quote | no-open-quote |
    // no-close-quote ]+
    #[cfg_attr(feature = "servo", allow(unused_mut))]
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        if input
            .try_parse(|input| input.expect_ident_matching("normal"))
            .is_ok()
        {
            return Ok(generics::Content::Normal);
        }
        if input
            .try_parse(|input| input.expect_ident_matching("none"))
            .is_ok()
        {
            return Ok(generics::Content::None);
        }

        let mut items = thin_vec::ThinVec::new();
        let mut alt_start = None;
        loop {
            if alt_start.is_none()
                && let Ok(image) = input.try_parse(|i| Image::parse_for_content(context, i))
            {
                items.push(generics::ContentItem::Image(image));
                continue;
            }
            let Ok(t) = input.next() else { break };
            match *t {
                Token::QuotedString(ref value) => {
                    items.push(generics::ContentItem::String(
                        value.as_ref().to_owned().into(),
                    ));
                },
                Token::Function(ref name) => {
                    // pyro: counter() / counters() are valid past the alt marker too (CSS Content 3
                    // § 2.1: the alternative text is a list of strings, attr() and counters), as
                    // Chrome has them; blitz-dom evaluates them for the accessible name.
                    let result = match_ignore_ascii_case! { &name,
                        "counter" => input.parse_nested_block(|input| {
                            let name = CustomIdent::parse(input, &[])?;
                            let style = Content::parse_counter_style(context, input);
                            Ok(generics::ContentItem::Counter(name, style))
                        }),
                        "counters" => input.parse_nested_block(|input| {
                            let name = CustomIdent::parse(input, &[])?;
                            input.expect_comma()?;
                            let separator = input.expect_string()?.as_ref().to_owned().into();
                            let style = Content::parse_counter_style(context, input);
                            Ok(generics::ContentItem::Counters(name, separator, style))
                        }),
                        _ => {
                            use style_traits::StyleParseErrorKind;
                            return Err(ParseError::custom(
                                StyleParseErrorKind::UnexpectedFunction,
                            ))
                        }
                    }?;
                    items.push(result);
                },
                Token::Ident(ref ident) if alt_start.is_none() => {
                    items.push(match_ignore_ascii_case! { &ident,
                        "open-quote" => generics::ContentItem::OpenQuote,
                        "close-quote" => generics::ContentItem::CloseQuote,
                        "no-open-quote" => generics::ContentItem::NoOpenQuote,
                        "no-close-quote" => generics::ContentItem::NoCloseQuote,
                        #[cfg(feature = "gecko")]
                        "-moz-label-content" if context.chrome_rules_enabled() => {
                            generics::ContentItem::MozLabelContent
                        },
                        _ =>{
                            return Err(ParseError::custom(
                                SelectorParseErrorKind::UnexpectedIdent
                            ));
                        }
                    });
                },
                Token::Delim('/')
                    if alt_start.is_none()
                        && !items.is_empty()
                        && crate::pref!("layout.css.content.alt-text.enabled", gecko = true) =>
                {
                    alt_start = Some(items.len());
                },
                _ => return Err(ParseError::unexpected_token()),
            }
        }
        if items.is_empty() {
            return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
        }
        let alt_start = alt_start.unwrap_or(items.len());
        Ok(generics::Content::Items(generics::GenericContentItems {
            items,
            alt_start,
        }))
    }
}
