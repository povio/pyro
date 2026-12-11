/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Parsing for registered custom properties.

use super::{
    rule::Descriptors as PropertyDescriptors,
    syntax::{
        Component as SyntaxComponent, ComponentName, Descriptor, Multiplier, data_type::DataType,
    },
};
use crate::custom_properties::ComputedValue as ComputedPropertyValue;
use crate::derives::*;
use crate::parser::{Parse, ParserContext};
use crate::properties;
use crate::properties::{CSSWideKeyword, CustomDeclarationValue, PropertyIdRef};
use crate::stylesheets::{CssRuleType, Origin, UrlExtraData};
use crate::substitution::AttrTaint;
use crate::values::{
    CustomIdent,
    animated::{self, Animate, Procedure},
    computed::{self, ToComputedValue},
    specified,
};
use cssparser::{BasicParseErrorKind, ParseErrorKind, Parser as CSSParser, TokenSerializationType};
use selectors::matching::QuirksMode;
use servo_arc::Arc;
use smallvec::SmallVec;
use std::fmt::{self, Write};
use style_traits::{
    CssWriter, ParseError as StyleParseError, ParsingMode, PropertySyntaxParseError,
    StyleParseErrorKind, ToCss, owned_str::OwnedStr,
};

/// A single component of the computed value.
pub type ComputedValueComponent = GenericValueComponent<
    computed::Length,
    computed::Number,
    computed::Percentage,
    computed::LengthPercentage,
    computed::Color,
    computed::Image,
    computed::url::ComputedUrl,
    computed::Integer,
    computed::Angle,
    computed::Time,
    computed::Resolution,
    computed::Transform,
>;

/// A single component of the specified value.
pub type SpecifiedValueComponent = GenericValueComponent<
    specified::Length,
    specified::Number,
    specified::Percentage,
    specified::LengthPercentage,
    specified::Color,
    specified::Image,
    specified::url::SpecifiedUrl,
    specified::Integer,
    specified::Angle,
    specified::Time,
    specified::Resolution,
    specified::Transform,
>;

impl<L, N, P, LP, C, Image, U, Integer, A, T, R, Transform>
    GenericValueComponent<L, N, P, LP, C, Image, U, Integer, A, T, R, Transform>
{
    fn serialization_types(&self) -> (TokenSerializationType, TokenSerializationType) {
        let first_token_type = match self {
            Self::Length(_) | Self::Angle(_) | Self::Time(_) | Self::Resolution(_) => {
                TokenSerializationType::Dimension
            },
            Self::Number(_) | Self::Integer(_) => TokenSerializationType::Number,
            Self::Percentage(_) | Self::LengthPercentage(_) => TokenSerializationType::Percentage,
            Self::Color(_)
            | Self::Image(_)
            | Self::Url(_)
            | Self::TransformFunction(_)
            | Self::TransformList(_) => TokenSerializationType::Function,
            Self::CustomIdent(_) => TokenSerializationType::Ident,
            Self::String(_) => TokenSerializationType::Other,
        };
        let last_token_type = if first_token_type == TokenSerializationType::Function {
            TokenSerializationType::Other
        } else {
            first_token_type
        };
        (first_token_type, last_token_type)
    }
}

/// A generic enum used for both specified value components and computed value components.
#[derive(
    Clone, ToCss, ToComputedValue, ToResolvedValue, Debug, MallocSizeOf, PartialEq, ToShmem,
)]
pub enum GenericValueComponent<
    Length,
    Number,
    Percentage,
    LengthPercentage,
    Color,
    Image,
    Url,
    Integer,
    Angle,
    Time,
    Resolution,
    TransformFunction,
> {
    /// A <length> value
    Length(Length),
    /// A <number> value
    Number(Number),
    /// A <percentage> value
    Percentage(Percentage),
    /// A <length-percentage> value
    LengthPercentage(LengthPercentage),
    /// A <color> value
    Color(Color),
    /// An <image> value
    Image(Image),
    /// A <url> value
    Url(Url),
    /// An <integer> value
    Integer(Integer),
    /// An <angle> value
    Angle(Angle),
    /// A <time> value
    Time(Time),
    /// A <resolution> value
    Resolution(Resolution),
    /// A <transform-function> value
    /// TODO(bug 1884606): <transform-function> `none` should not interpolate.
    TransformFunction(TransformFunction),
    /// A <custom-ident> value
    CustomIdent(CustomIdent),
    /// A <transform-list> value, equivalent to <transform-function>+
    /// TODO(bug 1884606): <transform-list> `none` should not interpolate.
    TransformList(ComponentList<Self>),
    /// A <string> value
    String(OwnedStr),
}

impl Animate for ComputedValueComponent {
    fn animate(&self, other: &Self, procedure: Procedure) -> Result<Self, ()> {
        match (self, other) {
            (Self::Length(a), Self::Length(b)) => Ok(Self::Length(a.animate(b, procedure)?)),
            (Self::Number(a), Self::Number(b)) => Ok(Self::Number(a.animate(b, procedure)?)),
            (Self::Percentage(a), Self::Percentage(b)) => {
                Ok(Self::Percentage(a.animate(b, procedure)?))
            },
            (Self::LengthPercentage(a), Self::LengthPercentage(b)) => {
                Ok(Self::LengthPercentage(a.animate(b, procedure)?))
            },
            (Self::Color(a), Self::Color(b)) => Ok(Self::Color(a.animate(b, procedure)?)),
            (Self::Integer(a), Self::Integer(b)) => Ok(Self::Integer(a.animate(b, procedure)?)),
            (Self::Angle(a), Self::Angle(b)) => Ok(Self::Angle(a.animate(b, procedure)?)),
            (Self::Time(a), Self::Time(b)) => Ok(Self::Time(a.animate(b, procedure)?)),
            (Self::Resolution(a), Self::Resolution(b)) => {
                Ok(Self::Resolution(a.animate(b, procedure)?))
            },
            // pyro: `<transform-function>` represents a single transform function; addition
            // accumulates compatible functions instead of concatenating a list, while `<transform-list>`
            // uses normal transform-list addition (concatenation).
            (Self::TransformFunction(a), Self::TransformFunction(b)) => {
                let proc = if procedure == Procedure::Add {
                    Procedure::Accumulate { count: 1 }
                } else {
                    procedure
                };
                Ok(Self::TransformFunction(a.animate(b, proc)?))
            },
            (Self::TransformList(a), Self::TransformList(b)) => {
                if a.multiplier != b.multiplier || a.components.len() != b.components.len() {
                    return Err(());
                }
                let mut components = Vec::with_capacity(a.components.len());
                for (ca, cb) in a.components.iter().zip(b.components.iter()) {
                    match (ca, cb) {
                        (Self::TransformFunction(ta), Self::TransformFunction(tb)) => {
                            components.push(Self::TransformFunction(ta.animate(tb, procedure)?));
                        },
                        _ => return Err(()),
                    }
                }
                Ok(Self::TransformList(ComponentList {
                    multiplier: a.multiplier,
                    components: components.into(),
                }))
            },
            _ => Err(()),
        }
    }
}

impl animated::ToAnimatedValue for ComputedValueComponent {
    type AnimatedValue = Self;

    fn to_animated_value(self, context: &animated::Context) -> Self::AnimatedValue {
        match self {
            Self::Length(v) => Self::Length(v.to_animated_value(context)),
            Self::LengthPercentage(v) => Self::LengthPercentage(v.to_animated_value(context)),
            Self::TransformFunction(v) => Self::TransformFunction(v.to_animated_value(context)),
            Self::TransformList(list) => Self::TransformList(ComponentList {
                multiplier: list.multiplier,
                components: list
                    .components
                    .into_iter()
                    .map(|c| c.to_animated_value(context))
                    .collect(),
            }),
            other => other,
        }
    }

    fn from_animated_value(animated: Self::AnimatedValue) -> Self {
        animated
    }
}

/// A list of component values, including the list's multiplier.
#[derive(Clone, ToComputedValue, ToResolvedValue, Debug, MallocSizeOf, PartialEq, ToShmem)]
pub struct ComponentList<Component> {
    /// Multiplier
    pub multiplier: Multiplier,
    /// The list of components contained.
    pub components: crate::OwnedSlice<Component>,
}

impl<Component: Animate> Animate for ComponentList<Component> {
    fn animate(&self, other: &Self, procedure: Procedure) -> Result<Self, ()> {
        if self.multiplier != other.multiplier {
            return Err(());
        }
        let components = animated::lists::by_computed_value::animate(
            &self.components,
            &other.components,
            procedure,
        )?;
        Ok(Self {
            multiplier: self.multiplier,
            components,
        })
    }
}

impl<Component: ToCss> ToCss for ComponentList<Component> {
    fn to_css<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: Write,
    {
        let mut iter = self.components.iter();
        let Some(first) = iter.next() else {
            return Ok(());
        };
        first.to_css(dest)?;

        // The separator implied by the multiplier for this list.
        let separator = match self.multiplier {
            // <https://drafts.csswg.org/cssom-1/#serialize-a-whitespace-separated-list>
            Multiplier::Space => " ",
            // <https://drafts.csswg.org/cssom-1/#serialize-a-comma-separated-list>
            Multiplier::Comma => ", ",
        };
        for component in iter {
            dest.write_str(separator)?;
            component.to_css(dest)?;
        }
        Ok(())
    }
}

/// A struct for a single specified registered custom property value that includes its original URL
/// data so the value can be uncomputed later.
#[derive(Clone, Debug, MallocSizeOf, ToCss, ToComputedValue, ToResolvedValue, ToShmem, ToTyped)]
#[typed(todo_derive_fields)]
pub struct Value<Component> {
    /// The registered custom property value.
    pub(crate) v: ValueInner<Component>,
    /// The URL data of the registered custom property from before it was computed. This is
    /// necessary to uncompute registered custom properties.
    #[css(skip)]
    url_data: UrlExtraData,
    /// Flag indicating whether this value is tainted by an attr().
    #[css(skip)]
    pub attr_tainted: bool,
    /// Whether computing this value consulted a viewport-relative length.
    #[css(skip)]
    pub(crate) viewport_dependent: bool,
}

impl<Component: PartialEq> PartialEq for Value<Component> {
    // Ignore the url_data and tainting fields when comparing values for equality.
    fn eq(&self, other: &Self) -> bool {
        self.v == other.v
    }
}

impl<Component: Animate> Animate for Value<Component> {
    fn animate(&self, other: &Self, procedure: Procedure) -> Result<Self, ()> {
        let v = self.v.animate(&other.v, procedure)?;
        Ok(Value {
            v,
            url_data: self.url_data.clone(),
            attr_tainted: self.attr_tainted || other.attr_tainted,
            viewport_dependent: self.viewport_dependent || other.viewport_dependent,
        })
    }
}

impl animated::ToAnimatedValue for ComputedValue {
    type AnimatedValue = Self;

    fn to_animated_value(self, context: &animated::Context) -> Self::AnimatedValue {
        let v = match self.v {
            ValueInner::Component(c) => ValueInner::Component(c.to_animated_value(context)),
            ValueInner::List(list) => ValueInner::List(ComponentList {
                multiplier: list.multiplier,
                components: list
                    .components
                    .into_iter()
                    .map(|c| c.to_animated_value(context))
                    .collect(),
            }),
            other @ ValueInner::Universal(_) => other,
        };
        Value {
            v,
            url_data: self.url_data,
            attr_tainted: self.attr_tainted,
            viewport_dependent: self.viewport_dependent,
        }
    }

    fn from_animated_value(animated: Self::AnimatedValue) -> Self {
        animated
    }
}

impl<Component> Value<Component> {
    /// Creates a new registered custom property value.
    pub fn new(v: ValueInner<Component>, url_data: UrlExtraData) -> Self {
        Self {
            v,
            url_data,
            attr_tainted: Default::default(),
            viewport_dependent: false,
        }
    }

    /// Creates a new registered custom property value presumed to have universal syntax.
    pub fn universal(var: Arc<ComputedPropertyValue>) -> Self {
        let attr_tainted = var.is_attr_tainted();
        let url_data = var.url_data.clone();
        let v = ValueInner::Universal(var);
        Self {
            v,
            url_data,
            attr_tainted,
            viewport_dependent: false,
        }
    }
}

impl<L, N, P, LP, C, Image, U, Integer, A, T, R, Transform>
    Value<GenericValueComponent<L, N, P, LP, C, Image, U, Integer, A, T, R, Transform>>
where
    Self: ToCss,
{
    fn serialization_types(&self) -> (TokenSerializationType, TokenSerializationType) {
        match &self.v {
            ValueInner::Component(component) => component.serialization_types(),
            ValueInner::Universal(_) => unreachable!(),
            ValueInner::List(list) => list
                .components
                .first()
                .map_or(Default::default(), |f| f.serialization_types()),
        }
    }

    /// Convert to an untyped variable value.
    pub fn to_variable_value(&self) -> ComputedPropertyValue {
        if let ValueInner::Universal(ref value) = self.v {
            return (**value).clone();
        }
        let serialization_types = self.serialization_types();
        ComputedPropertyValue::new(
            self.to_css_string(),
            &self.url_data,
            serialization_types.0,
            serialization_types.1,
        )
    }
}

/// A specified registered custom property value.
#[derive(
    Animate, ToComputedValue, ToResolvedValue, ToCss, Clone, Debug, MallocSizeOf, PartialEq, ToShmem,
)]
pub enum ValueInner<Component> {
    /// A single specified component value whose syntax descriptor component did not have a
    /// multiplier.
    Component(Component),
    /// A specified value whose syntax descriptor was the universal syntax definition.
    #[animation(error)]
    Universal(#[ignore_malloc_size_of = "Arc"] Arc<ComputedPropertyValue>),
    /// A list of specified component values whose syntax descriptor component had a multiplier.
    List(#[animation(field_bound)] ComponentList<Component>),
}

/// Specified custom property value.
pub type SpecifiedValue = Value<SpecifiedValueComponent>;

/// Computed custom property value.
pub type ComputedValue = Value<ComputedValueComponent>;

impl SpecifiedValue {
    /// Convert a registered custom property to a Computed custom property value, given input and a
    /// property registration.
    pub fn compute(
        input: &mut CSSParser,
        registration: &PropertyDescriptors,
        url_data: &UrlExtraData,
        context: &computed::Context,
        allow_computationally_dependent: AllowComputationallyDependent,
        attr_taint: AttrTaint,
        property_id: Option<PropertyIdRef>,
    ) -> Result<ComputedValue, ()> {
        debug_assert!(!registration.is_universal(), "Shouldn't be needed");
        let Some(ref syntax) = registration.syntax else {
            return Err(());
        };
        let Ok(value) = Self::parse(
            input,
            syntax,
            url_data,
            allow_computationally_dependent,
            attr_taint,
            property_id,
        ) else {
            return Err(());
        };

        let (mut computed, used) = context.track_viewport_use(|| value.to_computed_value(context));
        computed.viewport_dependent |= used;
        Ok(computed)
    }

    /// Parse and validate a registered custom property value according to its syntax descriptor,
    /// and check for computational independence.
    pub fn parse(
        input: &mut CSSParser,
        syntax: &Descriptor,
        url_data: &UrlExtraData,
        allow_computationally_dependent: AllowComputationallyDependent,
        attr_taint: AttrTaint,
        property_id: Option<PropertyIdRef>,
    ) -> Result<Self, StyleParseError> {
        let parsing_mode = match allow_computationally_dependent {
            AllowComputationallyDependent::No => ParsingMode::DISALLOW_COMPUTATIONALLY_DEPENDENT,
            AllowComputationallyDependent::Yes => ParsingMode::DEFAULT,
        };
        let context = ParserContext::new_with_property_id(
            Origin::Author,
            url_data,
            Some(CssRuleType::Style),
            parsing_mode,
            QuirksMode::NoQuirks,
            /* namespaces = */ Default::default(),
            None,
            None,
            attr_taint,
            property_id,
        );

        Self::parse_with_context(&context, input, syntax)
    }

    pub(crate) fn parse_with_context(
        context: &ParserContext,
        input: &mut CSSParser,
        syntax: &Descriptor,
    ) -> Result<Self, StyleParseError> {
        let url_data = context.url_data;
        if syntax.is_universal() {
            let parsed = ComputedPropertyValue::parse(context, input)?;
            return Ok(Self::new(
                ValueInner::Universal(Arc::new(parsed)),
                url_data.clone(),
            ));
        }

        let mut values = SmallComponentVec::new();
        let mut multiplier = None;
        {
            let mut parser = Parser::new(syntax, &mut values, &mut multiplier);
            parser.parse(context, input)?;
        }
        let v = if let Some(multiplier) = multiplier {
            ValueInner::List(ComponentList {
                multiplier,
                components: values.to_vec().into(),
            })
        } else {
            ValueInner::Component(values[0].clone())
        };
        Ok(Self::new(v, url_data.clone()))
    }
}

impl ComputedValue {
    /// The matched computed components, retaining list boundaries and the syntax branch.
    pub fn components(&self) -> Option<&[ComputedValueComponent]> {
        match &self.v {
            ValueInner::Component(value) => Some(std::slice::from_ref(value)),
            ValueInner::List(list) => Some(&list.components),
            ValueInner::Universal(_) => None,
        }
    }

    /// Uncomputes the value so that it can go back into the cascade.
    pub fn to_declared_value(&self) -> properties::CustomDeclarationValue {
        if let ValueInner::Universal(ref var) = self.v {
            // The attr()-taint of the wrapper must survive the round-trip through the declared
            // value, otherwise re-cascading the reference-free inner value
            // would launder the taint and allow attribute-derived URLs to be fetched.
            // This is necessary because we currently reimplement the cascade for animations in
            // Servo_GetComputedKeyframeValues. We should instead just use the 'normal' path for
            // animated values. For more information see Bug 1883255.
            // https://drafts.csswg.org/css-values-5/#attr-security
            if self.attr_tainted && !var.is_attr_tainted() {
                let mut tainted = (**var).clone();
                tainted.explicitly_attr_tainted = true;
                return properties::CustomDeclarationValue::Unparsed(Arc::new(tainted));
            }
            return properties::CustomDeclarationValue::Unparsed(Arc::clone(var));
        }
        properties::CustomDeclarationValue::Parsed(Arc::new(ToComputedValue::from_computed_value(
            self,
        )))
    }

    /// Returns the contained variable value if it exists, otherwise `None`.
    pub fn as_universal(&self) -> Option<&Arc<ComputedPropertyValue>> {
        if let ValueInner::Universal(ref var) = self.v {
            Some(var)
        } else {
            None
        }
    }
}

/// Whether the computed value parsing should allow computationaly dependent values like 3em or
/// var(-foo).
///
/// https://drafts.css-houdini.org/css-properties-values-api-1/#computationally-independent
pub enum AllowComputationallyDependent {
    /// Only computationally independent values are allowed.
    No,
    /// Computationally independent and dependent values are allowed.
    Yes,
}

type SmallComponentVec = SmallVec<[SpecifiedValueComponent; 1]>;

struct Parser<'a> {
    syntax: &'a Descriptor,
    output: &'a mut SmallComponentVec,
    output_multiplier: &'a mut Option<Multiplier>,
}

impl<'a> Parser<'a> {
    fn new(
        syntax: &'a Descriptor,
        output: &'a mut SmallComponentVec,
        output_multiplier: &'a mut Option<Multiplier>,
    ) -> Self {
        Self {
            syntax,
            output,
            output_multiplier,
        }
    }

    fn parse(
        &mut self,
        context: &ParserContext,
        input: &mut CSSParser,
    ) -> Result<(), StyleParseError> {
        for component in self.syntax.components.iter() {
            let result = input.try_parse(|input| {
                input.parse_entirely(|input| {
                    Self::parse_value(context, input, component)
                })
            });
            let Ok(values) = result else { continue };
            self.output.extend(values);
            *self.output_multiplier = component.multiplier();
            break;
        }
        if self.output.is_empty() {
            return Err(StyleParseError::from_basic_kind(
                BasicParseErrorKind::EndOfInput,
            ));
        }
        Ok(())
    }

    fn parse_value(
        context: &ParserContext,
        input: &mut CSSParser,
        component: &SyntaxComponent,
    ) -> Result<SmallComponentVec, StyleParseError> {
        let mut values = SmallComponentVec::new();
        values.push(Self::parse_component_without_multiplier(
            context, input, component,
        )?);

        if let Some(multiplier) = component.multiplier() {
            loop {
                let result = Self::expect_multiplier(input, &multiplier);
                if Self::expect_multiplier_yielded_eof_error(&result) {
                    break;
                }
                result?;
                values.push(Self::parse_component_without_multiplier(
                    context, input, component,
                )?);
            }
        }
        Ok(values)
    }

    fn parse_component_without_multiplier(
        context: &ParserContext,
        input: &mut CSSParser,
        component: &SyntaxComponent,
    ) -> Result<SpecifiedValueComponent, StyleParseError> {
        let data_type = match component.name() {
            ComponentName::DataType(ty) => ty,
            ComponentName::Ident(name) => {
                let ident = CustomIdent::parse(input, &[])?;
                if ident != *name {
                    return Err(StyleParseError::custom(
                        StyleParseErrorKind::UnspecifiedError,
                    ));
                }
                return Ok(SpecifiedValueComponent::CustomIdent(ident));
            },
        };

        let value = match data_type {
            DataType::Length => {
                SpecifiedValueComponent::Length(specified::Length::parse(context, input)?)
            },
            DataType::Number => {
                SpecifiedValueComponent::Number(specified::Number::parse(context, input)?)
            },
            DataType::Percentage => {
                SpecifiedValueComponent::Percentage(specified::Percentage::parse(context, input)?)
            },
            DataType::LengthPercentage => SpecifiedValueComponent::LengthPercentage(
                specified::LengthPercentage::parse(context, input)?,
            ),
            DataType::Color => {
                SpecifiedValueComponent::Color(specified::Color::parse(context, input)?)
            },
            DataType::Image => {
                SpecifiedValueComponent::Image(specified::Image::parse_forbid_none(context, input)?)
            },
            DataType::Url => {
                SpecifiedValueComponent::Url(specified::url::SpecifiedUrl::parse(context, input)?)
            },
            DataType::Integer => {
                SpecifiedValueComponent::Integer(specified::Integer::parse(context, input)?)
            },
            DataType::Angle => {
                SpecifiedValueComponent::Angle(specified::Angle::parse(context, input)?)
            },
            DataType::Time => {
                SpecifiedValueComponent::Time(specified::Time::parse(context, input)?)
            },
            DataType::Resolution => {
                SpecifiedValueComponent::Resolution(specified::Resolution::parse(context, input)?)
            },
            DataType::TransformFunction => {
                let transform = specified::Transform::parse(context, input)?;
                if transform.0.is_empty()
                    || (component.multiplier() != Some(Multiplier::Space) && transform.0.len() != 1)
                {
                    return Err(StyleParseError::custom(StyleParseErrorKind::UnspecifiedError));
                }
                SpecifiedValueComponent::TransformFunction(transform)
            },
            DataType::CustomIdent => {
                let name = CustomIdent::parse(input, &[])?;
                SpecifiedValueComponent::CustomIdent(name)
            },
            DataType::TransformList => {
                let mut values = vec![];
                let Some(multiplier) = component.unpremultiplied().multiplier() else {
                    debug_assert!(false, "Unpremultiplied <transform-list> had no multiplier?");
                    return Err(StyleParseError::custom(
                        StyleParseErrorKind::PropertySyntaxField(
                            PropertySyntaxParseError::UnexpectedEOF,
                        ),
                    ));
                };
                debug_assert_eq!(multiplier, Multiplier::Space);
                loop {
                    let transform = specified::Transform::parse(context, input)?;
                    if transform.0.is_empty() {
                        return Err(StyleParseError::custom(StyleParseErrorKind::UnspecifiedError));
                    }
                    values.push(SpecifiedValueComponent::TransformFunction(transform));
                    let result = Self::expect_multiplier(input, &multiplier);
                    if Self::expect_multiplier_yielded_eof_error(&result) {
                        break;
                    }
                    result?;
                }
                let list = ComponentList {
                    multiplier,
                    components: values.into(),
                };
                SpecifiedValueComponent::TransformList(list)
            },
            DataType::String => {
                let string = input.expect_string()?;
                SpecifiedValueComponent::String(string.as_ref().to_owned().into())
            },
        };
        Ok(value)
    }

    fn expect_multiplier_yielded_eof_error(result: &Result<(), StyleParseError>) -> bool {
        matches!(
            result,
            Err(StyleParseError {
                kind: ParseErrorKind::Basic(BasicParseErrorKind::EndOfInput),
                ..
            })
        )
    }

    fn expect_multiplier(
        input: &mut CSSParser,
        multiplier: &Multiplier,
    ) -> Result<(), StyleParseError> {
        match multiplier {
            Multiplier::Space => {
                input.expect_whitespace()?;
                if input.is_exhausted() {
                    // If there was trailing whitespace, do not interpret it as a multiplier
                    return Err(StyleParseError::from_basic_kind(
                        BasicParseErrorKind::EndOfInput,
                    ));
                }
                Ok(())
            },
            Multiplier::Comma => Ok(input.expect_comma()?),
        }
    }
}

/// An animated value for custom property.
#[derive(Clone, Debug, MallocSizeOf)]
pub struct CustomAnimatedValue {
    /// The name of the custom property.
    pub(crate) name: crate::custom_properties::Name,
    /// The computed value of the custom property.
    /// `None` represents the guaranteed-invalid value.
    pub(crate) value: Option<ComputedValue>,
}

impl CustomAnimatedValue {
    /// Whether this custom animated value is `attr()`-tainted.
    pub fn is_attr_tainted(&self) -> bool {
        self.value.as_ref().is_some_and(|v| v.attr_tainted)
    }
}

impl PartialEq for CustomAnimatedValue {
    fn eq(&self, other: &Self) -> bool {
        // The sampled value goes back into the cascade. A change in its taint alone
        // can change the validity of declarations that substitute it.
        self.name == other.name
            && self.value == other.value
            && self.value.as_ref().map(|v| v.attr_tainted) == other.value.as_ref().map(|v| v.attr_tainted)
    }
}

impl Animate for CustomAnimatedValue {
    fn animate(&self, other: &Self, procedure: Procedure) -> Result<Self, ()> {
        if self.name != other.name {
            return Err(());
        }
        let value = self.value.animate(&other.value, procedure)?;
        if let Procedure::Interpolate { progress } = procedure {
            if progress == 0.0 {
                return Ok(self.clone());
            }
            if progress == 1.0 {
                return Ok(other.clone());
            }
        }
        Ok(Self {
            name: self.name.clone(),
            value,
        })
    }
}

impl CustomAnimatedValue {
    pub(crate) fn from_computed(
        name: &crate::custom_properties::Name,
        value: Option<&ComputedValue>,
        context: &animated::Context,
    ) -> Self {
        use animated::ToAnimatedValue;
        Self {
            name: name.clone(),
            value: value.cloned().map(|v| v.to_animated_value(context)),
        }
    }

    pub(crate) fn from_declaration(
        declaration: &properties::CustomDeclaration,
        context: &mut computed::Context,
    ) -> Option<Self> {
        let computed_value = match declaration.value {
            properties::CustomDeclarationValue::Unparsed(ref value) => Some({
                debug_assert!(
                    context.builder.stylist.is_some(),
                    "Need a Stylist to get property registration!"
                );
                let registration = context
                    .builder
                    .stylist
                    .unwrap()
                    .get_custom_property_registration(&declaration.name);
                if registration.is_universal() {
                    // FIXME: Do we need to perform substitution here somehow?
                    ComputedValue::universal(Arc::clone(value))
                } else {
                    let mut input = CSSParser::new(&value.css);
                    let tainted = value.is_attr_tainted();
                    let attr_taint = if tainted {
                        crate::substitution::AttrTaint::new_fully_tainted(value.css.len())
                    } else {
                        Default::default()
                    };
                    let mut computed = SpecifiedValue::compute(
                        &mut input,
                        registration,
                        &value.url_data,
                        context,
                        AllowComputationallyDependent::Yes,
                        attr_taint,
                        Some(PropertyIdRef::from(&declaration.name)),
                    )
                    .unwrap_or_else(|_| ComputedValue::universal(Arc::clone(value)));
                    computed.attr_tainted |= tainted;
                    computed
                }
            }),
            properties::CustomDeclarationValue::Parsed(ref v) => Some(v.to_computed_value(context)),
            properties::CustomDeclarationValue::CSSWideKeyword(keyword) => {
                let stylist = context.builder.stylist.unwrap();
                let registration = stylist.get_custom_property_registration(&declaration.name);
                match keyword {
                    CSSWideKeyword::Initial => stylist
                        .get_custom_property_initial_values()
                        .get(registration, &declaration.name),
                    CSSWideKeyword::Inherit => context
                        .builder
                        .inherited_custom_properties()
                        .get(registration, &declaration.name),
                    CSSWideKeyword::Unset => {
                        if registration.inherits() {
                            context
                                .builder
                                .inherited_custom_properties()
                                .get(registration, &declaration.name)
                        } else {
                            stylist
                                .get_custom_property_initial_values()
                                .get(registration, &declaration.name)
                        }
                    },
                    // FIXME(emilio, bug 1533327): I think revert (and
                    // revert-layer) handling is not fine here, but what to
                    // do instead?
                    //
                    // Seems we'd need the computed value as if it was
                    // revert, somehow. Returning `None` seems fine for now...
                    //
                    // Note that once this is fixed, this method should be
                    // able to return `Self` instead of Option<Self>`.
                    CSSWideKeyword::Revert
                    | CSSWideKeyword::RevertRule
                    | CSSWideKeyword::RevertLayer => return None,
                }
                .cloned()
            },
        };
        Some(Self {
            name: declaration.name.clone(),
            value: computed_value,
        })
    }

    pub(crate) fn to_declaration(&self) -> properties::PropertyDeclaration {
        properties::PropertyDeclaration::Custom(properties::CustomDeclaration {
            name: self.name.clone(),
            value: match &self.value {
                Some(value) => value.to_declared_value(),
                None => CustomDeclarationValue::CSSWideKeyword(CSSWideKeyword::Initial),
            },
        })
    }
}
