/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The `ident()` arbitrary substitution function.
//! https://drafts.csswg.org/css-values-5/#ident

use super::{
    ArbitraryDeclarationValue, Substitution, SubstitutionParserContext,
    SubstitutionReplacementContext,
};
use crate::custom_properties::VariableValue;
use crate::derives::*;
use crate::parser::Parse;
use crate::values::computed::ToComputedValue;
use crate::values::specified::Integer;
use cssparser::{Delimiter, Parser, Token, serialize_identifier};
use std::borrow::Cow;
use style_traits::{ParseError, StyleParseErrorKind};

/// An `ident(<ident-arg>+)` substitution function.
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToShmem)]
pub struct IdentFunction {
    /// The inner `<declaration-value>` holding `<ident-arg>+` after substitution.
    pub value: ArbitraryDeclarationValue,
}

impl IdentFunction {
    /// Parses the argument of `ident(...)` inside its parenthesized block.
    pub fn parse(
        input: &mut Parser,
        context: &mut SubstitutionParserContext,
    ) -> Result<Self, ParseError> {
        let (value, _) = ArbitraryDeclarationValue::parse_free_form(
            input,
            context,
            Delimiter::None,
            /* is_non_strict = */ false,
        )?;
        if value.is_empty() {
            return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
        }
        Ok(Self { value })
    }

    /// Evaluates `ident(...)`, producing a canonical `<ident-token>`.
    pub fn replace<'a>(
        &'a self,
        source: &'a VariableValue,
        context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    ) -> Result<Substitution<'a>, ()> {
        let sub = context.substitute_declaration_value(&self.value, source)?;
        let parser_context = context.parser_context(&source.url_data);
        let mut input = Parser::new(&sub.css);
        let mut out = String::new();
        let mut count = 0usize;
        while !input.is_exhausted() {
            let token_part = input.try_parse(|i| -> Result<String, ()> {
                match i.next() {
                    Ok(Token::Ident(s) | Token::QuotedString(s)) => Ok(s.as_ref().to_owned()),
                    _ => Err(()),
                }
            });
            let part = match token_part {
                Ok(s) => s,
                Err(_) => {
                    let n = Integer::parse(&parser_context, &mut input).map_err(|_| ())?;
                    n.to_computed_value(context.computed_context).to_string()
                },
            };
            out.push_str(&part);
            count += 1;
        }
        if count == 0 || out.is_empty() {
            return Err(());
        }
        let mut css = String::new();
        serialize_identifier(&out, &mut css).map_err(|_| ())?;
        let ident_token_type = Token::Ident("".into()).serialization_type();
        Ok(Substitution::new(
            Cow::Owned(css),
            ident_token_type,
            ident_token_type,
            sub.attr_tainted,
        ))
    }

    /// Calls `f` for nested arbitrary declaration values.
    #[inline]
    pub fn for_each_unparsed_value<F>(&self, mut f: F)
    where
        F: FnMut(&ArbitraryDeclarationValue),
    {
        f(&self.value);
    }
}
