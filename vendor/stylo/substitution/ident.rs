/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! `ident()` substitution function (CSS Values 5).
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
use cssparser::{Delimiter, Parser, Token, TokenSerializationType, serialize_identifier};
use std::borrow::Cow;
use std::fmt::Write;
use style_traits::{ParseError, StyleParseErrorKind};

/// Parsed `ident( <declaration-value> )`.
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToShmem)]
pub struct IdentFunction {
    pub(crate) value: ArbitraryDeclarationValue,
}

impl IdentFunction {
    pub(super) fn parse(
        input: &mut Parser,
        context: &mut SubstitutionParserContext,
    ) -> Result<Self, ParseError> {
        let start = input.position();
        let value = ArbitraryDeclarationValue::parse_internal(
            input,
            context,
            Delimiter::Comma | Delimiter::CurlyBracketBlock,
        )?;
        let raw = input.slice_from(start);
        if value.is_empty() || raw.trim().is_empty() {
            return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
        }
        Ok(Self { value })
    }

    pub(super) fn replace<'a>(
        &'a self,
        source: &'a VariableValue,
        context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    ) -> Result<Substitution<'a>, ()> {
        let sub = context.substitute_declaration_value(&self.value, source)?;
        let parser_context = context.parser_context(&source.url_data);
        let mut input = Parser::new(&sub.css);
        let mut raw_ident = String::new();
        let mut count = 0usize;
        while !input.is_exhausted() {
            if let Ok(int) = input.try_parse(|i| Integer::parse(&parser_context, i)) {
                let _ = write!(raw_ident, "{}", int.to_computed_value(context.computed_context));
                count += 1;
                continue;
            }
            match input.next() {
                Ok(Token::Ident(s)) | Ok(Token::QuotedString(s)) => {
                    raw_ident.push_str(s.as_ref());
                    count += 1;
                },
                _ => return Err(()),
            }
        }
        if count == 0 || raw_ident.is_empty() {
            return Err(());
        }
        let mut serialized = String::new();
        serialize_identifier(&raw_ident, &mut serialized).map_err(|_| ())?;
        Ok(Substitution::new(
            Cow::Owned(serialized),
            TokenSerializationType::Ident,
            TokenSerializationType::Ident,
            sub.attr_tainted,
        ))
    }

    pub(super) fn for_each_unparsed_value(&self, mut f: impl FnMut(&ArbitraryDeclarationValue)) {
        f(&self.value);
    }
}
