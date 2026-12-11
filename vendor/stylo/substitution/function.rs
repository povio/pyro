/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Evaluating CSS dashed functions. Each invocation has its own parameter and
//! local bindings. A missing local name looks outward through invoking frames
//! before reaching the custom properties on the element.

use super::{ArbitraryDeclarationValue, ReferenceFlags, Substitution, SubstitutionParserContext, SubstitutionReplacementContext};
use crate::Atom;
use crate::custom_properties::{Name, VariableValue};
use crate::derives::*;
use crate::properties::{CSSWideKeyword, PropertyIdRef};
use crate::properties_and_values::{syntax::Descriptor, value::SpecifiedValue};
use crate::stylesheets::function_rule::{FunctionStatement, Parameter};
use crate::stylesheets::{CssRule, FunctionRule, MixinCallSpec, MixinRule, UrlExtraData};
use crate::values::computed::ToComputedValue;
use cssparser::{Delimiter, Parser};
use servo_arc::Arc;
use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use style_traits::{ParseError, StyleParseErrorKind};

/// A positional invocation with each argument retained as a token range.
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToShmem)]
pub struct FunctionCall {
    name: Atom,
    position: usize,
    pub(crate) arguments: Vec<ArbitraryDeclarationValue>,
}

type Value = (VariableValue, bool);

#[derive(Clone)]
enum Binding {
    Pending(Arc<VariableValue>),
    WideKeyword(CSSWideKeyword),
    Resolving,
    Ready(Option<Value>),
}

pub(crate) struct Frame {
    pub(crate) rule: Option<Arc<FunctionRule>>,
    pub(crate) mixin_rule: Option<Arc<MixinRule>>,
    is_mixin: bool,
    result: Arc<VariableValue>,
    scope_skip: usize,
    parent: Option<Rc<Frame>>,
    seed: u64,
    parameters: RefCell<Vec<Option<Value>>>,
    locals: RefCell<Vec<(Name, Binding)>>,
    resolving: RefCell<Vec<usize>>,
    cycle_detected: Cell<bool>,
}

fn owned(v: Substitution, source: &VariableValue) -> Value {
    let mut value = VariableValue::new(v.css.into_owned(), &source.url_data, v.first_token_type, v.last_token_type);
    value.preserve_whitespace = v.preserve_whitespace;
    (value, v.attr_tainted)
}

impl Frame {
    fn frame_name(&self) -> &Atom {
        if let Some(ref r) = self.rule {
            &r.name
        } else {
            &self.mixin_rule.as_ref().expect("frame must have function or mixin rule").name
        }
    }

    fn param_slice(&self) -> &[Parameter] {
        if let Some(ref r) = self.rule {
            &r.parameters
        } else if let Some(ref r) = self.mixin_rule {
            &r.parameters
        } else {
            &[]
        }
    }

    fn parameter(&self, name: &Name) -> Option<usize> {
        self.param_slice().iter().position(|p| &p.name == name)
    }

    pub(crate) fn has_binding(&self, name: &Name) -> bool {
        let mut cur = Some(self);
        while let Some(f) = cur {
            if f.parameter(name).is_some() || f.locals.borrow().iter().any(|(n, _)| n == name) {
                return true;
            }
            cur = f.parent.as_deref();
        }
        false
    }

    fn typed(
        &self,
        slot: Option<&Name>,
        value: Value,
        syntax: Option<&Descriptor>,
        cx: &SubstitutionReplacementContext,
    ) -> Option<Value> {
        let Some(syntax) = syntax.filter(|s| !s.is_universal()) else { return Some(value) };
        let (v, tainted) = value;
        // The synthetic name supplies the function/slot pair to random()'s existing
        // property-scoped identity machinery. Source names include the leading dashes.
        let function = self.frame_name().to_string();
        let slot = slot.map_or_else(|| "result".to_owned(), |n| format!("--{n}"));
        let name = Atom::from(format!("{}-{slot}", &function[2..]));
        let base = cx.parser_context(&v.url_data);
        let result = base
            .with_property_id(Some(PropertyIdRef::Custom(&name)), |p| {
                p.with_function_invocation(self.seed, tainted, v.css.len(), |p| {
                    SpecifiedValue::parse_with_context(p, &mut Parser::new(&v.css), syntax)
                })
            })
            .ok()?
            .to_computed_value(cx.computed_context);
        let mut computed = result.to_variable_value();
        if cx.function_dependencies.is_some() {
            // The computed value may now be px, so retain the units consulted by this slot.
            computed.references.flags = v.references.flags | ReferenceFlags::font_units_in(&v.css);
        }
        Some((computed, tainted || result.attr_tainted))
    }

    fn substitute(self: &Rc<Self>, source: &VariableValue, cx: &mut SubstitutionReplacementContext) -> Option<Value> {
        let mut nested = SubstitutionReplacementContext::new(
            cx.property_id,
            cx.substitution_functions,
            cx.stylist,
            cx.computed_context,
            cx.attribute_tracker,
        );
        nested.seen = cx.seen.clone();
        nested.function_frame = (!self.is_mixin).then(|| self.clone());
        nested.mixin_frame = self.is_mixin.then(|| self.clone());
        nested.function_dependencies = cx.function_dependencies.clone();
        let v = nested.substitute_variable_value(source, None).ok().map(|v| {
            let (mut value, taint) = owned(v, source);
            value.references.flags |= nested.function_units;
            (value, taint)
        });
        cx.consulted_attr_taint |= nested.consulted_attr_taint;
        v
    }

    pub(crate) fn outer(self: &Rc<Self>, name: &Name, cx: &mut SubstitutionReplacementContext) -> Option<Value> {
        let (prev_fn, prev_mx) = if self.is_mixin {
            (None, std::mem::replace(&mut cx.mixin_frame, self.parent.clone()))
        } else {
            (std::mem::replace(&mut cx.function_frame, self.parent.clone()), None)
        };
        let previous_units = std::mem::take(&mut cx.function_units);
        let value = super::var::VarFunction::resolve_custom_property(name, cx).map(|v| {
            let (mut value, taint) = owned(v, &self.result);
            value.references.flags |= cx.function_units;
            (value, taint)
        });
        cx.function_units = previous_units;
        if self.is_mixin {
            cx.mixin_frame = prev_mx;
        } else {
            cx.function_frame = prev_fn;
        }
        value
    }

    pub(crate) fn initial(&self, name: &Name) -> Option<Value> {
        self.parameter(name).and_then(|i| self.parameters.borrow()[i].clone())
    }

    pub(crate) fn guarded(&self, name: &Name) -> bool {
        self.locals.borrow().iter().any(|(n, val)| n == name && matches!(val, Binding::Resolving))
    }

    /// Walks this frame and its parent frames to find the effective type syntax for `name`:
    /// - `Some(Some(syntax))`: a parameter in the call stack declares `name` with `syntax`.
    /// - `Some(None)`: an untyped local in the call stack shadows `name`.
    /// - `None`: no frame in the call stack declares `name` (fall back to document `@property`).
    pub(crate) fn effective_syntax(&self, name: &Name) -> Option<Option<&crate::properties_and_values::syntax::Descriptor>> {
        let mut cur = Some(self);
        while let Some(f) = cur {
            if let Some(i) = f.parameter(name) {
                return Some(Some(&f.param_slice()[i].syntax));
            }
            if f.locals.borrow().iter().any(|(n, _)| n == name) {
                return Some(None);
            }
            cur = f.parent.as_deref();
        }
        None
    }

    pub(crate) fn query_value(&self, name: &Name, cx: &mut SubstitutionReplacementContext) -> Option<Value> {
        let v = super::var::VarFunction::resolve_custom_property(name, cx)?;
        Some(owned(v, &self.result))
    }

    fn local(self: &Rc<Self>, index: usize, name: &Name, cx: &mut SubstitutionReplacementContext) -> Option<Value> {
        let state = self.locals.borrow()[index].1.clone();
        let source = match state {
            Binding::Ready(result) => return result,
            Binding::WideKeyword(kw) => {
                self.locals.borrow_mut()[index].1 = Binding::Resolving;
                self.resolving.borrow_mut().push(index);
                let parameter = self.parameter(name);
                let syntax = parameter.map(|i| &self.param_slice()[i].syntax);
                let value = match kw {
                    CSSWideKeyword::Initial => parameter.and_then(|i| self.parameters.borrow()[i].clone()),
                    CSSWideKeyword::Inherit => self.outer(name, cx).and_then(|v| self.typed(Some(name), v, syntax, cx)),
                    _ => None,
                };
                self.resolving.borrow_mut().pop();
                let state = &mut self.locals.borrow_mut()[index].1;
                return if matches!(state, Binding::Resolving) {
                    *state = Binding::Ready(value.clone());
                    value
                } else {
                    None
                };
            },
            Binding::Resolving => {
                // Invalidate exactly the bindings in the cycle, including when a reference has a fallback.
                let active = self.resolving.borrow();
                if let Some(start) = active.iter().position(|i| *i == index) {
                    let mut locals = self.locals.borrow_mut();
                    for &i in &active[start..] {
                        locals[i].1 = Binding::Ready(None);
                    }
                }
                return None;
            }
            Binding::Pending(v) => v,
        };
        self.locals.borrow_mut()[index].1 = Binding::Resolving;
        self.resolving.borrow_mut().push(index);
        let value = self.substitute(&source, cx).and_then(|v| {
            let parameter = self.parameter(name);
            let syntax = parameter.map(|i| &self.param_slice()[i].syntax);
            let keyword = CSSWideKeyword::parse(&mut Parser::new(&v.0.css));
            match keyword {
                Ok(CSSWideKeyword::Initial) => parameter.and_then(|i| self.parameters.borrow()[i].clone()),
                Ok(CSSWideKeyword::Inherit) =>
                    self.outer(name, cx).and_then(|v| self.typed(Some(name), v, syntax, cx)),
                Ok(_) => None,
                Err(_) => self.typed(Some(name), v, syntax, cx),
            }
        });
        self.resolving.borrow_mut().pop();
        let state = &mut self.locals.borrow_mut()[index].1;
        if matches!(state, Binding::Resolving) {
            *state = Binding::Ready(value.clone());
            value
        } else {
            None
        }
    }
}

/// An outer None means the element is the source; an inner None is a shadowing invalid binding.
pub(super) fn local_value(
    name: &Name,
    cx: &mut SubstitutionReplacementContext,
) -> Option<Option<Substitution<'static>>> {
    let mut frame = if cx.function_frame.is_some() {
        cx.function_frame.clone()
    } else {
        cx.mixin_frame.clone()
    };
    while let Some(f) = frame {
        let local = f.locals.borrow().iter().position(|(n, _)| n == name);
        let value = if let Some(i) = local {
            f.local(i, name, cx)
        } else if let Some(i) = f.parameter(name) {
            f.parameters.borrow()[i].clone()
        } else {
            frame = f.parent.clone();
            continue;
        };
        return Some(value.map(|(v, tainted)| {
            cx.function_units |= v.references.flags & ReferenceFlags::NON_CUSTOM;
            Substitution::from_value(v, tainted)
        }));
    }
    None
}

fn collect_mixin_locals(
    rules: &[CssRule],
    guard: &crate::shared_lock::SharedRwLockReadGuard,
    cx: &SubstitutionReplacementContext,
    locals: &mut Vec<(Name, Binding)>,
    url_data: &UrlExtraData,
) {
    use crate::properties::{CustomDeclarationValue, PropertyDeclaration};
    use style_traits::ToCss;
    for rule in rules {
        match rule {
            CssRule::NestedDeclarations(decl_block) => {
                for decl in decl_block.read_with(guard).block.read_with(guard).declarations() {
                    if let PropertyDeclaration::Custom(custom) = decl {
                        let binding = match &custom.value {
                            CustomDeclarationValue::Unparsed(val) => Binding::Pending(val.clone()),
                            CustomDeclarationValue::CSSWideKeyword(kw) => Binding::WideKeyword(*kw),
                            CustomDeclarationValue::Parsed(val) => {
                                let css = val.to_css_string();
                                Binding::Pending(Arc::new(VariableValue::new(
                                    css,
                                    url_data,
                                    cssparser::TokenSerializationType::Nothing,
                                    cssparser::TokenSerializationType::Nothing,
                                )))
                            },
                        };
                        if let Some(existing) = locals.iter_mut().find(|(n, _)| n == &custom.name) {
                            existing.1 = binding;
                        } else {
                            locals.push((custom.name.clone(), binding));
                        }
                    }
                }
            },
            CssRule::Media(media) => {
                if cx.computed_context.matches_function_media(cx.stylist, &media.media_queries.read_with(guard)) {
                    collect_mixin_locals(&media.rules.read_with(guard).0, guard, cx, locals, url_data);
                }
            },
            CssRule::Supports(supports) => {
                if supports.enabled {
                    collect_mixin_locals(&supports.rules.read_with(guard).0, guard, cx, locals, url_data);
                }
            },
            CssRule::Container(container) => {
                if container.conditions.0.iter().any(|c| cx.computed_context.matches_function_container(cx.stylist, c)) {
                    collect_mixin_locals(&container.rules.read_with(guard).0, guard, cx, locals, url_data);
                }
            },
            _ => {},
        }
    }
}

/// Evaluates parameters, defaults, and local custom properties for a mixin invocation.
pub(crate) fn evaluate_mixin_frame(
    spec: &MixinCallSpec,
    guards: &crate::shared_lock::StylesheetGuards,
    substitution_functions: &super::ComputedSubstitutionFunctions,
    stylist: &crate::stylist::Stylist,
    computed_context: &crate::values::computed::Context,
    attribute_tracker: &mut crate::dom::AttributeTracker,
) -> Option<Rc<Frame>> {
    if spec.args.len() > spec.mixin.parameters.len() {
        return None;
    }
    let parent = if let Some(ref p) = spec.parent {
        Some(evaluate_mixin_frame(p, guards, substitution_functions, stylist, computed_context, attribute_tracker)?)
    } else {
        None
    };
    let mut cx = SubstitutionReplacementContext::new(
        None,
        substitution_functions,
        stylist,
        computed_context,
        attribute_tracker,
    );
    cx.mixin_frame = parent.clone();
    let mut hasher = DefaultHasher::new();
    spec.mixin.name.hash(&mut hasher);
    ((&*spec.mixin as *const MixinRule) as usize).hash(&mut hasher);
    parent.as_ref().map(|f| f.seed).hash(&mut hasher);
    let dummy_result = Arc::new(VariableValue::new(
        String::new(),
        &spec.mixin.url_data,
        cssparser::TokenSerializationType::Nothing,
        cssparser::TokenSerializationType::Nothing,
    ));
    let frame = Rc::new(Frame {
        parameters: RefCell::new(vec![None; spec.mixin.parameters.len()]),
        locals: Default::default(),
        resolving: Default::default(),
        cycle_detected: Cell::new(false),
        seed: hasher.finish(),
        rule: None,
        mixin_rule: Some(spec.mixin.clone()),
        is_mixin: true,
        result: dummy_result,
        scope_skip: 0,
        parent,
    });
    let mut supplied_args = Vec::with_capacity(spec.mixin.parameters.len());
    for (index, param) in spec.mixin.parameters.iter().enumerate() {
        let arg = spec.args.get(index);
        let supplied = arg
            .and_then(|arg| cx.substitute_variable_value(arg, None).ok().map(|v| owned(v, arg)))
            .and_then(|v| frame.typed(Some(&param.name), v, Some(&param.syntax), &cx));
        supplied_args.push(supplied);
        frame.locals.borrow_mut().push((param.name.clone(), Binding::Ready(None)));
    }
    for (index, (param, supplied)) in spec.mixin.parameters.iter().zip(supplied_args).enumerate() {
        let value = if let Some(v) = supplied {
            frame.locals.borrow_mut()[index].1 = Binding::Ready(Some(v.clone()));
            Some(v)
        } else if let Some(ref default) = param.default {
            frame.locals.borrow_mut()[index].1 = Binding::Pending(default.clone());
            frame.local(index, &param.name, &mut cx)
        } else {
            None
        };
        frame.parameters.borrow_mut()[index] = value;
    }
    frame.locals.borrow_mut().clear();
    let guard = spec.scope.origin().guard(guards);
    let mut resolved_locals = Vec::new();
    collect_mixin_locals(&spec.mixin.rules.read_with(guard).0, guard, &cx, &mut resolved_locals, &spec.mixin.url_data);
    let local_names: Vec<Name> = resolved_locals.iter().map(|(n, _)| n.clone()).collect();
    frame.locals.borrow_mut().extend(resolved_locals);
    for (index, name) in local_names.iter().enumerate() {
        let _ = frame.local(index, name, &mut cx);
    }
    Some(frame)
}

/// Whether an unbraced argument's text is a named argument without a value: a dashed identifier
/// and a colon only (`--name:`, whitespace between and around allowed).
fn unvalued_named_argument(text: &str) -> bool {
    let text = text.trim();
    let Some(name) = text.strip_suffix(':') else { return false };
    let name = name.trim_end();
    name.starts_with("--") && !name.contains(|c: char| c.is_whitespace() || c == ':')
}

fn collect_statements(
    statements: &[FunctionStatement],
    cx: &SubstitutionReplacementContext,
    locals: &mut Vec<(Name, Arc<VariableValue>)>,
    result: &mut Option<Arc<VariableValue>>,
) {
    for stmt in statements {
        match stmt {
            FunctionStatement::Local(name, val) => {
                if let Some(existing) = locals.iter_mut().find(|(n, _)| n == name) {
                    existing.1 = val.clone();
                } else {
                    locals.push((name.clone(), val.clone()));
                }
            }
            FunctionStatement::Result(val) => *result = Some(val.clone()),
            FunctionStatement::Supports(_, ok, nested) => {
                if *ok {
                    collect_statements(nested, cx, locals, result);
                }
            }
            FunctionStatement::Media(media, nested) => {
                if cx.computed_context.matches_function_media(cx.stylist, media) {
                    collect_statements(nested, cx, locals, result);
                }
            }
            FunctionStatement::Container(conditions, nested) => {
                if conditions.iter().any(|c| cx.computed_context.matches_function_container(cx.stylist, c)) {
                    collect_statements(nested, cx, locals, result);
                }
            }
            FunctionStatement::Navigation(condition, nested) => {
                if condition
                    .evaluate(cx.stylist.device(), Some(cx.stylist.cascade_data()))
                    .to_bool(false)
                {
                    collect_statements(nested, cx, locals, result);
                }
            }
        }
    }
}

impl FunctionCall {
    pub(super) fn parse(
        name: Atom,
        position: usize,
        input: &mut Parser,
        cx: &mut SubstitutionParserContext,
    ) -> Result<Self, ParseError> {
        let mut arguments = Vec::new();
        if !input.is_exhausted() {
            loop {
                let state = input.state();
                let braced = input.expect_curly_bracket_block().is_ok();
                input.reset(&state);
                let (arg, text) = ArbitraryDeclarationValue::parse_free_form(input, cx, Delimiter::Comma, false)?;
                // css-mixins-1 § 3.1: the arguments are `<declaration-value>`s, which cannot be
                // empty (`--f(,)`, `--f(a,,b)`, `--f(a,)`, `--f({})`; only `--f()` has none), and a
                // named argument (`--name: <value>`) has a value after its colon.
                if arg.is_empty() || (!braced && unvalued_named_argument(text)) {
                    return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
                }
                arguments.push(arg);
                if input.is_exhausted() {
                    break;
                }
                input.expect_comma()?;
            }
        }
        Ok(Self { name, position, arguments })
    }

    pub(crate) fn replace<'a>(
        &'a self,
        source: &'a VariableValue,
        cx: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    ) -> Result<Substitution<'a>, ()> {
        let parent = cx.function_frame.clone();
        let skip = parent.as_ref().map_or(0, |p| p.scope_skip);
        let (rule, scope_skip) = cx.computed_context.lookup_function(cx.stylist, &self.name, skip).ok_or(())?;
        let mut resolved_locals = Vec::new();
        let mut resolved_result = None;
        collect_statements(&rule.statements, cx, &mut resolved_locals, &mut resolved_result);
        let result = resolved_result.ok_or(())?;
        if self.arguments.len() > rule.parameters.len() { return Err(()); }
        let mut ancestors = parent.clone();
        let mut depth = 0;
        while let Some(f) = ancestors {
            if f.rule.as_ref().is_some_and(|r| Arc::ptr_eq(r, &rule)) {
                f.cycle_detected.set(true);
                return Err(());
            }
            if depth >= 64 {
                return Err(());
            }
            ancestors = f.parent.clone();
            depth += 1;
        }
        let mut hasher = DefaultHasher::new();
        self.name.hash(&mut hasher);
        self.position.hash(&mut hasher);
        parent.as_ref().map(|f| f.seed).hash(&mut hasher);
        match cx.property_id {
            Some(PropertyIdRef::Custom(n)) => n.hash(&mut hasher),
            Some(PropertyIdRef::NonCustom(n)) => n.name().hash(&mut hasher),
            None => {}
        }
        let frame = Rc::new(Frame {
            parameters: RefCell::new(vec![None; rule.parameters.len()]),
            locals: Default::default(),
            resolving: Default::default(),
            cycle_detected: Cell::new(false),
            seed: hasher.finish(),
            rule: Some(rule.clone()),
            mixin_rule: None,
            is_mixin: false,
            result: result.clone(),
            scope_skip,
            parent,
        });
        let mut supplied_args = Vec::with_capacity(rule.parameters.len());
        for (index, param) in rule.parameters.iter().enumerate() {
            let previous_units = std::mem::take(&mut cx.function_units);
            let arg = self.arguments.get(index);
            if arg.is_none() && param.default.is_none() {
                cx.function_units = previous_units;
                return Err(());
            }
            let supplied = arg
                .and_then(|arg| cx.substitute_declaration_value(arg, source).ok())
                .and_then(|substitution| {
                    let (mut value, taint) = owned(substitution, source);
                    value.references.flags |= cx.function_units;
                    frame.typed(Some(&param.name), (value, taint), Some(&param.syntax), cx)
                });
            cx.function_units = previous_units;
            supplied_args.push(supplied);
            // Every parameter shadows the calling element's custom property of the same name
            // immediately, before any default is resolved, so earlier defaults referencing later
            // parameters become guaranteed-invalid instead of seeing outer/element bindings.
            frame.locals.borrow_mut().push((param.name.clone(), Binding::Ready(None)));
        }
        for (index, (param, supplied)) in rule.parameters.iter().zip(supplied_args).enumerate() {
            let value = if let Some(v) = supplied {
                frame.locals.borrow_mut()[index].1 = Binding::Ready(Some(v.clone()));
                Some(v)
            } else if let Some(default) = &param.default {
                frame.locals.borrow_mut()[index].1 = Binding::Pending(default.clone());
                frame.local(index, &param.name, cx)
            } else {
                None
            };
            frame.parameters.borrow_mut()[index] = value;
        }
        if frame.cycle_detected.get() {
            return Err(());
        }
        frame.locals.borrow_mut().clear();
        let local_names: Vec<Name> = resolved_locals.iter().map(|(n, _)| n.clone()).collect();
        frame
            .locals
            .borrow_mut()
            .extend(resolved_locals.into_iter().map(|(n, v)| (n, Binding::Pending(v))));
        // Evaluate all active locals to detect cycles through unreferenced locals.
        for (index, name) in local_names.iter().enumerate() {
            let _ = frame.local(index, name, cx);
            if frame.cycle_detected.get() {
                return Err(());
            }
        }
        let v = frame.substitute(&result, cx).ok_or(())?;
        if frame.cycle_detected.get() {
            return Err(());
        }
        let (v, tainted) = frame.typed(None, v, Some(&rule.returns), cx).ok_or(())?;
        cx.function_units |= v.references.flags & ReferenceFlags::NON_CUSTOM;
        Ok(Substitution::from_value(v, tainted))
    }
}
