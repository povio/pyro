/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The `random-item()` arbitrary substitution function.
//! https://drafts.csswg.org/css-values-5/#funcdef-random-item

use super::{
    ArbitraryDeclarationValue, Substitution, SubstitutionParserContext,
    SubstitutionReplacementContext,
};
use crate::custom_properties::VariableValue;
use crate::derives::*;
use crate::parser::{EarlyRandomIndices, Parse};
use crate::values::computed::ToComputedValue;
use crate::values::specified::random::RandomKey;
use cssparser::{Delimiter, Parser};
use smallvec::SmallVec;
use style_traits::{ParseError, StyleParseErrorKind};

/// A `random-item(<random-key>, <declaration-value>#)` substitution function.
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToShmem)]
pub struct RandomItemFunction {
    /// Byte position in the parent value, used for `auto` random index ordering.
    pub position: usize,
    /// The `<random-key>` argument before substitution.
    pub key: ArbitraryDeclarationValue,
    /// Candidate items (some may be empty).
    pub items: SmallVec<[ArbitraryDeclarationValue; 4]>,
}

impl RandomItemFunction {
    /// Parses `random-item(<random-key>, [<declaration-value>?]#)` inside its block.
    pub fn parse(
        input: &mut Parser,
        context: &mut SubstitutionParserContext,
    ) -> Result<Self, ParseError> {
        let position = input.position().byte_index() - context.input_start.byte_index();
        let missing_before = context.missing_closing_characters.len();
        let (key, _) = ArbitraryDeclarationValue::parse_free_form(
            input,
            context,
            Delimiter::None,
            /* is_non_strict = */ false,
        )?;
        if key.is_empty() || context.missing_closing_characters[missing_before..].contains('}') {
            return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
        }
        input.expect_comma()?;

        let mut items = SmallVec::new();
        loop {
            let missing_before = context.missing_closing_characters.len();
            let (item, _) = ArbitraryDeclarationValue::parse_free_form(
                input,
                context,
                Delimiter::None,
                /* is_non_strict = */ false,
            )?;
            if context.missing_closing_characters[missing_before..].contains('}') {
                return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
            }
            items.push(item);
            if input.try_parse(|i| i.expect_comma()).is_err() {
                break;
            }
        }
        Ok(Self {
            position,
            key,
            items,
        })
    }

    /// Resolves the `<random-key>` and returns the selected item index plus whether the key was attr()-tainted.
    pub fn select_index<'a>(
        &'a self,
        source: &'a VariableValue,
        context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    ) -> Result<(usize, bool), ()> {
        if context.computed_context.in_media_or_container_query() {
            return Err(());
        }
        let sub_key = context.substitute_declaration_value(&self.key, source)?;
        let parser_context = context.parser_context(&source.url_data);
        let mut indices = EarlyRandomIndices::new(context.early_random_count, context.stylist);
        indices.function_rule = context.function_frame.as_ref().and_then(|f| f.rule.as_deref());
        let parsed_key = parser_context.with_random_scope(context.property_id, Some(&indices), |cx| {
            cx.property_declaration_context
                .increment_random_count(self.position);
            Parser::new(&sub_key.css).parse_entirely(|i| RandomKey::parse(cx, i))
        });
        let Ok(random_key) = parsed_key else {
            return Err(());
        };
        context.early_random_count = indices.end();

        let base = random_key.to_computed_value(context.computed_context);
        if !base.is_finite() {
            return Err(());
        }
        let len = self.items.len();
        let idx = ((base.clamp(0.0, 1.0) * (len as f32)).floor() as usize).min(len - 1);
        Ok((idx, sub_key.attr_tainted))
    }

    /// Evaluates `random-item(...)`, picking and substituting the selected item.
    pub fn replace<'a>(
        &'a self,
        source: &'a VariableValue,
        context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    ) -> Result<Substitution<'a>, ()> {
        let (idx, key_tainted) = self.select_index(source, context)?;
        let item = &self.items[idx];
        if item.is_empty() {
            return Err(());
        }
        let mut result = context.substitute_declaration_value(item, source)?;
        result.attr_tainted |= key_tainted;
        Ok(result)
    }

    /// Calls `f` for each nested arbitrary declaration value.
    #[inline]
    pub fn for_each_unparsed_value<F>(&self, mut f: F)
    where
        F: FnMut(&ArbitraryDeclarationValue),
    {
        f(&self.key);
        for item in &self.items {
            f(item);
        }
    }
}
