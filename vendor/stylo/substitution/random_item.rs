/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! `random-item()` substitution function (CSS Values 5).
//! https://drafts.csswg.org/css-values-5/#funcdef-random-item

use super::{
    ArbitraryDeclarationValue, Substitution, SubstitutionParserContext,
    SubstitutionReplacementContext,
};
use crate::custom_properties::VariableValue;
use crate::derives::*;
use crate::parser::Parse;
use crate::values::computed::ToComputedValue;
use crate::values::specified::random::RandomKey;
use cssparser::{Delimiter, Parser};
use style_traits::{ParseError, StyleParseErrorKind};

/// Parsed `random-item( <declaration-value>, [ <declaration-value>? ]# )`.
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToShmem)]
pub struct RandomItemFunction {
    pub(crate) key: ArbitraryDeclarationValue,
    pub(crate) items: Box<[ArbitraryDeclarationValue]>,
}

impl RandomItemFunction {
    pub(super) fn parse(
        input: &mut Parser,
        context: &mut SubstitutionParserContext,
    ) -> Result<Self, ParseError> {
        let (key, key_css) =
            ArbitraryDeclarationValue::parse_free_form(input, context, Delimiter::None, false)?;
        if key.is_empty() || key_css.trim().is_empty() {
            return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
        }
        input.expect_comma()?;
        let mut items = Vec::new();
        loop {
            let (item, _) =
                ArbitraryDeclarationValue::parse_free_form(input, context, Delimiter::None, false)?;
            items.push(item);
            if input.try_parse(|i| i.expect_comma()).is_err() {
                break;
            }
        }
        Ok(Self {
            key,
            items: items.into_boxed_slice(),
        })
    }

    pub(crate) fn select_item<'a>(
        &'a self,
        source: &'a VariableValue,
        context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    ) -> Result<(usize, bool), ()> {
        if context.computed_context.in_container_query || context.property_id.is_none() {
            return Err(());
        }
        let key_sub = context.substitute_declaration_value(&self.key, source)?;
        let parser_context = context.parser_context(&source.url_data);
        let mut indices =
            crate::parser::EarlyRandomIndices::new(context.early_random_count, context.stylist);
        indices.function_rule = context.function_frame.as_ref().map(|f| f.rule.as_ref());
        let key_pos = context.early_random_count as usize + 1;
        let key = parser_context
            .with_random_scope(context.property_id, Some(&indices), |cx| {
                cx.property_declaration_context.increment_random_count(key_pos);
                Parser::new(&key_sub.css).parse_entirely(|i| RandomKey::parse(cx, i))
            })
            .map_err(|_| ())?;
        context.early_random_count = indices.end();

        let base = match key {
            RandomKey::Fixed(n) => n.to_computed_value(context.computed_context),
            RandomKey::CacheKey(ref ck) => context.computed_context.random_base_value(ck),
        };
        let clamped = f64::from(base).clamp(0.0, 1.0);
        let idx = ((clamped * self.items.len() as f64).floor() as usize).min(self.items.len() - 1);
        Ok((idx, key_sub.attr_tainted))
    }

    pub(super) fn replace<'a>(
        &'a self,
        source: &'a VariableValue,
        context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    ) -> Result<Substitution<'a>, ()> {
        let (idx, key_tainted) = self.select_item(source, context)?;
        let chosen = &self.items[idx];
        if chosen.is_empty() {
            return Err(());
        }
        let mut out = context.substitute_declaration_value(chosen, source)?;
        out.attr_tainted |= key_tainted;
        Ok(out)
    }

    pub(super) fn for_each_unparsed_value(&self, mut f: impl FnMut(&ArbitraryDeclarationValue)) {
        f(&self.key);
        for item in &self.items {
            f(item);
        }
    }
}
