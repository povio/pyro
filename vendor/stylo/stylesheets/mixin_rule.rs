/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! `@mixin`, `@result`, `@apply`, `@contents`, and `@private` rules (CSS Mixins 1).

use crate::custom_properties::{Name, VariableValue, parse_name};
use crate::derives::*;
use crate::parser::ParserContext;
use crate::properties_and_values::syntax::Descriptor;
use crate::rule_tree::CascadeLevel;
use crate::shared_lock::{DeepCloneWithLock, Locked, SharedRwLock, SharedRwLockReadGuard, ToCssWithGuard};
use crate::stylesheets::function_rule::{Parameter, parse_type};
use crate::stylesheets::{CssRules, UrlExtraData};
use crate::Atom;
use cssparser::{Delimiter, Parser, SourceLocation, serialize_identifier};
use servo_arc::Arc;
use std::fmt::{self, Write};
use style_traits::{CssStringWriter, ParseError, StyleParseErrorKind, ToCss};

fn invalid_rule() -> ParseError {
    ParseError::custom(StyleParseErrorKind::UnspecifiedError)
}

/// Parse a parameter or argument value rejecting top-level `!` (including `!important`, `!!`, `!!!`).
pub fn parse_value_no_bang(
    context: &ParserContext,
    input: &mut Parser,
) -> Result<VariableValue, ParseError> {
    input.skip_whitespace();
    let value = input.parse_until_before(Delimiter::Bang, |p| {
        p.skip_whitespace();
        VariableValue::parse(context, p)
    })?;
    input.expect_exhausted()?;
    Ok(value)
}

/// Validates an unreferenced `VariableValue` against a `@private` type descriptor.
pub fn validate_typed_value(
    context: &ParserContext,
    value: &VariableValue,
    syntax: &Descriptor,
) -> bool {
    if syntax.is_universal() || value.has_references() {
        return true;
    }
    let mut input = Parser::new(&value.css);
    crate::properties_and_values::value::SpecifiedValue::parse_with_context(
        context, &mut input, syntax,
    )
    .is_ok()
}

/// Format a parameter syntax descriptor for CSSOM (`<length>` unwrapped when single universal-free component).
pub(crate) fn format_syntax(syntax: &Descriptor, dest: &mut impl Write) -> fmt::Result {
    if syntax.is_universal() {
        return Ok(());
    }
    if syntax.components.len() == 1 {
        let comp = &syntax.components[0];
        if comp.multiplier().is_none() {
            let s = syntax.to_css_string();
            return dest.write_str(&s);
        }
    }
    let s = syntax.to_css_string();
    write!(dest, "type({s})")
}

/// Format a single `Parameter` as CSS (`--name [<type>]: <default>`).
pub(crate) fn format_parameter(param: &Parameter, dest: &mut impl Write) -> fmt::Result {
    dest.write_str("--")?;
    serialize_identifier(&param.name.to_string(), dest)?;
    if !param.syntax.is_universal() {
        dest.write_char(' ')?;
        format_syntax(&param.syntax, dest)?;
    }
    if let Some(ref def) = param.default {
        dest.write_str(": ")?;
        dest.write_str(&def.css)?;
    }
    Ok(())
}

/// Parse a comma-separated parameter list inside `(...)`.
fn parse_parameters(
    context: &ParserContext,
    input: &mut Parser,
) -> Result<Vec<Parameter>, ParseError> {
    if input.is_exhausted() {
        return Ok(Vec::new());
    }
    let parameters = input.parse_comma_separated(|i| {
        let name = Atom::from(parse_name(i.expect_ident()?).map_err(|_| invalid_rule())?);
        let syntax = i
            .try_parse(parse_type)
            .unwrap_or_else(|_| Descriptor::universal());
        let default = if i.try_parse(|i| i.expect_colon()).is_ok() {
            let value = parse_value_no_bang(context, i)?;
            if value.css.is_empty() && !value.preserve_whitespace {
                return Err(invalid_rule());
            }
            Some(Arc::new(value))
        } else {
            None
        };
        Ok(Parameter {
            name,
            syntax,
            default,
        })
    })?;
    if parameters
        .iter()
        .enumerate()
        .any(|(n, p)| parameters[..n].iter().any(|q| q.name == p.name))
    {
        return Err(invalid_rule());
    }
    Ok(parameters)
}

/// Parse comma-separated arguments inside `@apply --m(...)`, unwrapping `{...}` wrappers and rejecting `!`.
fn parse_apply_arguments(
    context: &ParserContext,
    input: &mut Parser,
) -> Result<Box<[Arc<VariableValue>]>, ParseError> {
    if input.is_exhausted() {
        return Ok(Box::new([]));
    }
    let args = input.parse_comma_separated(|i| {
        i.skip_whitespace();
        let state = i.state();
        if i.try_parse(|i| {
            i.expect_curly_bracket_block()?;
            i.expect_exhausted()
        })
        .is_ok()
        {
            i.reset(&state);
            i.expect_curly_bracket_block()?;
            return i.parse_nested_block(|inner| {
                let value = parse_value_no_bang(context, inner)?;
                if value.css.is_empty() && !value.preserve_whitespace {
                    return Err(invalid_rule());
                }
                Ok(Arc::new(value))
            });
        }
        i.reset(&state);
        let value = parse_value_no_bang(context, i)?;
        if value.css.is_empty() && !value.preserve_whitespace {
            return Err(invalid_rule());
        }
        Ok(Arc::new(value))
    })?;
    Ok(args.into_boxed_slice())
}

/// An `@mixin <name>[(<params>)] { ... }` rule.
#[derive(Debug, Clone, ToShmem)]
pub struct MixinRule {
    /// The mixin name including its two leading dashes.
    pub name: Atom,
    /// Declared mixin parameters.
    pub parameters: Vec<Parameter>,
    /// Rules and local variable declarations inside the mixin body.
    pub rules: Arc<Locked<CssRules>>,
    /// Stylesheet URL data for resolving values in this mixin.
    pub url_data: UrlExtraData,
    /// Source location in the stylesheet.
    pub source_location: SourceLocation,
}

/// Parsed prelude for `@mixin` before parsing its body.
pub struct MixinPrelude {
    /// Mixin name including `--`.
    pub name: Atom,
    /// Parsed parameters.
    pub parameters: Vec<Parameter>,
    /// Stylesheet URL data.
    pub url_data: UrlExtraData,
    /// Source location.
    pub source_location: SourceLocation,
}

impl MixinRule {
    /// Parse `@mixin` prelude: `--name` or `--name(params...)`.
    pub fn parse_prelude(
        context: &ParserContext,
        input: &mut Parser,
        source_location: SourceLocation,
    ) -> Result<MixinPrelude, ParseError> {
        let (name, parameters) = if let Ok(fn_name) = input.try_parse(|i| i.expect_function().cloned()) {
            if parse_name(&fn_name).is_err() {
                return Err(invalid_rule());
            }
            let params = input.parse_nested_block(|i| parse_parameters(context, i))?;
            (Atom::from(fn_name.as_ref()), params)
        } else {
            let ident = input.expect_ident()?.clone();
            if parse_name(&ident).is_err() {
                return Err(invalid_rule());
            }
            (Atom::from(ident.as_ref()), Vec::new())
        };
        input.expect_exhausted()?;
        Ok(MixinPrelude {
            name,
            parameters,
            url_data: context.url_data.clone(),
            source_location,
        })
    }
}

impl ToCssWithGuard for MixinRule {
    fn to_css(&self, guard: &SharedRwLockReadGuard, dest: &mut CssStringWriter) -> fmt::Result {
        dest.write_str("@mixin ")?;
        serialize_identifier(&self.name.to_string(), dest)?;
        if !self.parameters.is_empty() {
            dest.write_char('(')?;
            for (i, param) in self.parameters.iter().enumerate() {
                if i > 0 {
                    dest.write_str(", ")?;
                }
                format_parameter(param, dest)?;
            }
            dest.write_char(')')?;
        }
        dest.write_str(" {")?;
        let rules = &self.rules.read_with(guard).0;
        if rules.is_empty() {
            return dest.write_str(" }");
        }
        for rule in rules {
            dest.write_str("\n  ")?;
            rule.to_css(guard, dest)?;
        }
        dest.write_str("\n}")
    }
}

/// An `@result { ... }` rule inside `@mixin`.
#[derive(Debug, Clone, ToShmem)]
pub struct ResultRule {
    /// Nested declarations, style rules, conditionals, `@apply`, and `@contents`.
    pub rules: Arc<Locked<CssRules>>,
    /// Source location.
    pub source_location: SourceLocation,
}

impl DeepCloneWithLock for ResultRule {
    fn deep_clone_with_lock(
        &self,
        lock: &SharedRwLock,
        guard: &SharedRwLockReadGuard,
    ) -> Self {
        Self {
            rules: Arc::new(lock.wrap(self.rules.read_with(guard).deep_clone_with_lock(lock, guard))),
            source_location: self.source_location,
        }
    }
}

impl ToCssWithGuard for ResultRule {
    fn to_css(&self, guard: &SharedRwLockReadGuard, dest: &mut CssStringWriter) -> fmt::Result {
        dest.write_str("@result {")?;
        let rules = &self.rules.read_with(guard).0;
        if rules.is_empty() {
            return dest.write_str(" }");
        }
        for rule in rules {
            dest.write_str("\n  ")?;
            rule.to_css(guard, dest)?;
        }
        dest.write_str("\n}")
    }
}

/// An `@apply <name>[(args...)] [ { ... } | ; ]` rule.
#[derive(Debug, Clone, ToShmem)]
pub struct ApplyRule {
    /// Target mixin name including `--`.
    pub name: Atom,
    /// Raw argument values passed at the call site.
    pub arguments: Box<[Arc<VariableValue>]>,
    /// Whether `(...)` was written at the call site.
    pub has_parens: bool,
    /// Optional `{ ... }` contents block (`Some` even when empty `{ }`).
    pub contents: Option<Arc<Locked<CssRules>>>,
    /// Source location.
    pub source_location: SourceLocation,
}

/// Parsed prelude for `@apply`.
pub struct ApplyPrelude {
    /// Target mixin name including `--`.
    pub name: Atom,
    /// Raw argument values.
    pub arguments: Box<[Arc<VariableValue>]>,
    /// Whether `(...)` was written.
    pub has_parens: bool,
    /// Source location.
    pub source_location: SourceLocation,
}

impl ApplyRule {
    /// Parse `@apply` prelude (`--name` or `--name(args...)`).
    pub fn parse_prelude(
        context: &ParserContext,
        input: &mut Parser,
        source_location: SourceLocation,
    ) -> Result<ApplyPrelude, ParseError> {
        let (name, arguments, has_parens) =
            if let Ok(fn_name) = input.try_parse(|i| i.expect_function().cloned()) {
                if parse_name(&fn_name).is_err() {
                    return Err(invalid_rule());
                }
                let args = input.parse_nested_block(|i| parse_apply_arguments(context, i))?;
                (Atom::from(fn_name.as_ref()), args, true)
            } else {
                let ident = input.expect_ident()?.clone();
                if parse_name(&ident).is_err() {
                    return Err(invalid_rule());
                }
                (Atom::from(ident.as_ref()), Box::<[Arc<VariableValue>]>::default(), false)
            };
        input.expect_exhausted()?;
        Ok(ApplyPrelude {
            name,
            arguments,
            has_parens,
            source_location,
        })
    }
}

impl DeepCloneWithLock for ApplyRule {
    fn deep_clone_with_lock(
        &self,
        lock: &SharedRwLock,
        guard: &SharedRwLockReadGuard,
    ) -> Self {
        Self {
            name: self.name.clone(),
            arguments: self.arguments.clone(),
            has_parens: self.has_parens,
            contents: self
                .contents
                .as_ref()
                .map(|c| Arc::new(lock.wrap(c.read_with(guard).deep_clone_with_lock(lock, guard)))),
            source_location: self.source_location,
        }
    }
}

impl ToCssWithGuard for ApplyRule {
    fn to_css(&self, guard: &SharedRwLockReadGuard, dest: &mut CssStringWriter) -> fmt::Result {
        dest.write_str("@apply ")?;
        serialize_identifier(&self.name.to_string(), dest)?;
        if !self.arguments.is_empty() {
            dest.write_char('(')?;
            for (i, arg) in self.arguments.iter().enumerate() {
                if i > 0 {
                    dest.write_str(", ")?;
                }
                dest.write_str(&arg.css)?;
            }
            dest.write_char(')')?;
        }
        match &self.contents {
            None => dest.write_char(';'),
            Some(contents) => {
                dest.write_str(" {")?;
                let rules = &contents.read_with(guard).0;
                if rules.is_empty() {
                    return dest.write_str(" }");
                }
                for rule in rules {
                    dest.write_str("\n  ")?;
                    rule.to_css(guard, dest)?;
                }
                dest.write_str("\n}")
            },
        }
    }
}

/// An `@contents [ { ... } | ; ]` rule inside `@result`.
#[derive(Debug, Clone, ToShmem)]
pub struct ContentsRule {
    /// Optional fallback block (`Some` if `@contents { ... }`, `None` if `@contents;`).
    pub fallback: Option<Arc<Locked<CssRules>>>,
    /// Source location.
    pub source_location: SourceLocation,
}

impl DeepCloneWithLock for ContentsRule {
    fn deep_clone_with_lock(
        &self,
        lock: &SharedRwLock,
        guard: &SharedRwLockReadGuard,
    ) -> Self {
        Self {
            fallback: self
                .fallback
                .as_ref()
                .map(|f| Arc::new(lock.wrap(f.read_with(guard).deep_clone_with_lock(lock, guard)))),
            source_location: self.source_location,
        }
    }
}

impl ToCssWithGuard for ContentsRule {
    fn to_css(&self, guard: &SharedRwLockReadGuard, dest: &mut CssStringWriter) -> fmt::Result {
        dest.write_str("@contents")?;
        match &self.fallback {
            None => dest.write_char(';'),
            Some(fb) => {
                dest.write_str(" {")?;
                let rules = &fb.read_with(guard).0;
                if rules.is_empty() {
                    return dest.write_str(" }");
                }
                for rule in rules {
                    dest.write_str("\n  ")?;
                    rule.to_css(guard, dest)?;
                }
                dest.write_str("\n}")
            },
        }
    }
}

/// A single declaration inside `@private { ... }` (`--name [<type>]: <value>`).
#[derive(Debug, Clone, PartialEq, ToShmem)]
pub struct PrivateDeclaration {
    /// Variable name without leading `--`.
    pub name: Name,
    /// Type descriptor (`*` if untyped).
    pub syntax: Descriptor,
    /// Raw variable value.
    pub value: Arc<VariableValue>,
}

impl PrivateDeclaration {
    /// Serialize as `--name [<type>]: <value>`.
    pub fn to_css_decl(&self, dest: &mut impl Write) -> fmt::Result {
        dest.write_str("--")?;
        serialize_identifier(&self.name.to_string(), dest)?;
        if !self.syntax.is_universal() {
            dest.write_char(' ')?;
            format_syntax(&self.syntax, dest)?;
        }
        dest.write_str(": ")?;
        dest.write_str(&self.value.css)
    }
}

/// A list of parsed `@private` declarations (`--name [<type>]: <value>`).
#[derive(Debug, Clone, Default, ToShmem)]
pub struct PrivateDeclarationBlock {
    /// Deduplicated private declarations in insertion order.
    pub declarations: Vec<PrivateDeclaration>,
}

impl PrivateDeclarationBlock {
    /// Set or append a private declaration, replacing any existing entry with the same name.
    pub fn set(&mut self, decl: PrivateDeclaration) {
        if let Some(existing) = self.declarations.iter_mut().find(|d| d.name == decl.name) {
            existing.syntax = decl.syntax;
            existing.value = decl.value;
        } else {
            self.declarations.push(decl);
        }
    }

    /// Parse a single `@private` declaration (`--name [<type>]: <value>`, no `!important`).
    pub fn parse_one(
        context: &ParserContext,
        input: &mut Parser,
    ) -> Result<PrivateDeclaration, ParseError> {
        let ident = input.expect_ident()?.clone();
        let name = Atom::from(parse_name(&ident).map_err(|_| invalid_rule())?);
        let syntax = input
            .try_parse(parse_type)
            .unwrap_or_else(|_| Descriptor::universal());
        input.expect_colon()?;
        let value = parse_value_no_bang(context, input)?;
        if value.css.is_empty() && !value.preserve_whitespace {
            return Err(invalid_rule());
        }
        if !validate_typed_value(context, &value, &syntax) {
            return Err(invalid_rule());
        }
        Ok(PrivateDeclaration {
            name,
            syntax,
            value: Arc::new(value),
        })
    }
}

/// An `@private { ... }` rule inside a style rule.
#[derive(Debug, Clone, ToShmem)]
pub struct PrivateRule {
    /// Private custom-property declarations.
    pub block: Arc<Locked<PrivateDeclarationBlock>>,
    /// Nested conditional/group rules inside `@private`.
    pub rules: Arc<Locked<CssRules>>,
    /// Source location.
    pub source_location: SourceLocation,
}

impl DeepCloneWithLock for PrivateRule {
    fn deep_clone_with_lock(
        &self,
        lock: &SharedRwLock,
        guard: &SharedRwLockReadGuard,
    ) -> Self {
        Self {
            block: Arc::new(lock.wrap(self.block.read_with(guard).clone())),
            rules: Arc::new(lock.wrap(self.rules.read_with(guard).deep_clone_with_lock(lock, guard))),
            source_location: self.source_location,
        }
    }
}

impl ToCssWithGuard for PrivateRule {
    fn to_css(&self, guard: &SharedRwLockReadGuard, dest: &mut CssStringWriter) -> fmt::Result {
        dest.write_str("@private {")?;
        let block = self.block.read_with(guard);
        let rules = &self.rules.read_with(guard).0;
        if block.declarations.is_empty() && rules.is_empty() {
            return dest.write_str(" }");
        }
        if rules.is_empty() {
            for decl in &block.declarations {
                dest.write_char(' ')?;
                decl.to_css_decl(dest)?;
                dest.write_char(';')?;
            }
            return dest.write_str(" }");
        }
        for decl in &block.declarations {
            dest.write_str("\n  ")?;
            decl.to_css_decl(dest)?;
            dest.write_char(';')?;
        }
        for rule in rules {
            dest.write_str("\n  ")?;
            rule.to_css(guard, dest)?;
        }
        dest.write_str("\n}")
    }
}

/// Mixin call site metadata carried on synthetic declaration blocks expanded from `@apply`.
#[derive(Debug, Clone, ToShmem)]
pub struct MixinCallSpec {
    /// The called `@mixin` rule.
    pub mixin: Arc<MixinRule>,
    /// Raw arguments passed at `@apply`.
    pub args: Box<[Arc<VariableValue>]>,
    /// Enclosing `@apply` call spec if called from inside another mixin.
    pub parent: Option<Arc<MixinCallSpec>>,
    /// Definition tree scope of `mixin`.
    pub scope: CascadeLevel,
}
