//! Computation of *resolved* CSS property values, as exposed to JavaScript by
//! `getComputedStyle()`.
//!
//! For most properties the resolved value is the stylo computed value. For
//! layout-dependent properties (`width`/`height`, margins, padding, insets,
//! `transform-origin`, grid track sizes) it is the *used* value, computed from
//! the most recent layout.

use cssparser::Parser;
use selectors::matching::QuirksMode;
use style::computed_values::box_sizing::T as BoxSizing;
use style::computed_values::position::T as Position;
use style::parser::ParserContext;
use style::properties::declaration_block::{Importance, parse_style_attribute};
use style::properties::{
    ComputedValues, NonCustomPropertyId, PropertyDeclaration, PropertyDeclarationBlock,
    PropertyDeclarationId, PropertyId, ShorthandId, SourcePropertyDeclaration,
    parse_one_declaration_into,
};
use style::servo_arc::Arc as ServoArc;
use style::stylesheets::supports_rule::parse_condition_or_declaration;
use style::stylesheets::{CssRuleType, Origin, OriginSet, UrlExtraData};
use style::stylist::RegisterCustomPropertyResult;
use style::values::computed::length::CSSPixelLength;
use style::values::computed::{GridTemplateAreas, GridTemplateComponent, LengthPercentage};
use style::values::generics::position::{Inset as GenericInset, PreferredRatio};
use style::values::resolved;
use style::values::specified::box_::{DisplayInside, DisplayOutside};
use style::values::specified::position::GridLanesDirection;
use style_traits::{CssStringWriter, ParsingMode, ToCss};
use stylo_taffy::CopyStyleGetters;

use blitz_traits::node_id::NodeId;
use url::Url;

use crate::BaseDocument;
use crate::layout::replaced::is_replaced_element;
use crate::local_name;

/// Serialize a used length (in CSS pixels) the way stylo serializes computed lengths
pub(crate) fn format_px(px: f32) -> String {
    CSSPixelLength::new(px).to_css_string()
}

/// Resolve a computed inset value to CSS pixels against the given percentage
/// basis. Returns `None` for `auto` (and unsupported anchor functions).
fn resolve_inset<P>(val: &GenericInset<P, LengthPercentage>, basis: f32) -> Option<f32> {
    match val {
        GenericInset::LengthPercentage(lp) => Some(lp.resolve(CSSPixelLength::new(basis)).px()),
        _ => None,
    }
}

/// Serialize a transform matrix component with six significant digits.
fn format_matrix_component(v: f64) -> String {
    if v == 0.0 { return "0".into(); }
    let rounded = format!("{v:.5e}");
    let (mantissa, exponent) = rounded.split_once('e').unwrap_or((&rounded, "0"));
    let exponent = exponent.parse::<i32>().unwrap_or(0);
    if !(-6..21).contains(&exponent) {
        return format!("{}e{exponent}", mantissa.trim_end_matches('0').trim_end_matches('.'));
    }
    rounded.parse::<f64>().unwrap_or(v).to_string()
}

/// Serialize a used transform matrix the way `getComputedStyle()` does
/// (`matrix(...)` for 2D transforms, `matrix3d(...)` otherwise).
fn format_matrix(m: &euclid::default::Transform3D<f64>) -> String {
    let c = format_matrix_component;
    if !m.is_2d() {
        format!(
            "matrix3d({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})",
            c(m.m11),
            c(m.m12),
            c(m.m13),
            c(m.m14),
            c(m.m21),
            c(m.m22),
            c(m.m23),
            c(m.m24),
            c(m.m31),
            c(m.m32),
            c(m.m33),
            c(m.m34),
            c(m.m41),
            c(m.m42),
            c(m.m43),
            c(m.m44)
        )
    } else {
        format!(
            "matrix({}, {}, {}, {}, {}, {})",
            c(m.m11),
            c(m.m12),
            c(m.m21),
            c(m.m22),
            c(m.m41),
            c(m.m42)
        )
    }
}

/// Check whether `name` names a CSS property supported by the style engine.
/// Custom properties (`--*`) are not considered "supported" here, matching the
/// behaviour of the `in` operator on `CSSStyleDeclaration` objects in browsers.
pub fn css_property_is_supported(name: &str) -> bool {
    matches!(
        PropertyId::parse_enabled_for_all_content(name),
        Ok(property_id) if !matches!(property_id, PropertyId::Custom(_))
    )
}

/// Parse a CSS `transform` list into a 4x4 matrix, as required by the
/// `DOMMatrix(DOMString)` constructor and `DOMMatrix.setMatrixValue()`
/// (<https://drafts.fxtf.org/geometry/#parse-a-string-into-an-abstract-matrix>).
///
/// Returns the 16 matrix components in column-major order (`m11, m12, ...,
/// m44`) and whether the list contained only 2D transform functions.
/// Returns `None` if the string fails to parse as a transform list or uses
/// relative lengths (which cannot be resolved without a context).
pub fn parse_transform_matrix(value: &str) -> Option<([f64; 16], bool)> {
    use style::properties::longhands::transform;
    // Transform lists cannot contain URLs, so any base URL will do
    let url_data = UrlExtraData(ServoArc::new(Url::parse("about:blank").unwrap()));
    let context = ParserContext::new(
        Origin::Author,
        &url_data,
        Some(CssRuleType::Style),
        ParsingMode::DEFAULT,
        QuirksMode::NoQuirks,
        Default::default(),
        None,
        None,
        Default::default(),
    );
    let mut parser = Parser::new(value);
    let transform = parser
        .parse_entirely(|t| transform::parse(&context, t))
        .ok()?;
    let (m, is_3d) = transform.to_transform_3d_matrix_f64(None).ok()?;
    Some((
        [
            m.m11, m.m12, m.m13, m.m14, m.m21, m.m22, m.m23, m.m24, m.m31, m.m32, m.m33, m.m34,
            m.m41, m.m42, m.m43, m.m44,
        ],
        !is_3d,
    ))
}

/// The names of the properties exposed by the `CSSStyleDeclaration` returned
/// from `getComputedStyle()` (its indexed properties): every enabled longhand,
/// sorted alphabetically.
pub fn resolved_style_property_names() -> &'static [&'static str] {
    static NAMES: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        let mut names: Vec<&'static str> = NonCustomPropertyId::iter()
            .filter_map(|id| id.as_longhand())
            .map(|longhand| longhand.name())
            .filter(|name| PropertyId::parse_enabled_for_all_content(name).is_ok())
            .collect();
        names.sort_unstable();
        names
    })
}

impl BaseDocument {
    /// Check whether `value` is a valid value for the CSS property `property`.
    /// Used by CSSOM APIs (`element.style.setProperty` and friends), which must
    /// ignore invalid declarations.
    pub fn css_declaration_is_valid(&self, property: &str, value: &str) -> bool {
        let Ok(property_id) = PropertyId::parse_enabled_for_all_content(property) else {
            return false;
        };
        let mut declarations = SourcePropertyDeclaration::default();
        parse_one_declaration_into(
            &mut declarations,
            property_id,
            value,
            Origin::Author,
            &self.url.url_extra_data(),
            None,
            ParsingMode::DEFAULT,
            QuirksMode::NoQuirks,
            CssRuleType::Style,
        )
        .is_ok()
    }

    /// Parse a `style` attribute string into a [`PropertyDeclarationBlock`].
    /// Invalid declarations are dropped (per CSS error recovery).
    fn parse_style_attr_block(&self, style_attr: &str) -> PropertyDeclarationBlock {
        parse_style_attribute(
            style_attr,
            &self.url.url_extra_data(),
            None,
            QuirksMode::NoQuirks,
            CssRuleType::Style,
        )
    }

    /// The canonical CSSOM serialization of a `style` attribute string
    /// (`CSSStyleDeclaration.cssText` getter).
    pub fn style_attr_serialize(&self, style_attr: &str) -> String {
        let block = self.parse_style_attr_block(style_attr);
        let mut css = CssStringWriter::new();
        let _ = block.to_css(&mut css);
        css
    }

    /// The canonical serialization of `property`'s value in a `style` attribute
    /// string (`CSSStyleDeclaration.getPropertyValue()`). Handles shorthands.
    /// Returns an empty string if the property is not set or not recognised.
    pub fn style_attr_get_property(&self, style_attr: &str, property: &str) -> String {
        let Ok(property_id) = PropertyId::parse_enabled_for_all_content(property) else {
            return String::new();
        };
        let block = self.parse_style_attr_block(style_attr);
        let mut css = CssStringWriter::new();
        let _ = block.property_value_to_css(&property_id, &mut css);
        css
    }

    /// Set `property` to `value` in a `style` attribute string
    /// (`CSSStyleDeclaration.setProperty()`), expanding shorthands.
    ///
    /// Returns the new (canonically serialized) style attribute, or `None` if
    /// the declaration was invalid (in which case the style is unchanged, per
    /// CSSOM). An empty `value` removes the property.
    pub fn style_attr_set_property(
        &self,
        style_attr: &str,
        property: &str,
        value: &str,
        important: bool,
    ) -> Option<String> {
        let property_id = PropertyId::parse_enabled_for_all_content(property).ok()?;
        let mut block = self.parse_style_attr_block(style_attr);

        if value.trim().is_empty() {
            if let Some(first_declaration) = block.first_declaration_to_remove(&property_id) {
                block.remove_property(&property_id, first_declaration);
            }
        } else {
            let mut source = SourcePropertyDeclaration::default();
            parse_one_declaration_into(
                &mut source,
                property_id,
                value,
                Origin::Author,
                &self.url.url_extra_data(),
                None,
                ParsingMode::DEFAULT,
                QuirksMode::NoQuirks,
                CssRuleType::Style,
            )
            .ok()?;
            let importance = if important {
                Importance::Important
            } else {
                Importance::Normal
            };
            block.extend(source.drain(), importance);
        }

        let mut css = CssStringWriter::new();
        let _ = block.to_css(&mut css);
        Some(css)
    }

    /// Remove `property` from a `style` attribute string
    /// (`CSSStyleDeclaration.removeProperty()`), removing all longhands if it
    /// is a shorthand.
    ///
    /// Returns the new (canonically serialized) style attribute and the removed
    /// property's previous serialized value.
    pub fn style_attr_remove_property(
        &self,
        style_attr: &str,
        property: &str,
    ) -> Option<(String, String)> {
        let property_id = PropertyId::parse_enabled_for_all_content(property).ok()?;
        let mut block = self.parse_style_attr_block(style_attr);

        let mut removed_value = CssStringWriter::new();
        let _ = block.property_value_to_css(&property_id, &mut removed_value);
        if let Some(first_declaration) = block.first_declaration_to_remove(&property_id) {
            block.remove_property(&property_id, first_declaration);
        }

        let mut css = CssStringWriter::new();
        let _ = block.to_css(&mut css);
        Some((css, removed_value))
    }

    /// Evaluate a `@supports` condition (e.g. `(display: grid)`,
    /// `selector(:hover)`) or a bare declaration (e.g. `display: grid`), as
    /// used by the CSSOM `CSS.supports(conditionText)` API. Returns `false`
    /// for unparseable conditions.
    pub fn css_supports_condition(&self, condition: &str) -> bool {
        let mut parser = Parser::new(condition);
        let Ok(condition) = parser.parse_entirely(parse_condition_or_declaration) else {
            return false;
        };

        let url_data = self.url.url_extra_data();
        let mut context = ParserContext::new(
            Origin::Author,
            &url_data,
            Some(CssRuleType::Style),
            ParsingMode::DEFAULT,
            QuirksMode::NoQuirks,
            Default::default(),
            None,
            None,
            Default::default(),
        );
        condition.eval(&mut context)
    }

    /// Register a custom property via script (`CSS.registerProperty()`).
    /// On success all styles are invalidated so that declarations of the
    /// property are re-parsed against the new registration.
    pub fn register_custom_property(
        &mut self,
        name: &str,
        syntax: &str,
        inherits: bool,
        initial_value: Option<&str>,
    ) -> RegisterCustomPropertyResult {
        let url_data = self.url.url_extra_data();
        let result =
            self.stylist
                .register_custom_property(&url_data, name, syntax, inherits, initial_value);
        if matches!(result, RegisterCustomPropertyResult::SuccessfullyRegistered) {
            self.stylist
                .force_stylesheet_origins_dirty(OriginSet::all());
        }
        result
    }

    /// Compute the resolved value of a CSS property for the given node, as exposed
    /// by `getComputedStyle()`. Returns an empty string for unknown properties and
    /// for nodes without styles.
    ///
    /// Layout-dependent properties (`width`/`height`, margins, padding, insets,
    /// `transform-origin`, `grid-template-rows`/`columns`) resolve to *used* values, so [`resolve`](Self::resolve) should be called
    /// before this method to ensure layout is up to date.
    pub fn resolved_style_value(&self, node_id: NodeId, property_name: &str) -> String {
        self.resolved_style_value_with_style(node_id, property_name, None)
    }

    /// Resolve a sampled transform against the existing layout without mutating
    /// the document (used for CSS transition transform readback).
    pub fn resolved_transform_value(&self, node_id: NodeId, property: &str, style: &ComputedValues) -> String {
        self.resolved_style_value_with_style(node_id, property, Some(style))
    }

    pub fn sampled_calc_size(&self, node_id: NodeId, width: bool, sampled: &ComputedValues) -> Option<f32> {
        use style::values::computed::Size;
        let node = self.get_node(node_id)?;
        let live = node.primary_styles()?;
        if !live.writing_mode.is_horizontal() { return None; }
        let (live, sampled) = (live.get_position(), sampled.get_position());
        let sizes = if width { (&live.width, &sampled.width) } else { (&live.height, &sampled.height) };
        let endpoint = sizes.0.prepared_size();
        let size = sizes.1.prepared_size();
        let keyword = |value: &Size| matches!(value, Size::Auto | Size::MinContent | Size::MaxContent | Size::FitContent | Size::Stretch);
        if keyword(size) && endpoint != size {
            let parent = self.non_anonymous_layout_parent(node)?;
            let layout = self.physical_unrounded_layout(parent.id);
            let available = if width { layout.content_box_width() } else { layout.content_box_height() };
            return self.sampled_basis_in_block_flow(node_id, width, Some(available), size);
        }
        if let Size::LengthPercentage(lp) = size {
            if endpoint != size {
                let parent = self.non_anonymous_layout_parent(node)?;
                let layout = self.physical_unrounded_layout(parent.id);
                let available = if width {
                    layout.content_box_width()
                } else if self.has_definite_height(parent) {
                    layout.content_box_height()
                } else {
                    return None;
                };
                let node_layout = self.physical_unrounded_layout(node_id);
                let floor = if live.box_sizing != BoxSizing::BorderBox { 0.0 } else if width {
                    node_layout.padding.left + node_layout.padding.right + node_layout.border.left + node_layout.border.right
                } else {
                    node_layout.padding.top + node_layout.padding.bottom + node_layout.border.top + node_layout.border.bottom
                };
                return Some(lp.0.resolve(CSSPixelLength::new(available)).px().max(floor));
            }
        }
        let matching_keyword = matches!((endpoint, size),
            (Size::Auto, Size::CalcSizeAuto(_)) | (Size::MinContent, Size::CalcSizeMinContent(_)) |
            (Size::MaxContent, Size::CalcSizeMaxContent(_)) | (Size::FitContent, Size::CalcSizeFitContent(_)));
        let fallback_calc = node.layout_data().calc_size_inputs[usize::from(!width)].is_none();
        if matching_keyword || matches!(endpoint, Size::LengthPercentage(_)) || fallback_calc {
            use style::values::computed::MaxSize;
            let (minimum, maximum) = if width { (&live.min_width, &live.max_width) } else { (&live.min_height, &live.max_height) };
            if !minimum.is_auto() { return None; }
            let ceiling = match maximum {
                MaxSize::None => f32::INFINITY,
                MaxSize::LengthPercentage(value) if matches!(size, Size::CalcSizeMaxContent(_)) => value.0.to_length()?.px(),
                _ => return None,
            };
            let calculation = match size {
                Size::CalcSizeAuto(value) | Size::CalcSizeFitContent(value) | Size::CalcSizeMinContent(value) | Size::CalcSizeMaxContent(value) | Size::CalcSizeStretch(value) => value,
                _ => return None,
            };
            let parent = self.non_anonymous_layout_parent(node)?;
            let parent_style = parent.primary_styles()?;
            let parent_position = parent_style.get_position();
            let parent_size = if width { &parent_position.width } else { &parent_position.height };
            let layout = self.physical_unrounded_layout(parent.id);
            let percent = matches!(parent_size, Size::LengthPercentage(length) if length.0.to_length().is_some())
                .then(|| if width { layout.content_box_width() } else { layout.content_box_height() });
            let basis = self.sampled_basis_in_block_flow(node_id, width, percent, size)?;
            let layout = self.physical_unrounded_layout(node_id);
            let floor = if live.box_sizing != BoxSizing::BorderBox { 0.0 } else if width {
                layout.padding.left + layout.padding.right + layout.border.left + layout.border.right
            } else { layout.padding.top + layout.padding.bottom + layout.border.top + layout.border.bottom };
            return Some(calculation.0.resolve_size(CSSPixelLength::new(basis), CSSPixelLength::new(percent.unwrap_or_default())).px().min(ceiling).max(floor));
        }
        let (mut basis, percent, min, max) = node.layout_data().calc_size_inputs[usize::from(!width)]?;
        let calculation = match (sizes.0.prepared_size(), sizes.1.prepared_size()) {
            (Size::CalcSizeAny(_) | Size::CalcSizePercentage(_), Size::CalcSizeAny(value) | Size::CalcSizePercentage(value)) => value,
            (
                Size::CalcSizeAuto(_)
                | Size::CalcSizeStretch(_)
                | Size::CalcSizeMinContent(_)
                | Size::CalcSizeMaxContent(_)
                | Size::CalcSizeFitContent(_),
                Size::CalcSizeAny(value) | Size::CalcSizePercentage(value),
            ) => value,
            (Size::CalcSizeAny(_) | Size::CalcSizePercentage(_), Size::CalcSizeAuto(value) | Size::CalcSizeStretch(value) | Size::CalcSizeMinContent(value) | Size::CalcSizeMaxContent(value) | Size::CalcSizeFitContent(value)) => {
                basis = self.sampled_basis_in_block_flow(node_id, width, percent, sizes.1.prepared_size());
                value
            }
            (Size::CalcSizeFitContent(_), Size::CalcSizeFitContent(value)) if width && basis.is_none() => {
                basis = self.sampled_basis_in_block_flow(node_id, true, percent, sizes.1.prepared_size());
                value
            }
            (Size::CalcSizeAuto(_), Size::CalcSizeAuto(value)) |
            (Size::CalcSizeStretch(_), Size::CalcSizeStretch(value)) |
            (Size::CalcSizeFitContent(_), Size::CalcSizeFitContent(value)) |
            (Size::CalcSizeMinContent(_), Size::CalcSizeMinContent(value)) |
            (Size::CalcSizeMaxContent(_), Size::CalcSizeMaxContent(value)) => value,
            _ => return None,
        };
        let reference = if calculation.0.has_percentage() { basis? } else { 0.0 };
        Some(calculation.0.resolve_size(CSSPixelLength::new(reference), CSSPixelLength::new(percent.unwrap_or_default())).px().min(max.unwrap_or(f32::INFINITY)).max(min))
    }

    /// Nearest non-anonymous layout ancestor (`AnonymousBlock` wrappers around inline-blocks carry
    /// no primary styles and their own height reflects wrapped content rather than the container).
    fn non_anonymous_layout_parent(&self, node: &crate::Node) -> Option<&crate::Node> {
        let mut parent = self.get_node(node.layout_parent.get()?)?;
        while parent.is_anonymous() {
            parent = self.get_node(parent.layout_parent.get()?)?;
        }
        Some(parent)
    }

    fn has_definite_height<'a>(&'a self, mut node: &'a crate::Node) -> bool {
        use style::values::computed::Size;
        while let Some(styles) = node.primary_styles() {
            match styles.get_position().height.prepared_size() {
                Size::LengthPercentage(l) if l.0.to_length().is_some() => return true,
                Size::LengthPercentage(_) => {
                    let Some(parent) = self.non_anonymous_layout_parent(node) else {
                        return false;
                    };
                    node = parent;
                }
                _ => return false,
            }
        }
        false
    }

    fn sampled_basis_in_block_flow(&self, id: NodeId, width: bool, percent: Option<f32>, size: &style::values::computed::Size) -> Option<f32> {
        use style::values::computed::{Margin, MaxSize, Overflow, Size};
        let block = |values: &ComputedValues| {
            let display = values.clone_display();
            display.outside() == DisplayOutside::Block && display.inside() == DisplayInside::Flow
                && values.clone_position() == Position::Static && !values.clone_float().is_floating()
                && values.writing_mode.is_horizontal() && values.effective_zoom.value() == 1.0
                && !values.get_column().is_multicol() && values.get_box().used_containment().is_empty()
                && values.clone_overflow_x() == Overflow::Visible && values.clone_overflow_y() == Overflow::Visible
        };
        let inline_block = |values: &ComputedValues| {
            let display = values.clone_display();
            display.outside() == DisplayOutside::Inline && display.inside() == DisplayInside::FlowRoot
                && values.clone_position() == Position::Static && !values.clone_float().is_floating()
                && values.writing_mode.is_horizontal() && values.effective_zoom.value() == 1.0
                && !values.get_column().is_multicol() && values.get_box().used_containment().is_empty()
                && values.clone_overflow_x() == Overflow::Visible && values.clone_overflow_y() == Overflow::Visible
        };
        let node = self.get_node(id)?;
        let parent = self.non_anonymous_layout_parent(node)?;
        let live = node.primary_styles()?;
        let container = parent.primary_styles()?;
        let position = live.get_position();
        let element = node.element_data()?;
        if (!block(&live) && !(!width && inline_block(&live))) || !block(&container) || crate::layout::replaced::is_replaced(element)
            || matches!(element.name.local.as_ref(), "html" | "body" | "input" | "button" | "textarea" | "select" | "fieldset" | "legend" | "meter" | "progress")
            || !matches!(position.aspect_ratio.ratio, PreferredRatio::None)
        { return None; }
        let fixed = |size: &Size| matches!(size, Size::LengthPercentage(value) if value.0.to_length().is_some());
        let margin = |value: &Margin, reference: f32| match value {
            Margin::LengthPercentage(value) => Some(value.resolve(CSSPixelLength::new(reference)).px()),
            Margin::Auto => Some(0.0),
            _ => None,
        };
        let layout = self.physical_unrounded_layout(id);
        let border_box = position.box_sizing == BoxSizing::BorderBox;
        if (width && matches!(size, Size::Auto | Size::CalcSizeAuto(_))) || matches!(size, Size::Stretch | Size::CalcSizeStretch(_)) {
            let axis_is_definite = if width {
                fixed(&container.get_position().width) && position.min_width.is_auto() && matches!(position.max_width, MaxSize::None)
            } else {
                fixed(&container.get_position().height) && position.min_height.is_auto() && matches!(position.max_height, MaxSize::None)
            };
            if !axis_is_definite { return None; }
            let reference = percent?;
            let margins = live.get_margin();
            let (start, end, inset, margin_reference) = if width {
                (&margins.margin_left, &margins.margin_right, layout.padding.left + layout.padding.right + layout.border.left + layout.border.right, reference)
            } else {
                (&margins.margin_top, &margins.margin_bottom, layout.padding.top + layout.padding.bottom + layout.border.top + layout.border.bottom, self.physical_unrounded_layout(parent.id).content_box_width())
            };
            let content = (reference - margin(start, margin_reference)? - margin(end, margin_reference)? - inset).max(0.0);
            return Some(content + if border_box { inset } else { 0.0 });
        }
        if node.flags.is_inline_root()
            && element
                .inline_layout_data
                .as_ref()
                .is_some_and(|il| !il.text.is_empty() || il.layout.inline_boxes().len() > 0)
        {
            return None;
        }
        let children = node.layout_children.borrow();
        let children = children.as_deref()?;
        let allows_max = |maximum: &MaxSize| matches!(maximum, MaxSize::None) || matches!(size, Size::CalcSizeMaxContent(_)) && matches!(maximum, MaxSize::LengthPercentage(value) if value.0.to_length().is_some());
        if children.is_empty() {
            if width {
                if !position.min_width.is_auto() || !allows_max(&position.max_width) { return None; }
                let inset = layout.padding.left + layout.padding.right + layout.border.left + layout.border.right;
                return Some(if border_box { inset } else { 0.0 });
            }
            if !position.min_height.is_auto() || !allows_max(&position.max_height) { return None; }
            let inset = layout.padding.top + layout.padding.bottom + layout.border.top + layout.border.bottom;
            return Some(if border_box { inset } else { 0.0 });
        }
        let [child_id] = children else { return None };
        let child = self.get_node(*child_id)?;
        let child_style = child.primary_styles()?;
        let child_position = child_style.get_position();
        let margins = child_style.get_margin();
        let zero_margin = |value: &Margin| matches!(value, Margin::LengthPercentage(value) if !value.has_percentage() && value.resolve(CSSPixelLength::new(0.0)).px() == 0.0);
        if !block(&child_style) || child_style.clone_clear() != style::computed_values::clear::T::None { return None; }
        if width {
            let padding = child_style.get_padding();
            if !fixed(&child_position.width) || !position.min_width.is_auto() || !allows_max(&position.max_width)
                || !child_position.min_width.is_auto() || !matches!(child_position.max_width, MaxSize::None)
                || !zero_margin(&margins.margin_left) || !zero_margin(&margins.margin_right)
                || padding.padding_left.0.has_percentage() || padding.padding_right.0.has_percentage()
            { return None; }
            let inset = layout.padding.left + layout.padding.right + layout.border.left + layout.border.right;
            return Some(self.physical_unrounded_layout(*child_id).size.width + if border_box { inset } else { 0.0 });
        }
        if !position.min_height.is_auto() || !allows_max(&position.max_height)
            || !fixed(&child_position.height) || !child_position.min_height.is_auto() || !matches!(child_position.max_height, MaxSize::None)
            || !zero_margin(&margins.margin_top) || !zero_margin(&margins.margin_bottom)
        { return None; }
        let inset = layout.padding.top + layout.padding.bottom + layout.border.top + layout.border.bottom;
        Some(self.physical_unrounded_layout(*child_id).size.height + if border_box { inset } else { 0.0 })
    }

    pub fn rendered_try_style(&self, node_id: NodeId) -> Option<ServoArc<ComputedValues>> {
        let node = self.get_node(node_id)?;
        if !node.flags.is_in_document() || !node.is_out_of_flow() {
            return None;
        }
        let styles = node.primary_styles()?;
        if styles.get_position().position_try_fallbacks.value.0.is_empty() {
            return None;
        }
        self.rendered_position_try_style(node_id, node, &styles)
    }

    /// The style of the `position-try-fallbacks` option the latest layout chose for `node` (`None`: the
    /// box's own declarations are in use).
    /// pyro: the option the latest layout chose, also before a frame commits it (Chrome's getComputedStyle
    /// flushes layout and reports the fallback it used).
    fn rendered_position_try_style(&self, node_id: NodeId, node: &crate::Node, styles: &ComputedValues) -> Option<ServoArc<ComputedValues>> {
        let rendered = if self.anchor_pending_options.contains(&node_id) {
            self.anchor_last_option.get(&node_id).map(|(index, _)| *index)
        } else {
            self.anchor_rendered_options.get(&node_id).copied()
        };
        let index = rendered?;
        let list = &styles.get_position().position_try_fallbacks;
        let item = list.value.0.get(index)?;
        let guard = self.guard.read();
        self.stylist.resolve_position_try(styles, &style::shared_lock::StylesheetGuards::same(&guard), list.scope, node, item)
    }

    fn resolved_style_value_with_style(
        &self,
        node_id: NodeId,
        property_name: &str,
        sampled_style: Option<&ComputedValues>,
    ) -> String {
        let Some(node) = self.get_node(node_id) else {
            return String::new();
        };
        // The computed style of an element that is not in the document is empty
        if !node.flags.is_in_document() {
            return String::new();
        }
        // Elements inside a `display: none` subtree are skipped by the style
        // traversal, so their style has to be computed on demand.
        let undisplayed_styles;
        let stored_styles = node.primary_styles();
        let styles: &ComputedValues = match &stored_styles {
            Some(styles) => styles,
            None => match self.resolve_undisplayed_style(node_id) {
                Some(styles) => {
                    undisplayed_styles = styles;
                    &undisplayed_styles
                }
                None => return String::new(),
            },
        };

        let styles = sampled_style.unwrap_or(styles);
        // pyro: the sizing properties of an out-of-flow box with a rendered `position-try-fallbacks` option are
        // the option's: `flip-start` swaps `width`/`height` and the `min-*`/`max-*` pairs, and an `@position-try`
        // rule may set them (css-anchor-position-1 § try-tactic; WPT try-tactic-base, try-tactic-sizing).
        let option_style = if matches!(property_name, "min-width" | "min-height" | "max-width" | "max-height")
            && !styles.get_position().position_try_fallbacks.value.0.is_empty()
            && node.is_out_of_flow()
        {
            self.rendered_position_try_style(node_id, node, styles)
        } else {
            None
        };
        let styles = option_style.as_deref().unwrap_or(styles);
        let display = styles.clone_display();
        // Non-atomic inline elements are laid out as style spans within their
        // inline root's text layout rather than as boxes of their own, so their
        // layout-dependent properties resolve to computed (not used) values.
        let is_non_atomic_inline = display.outside() == DisplayOutside::Inline
            && display.inside() == DisplayInside::Flow
            && !node.flags.is_inline_root()
            && node.element_data().is_none_or(|data| {
                let tag = &data.name.local;
                !(is_replaced_element(tag)
                    || *tag == local_name!("input")
                    || *tag == local_name!("textarea")
                    || *tag == local_name!("button"))
            });
        let generates_box = node.flags.is_in_document()
            && !display.is_none()
            && !display.is_contents()
            && stored_styles.is_some();
        let has_layout_box = generates_box && !is_non_atomic_inline;

        let Ok(property_id) = PropertyId::parse_enabled_for_all_content(property_name) else {
            return String::new();
        };
        // Logical longhands resolve as the physical longhand they map to
        let property_name = match property_id.as_shorthand() {
            Err(PropertyDeclarationId::Longhand(longhand)) => {
                longhand.to_physical(styles.writing_mode).name()
            }
            _ => property_name,
        };

        // Used lengths are serialized unzoomed, like computed lengths
        let zoom = styles.effective_zoom.value();
        let format_used_px = |px: f32| format_px(px / zoom);

        // Layout-dependent "used value" special cases
        if has_layout_box && matches!(property_name, "min-width" | "min-height" | "max-width" | "max-height") {
                use style::values::computed::length::{MaxSize, Size};
                let horizontal = property_name.ends_with("width");
                let container = node.containing_block().and_then(|id| self.get_node(id)).filter(|_| node.is_out_of_flow());
                let pos = styles.get_position();
                macro_rules! resolved_size {
                    ($kind:ident,$value:expr,$initial:expr) => {{
                        let mut value = $value;
                        for _ in 0..64 {
                            match value {
                                $kind::AnchorSizeFunction(func) => {
                                    if let Some(size) = container.and_then(|cb|self.anchor_dimension(func,node,cb,horizontal,styles)) { return format_used_px(size); }
                                    let Some(fallback) = func.fallback.as_ref() else {return $initial.into()};
                                    value = fallback;
                                }
                                $kind::AnchorContainingCalcFunction(lp) => return container.and_then(|cb| self.anchor_calc_size(&lp.0,node,cb,horizontal,styles)).map_or_else(||$initial.into(),|v|v.to_css_string()),
                                _ => return value.to_css_string(),
                            }
                        }
                        return $initial.into();
                    }}
                }
                if property_name.starts_with("min") {
                    let val = if horizontal {&pos.min_width} else {&pos.min_height};
                    if matches!(val, Size::AnchorSizeFunction(_) | Size::AnchorContainingCalcFunction(_)) {resolved_size!(Size,val,"0px");}
                } else {
                    let val = if horizontal {&pos.max_width} else {&pos.max_height};
                    if matches!(val, MaxSize::AnchorSizeFunction(_) | MaxSize::AnchorContainingCalcFunction(_)) {resolved_size!(MaxSize,val,"none");}
                }
        }
        match property_name {
            // Shorthands of longhands that resolve to used values
            "margin" | "margin-block" | "margin-inline" | "padding" | "padding-block"
            | "padding-inline" | "inset" | "inset-block" | "inset-inline"
                if has_layout_box =>
            {
                if let Ok(shorthand) = property_id.as_shorthand() {
                    let sides: Vec<String> = shorthand
                        .longhands()
                        .map(|longhand| self.resolved_style_value(node_id, longhand.name()))
                        .collect();
                    return serialize_sides(&sides);
                }
            }
            "grid-template-columns" | "grid-template-rows"
                if matches!(display.inside(), DisplayInside::Grid | DisplayInside::GridLanes) =>
            {
                let resolve_grid_axis = if display.inside() == DisplayInside::Grid {
                    true
                } else {
                    let pos_styles = styles.get_position();
                    let is_rows = if pos_styles.grid_lanes_direction.contains(GridLanesDirection::ROW) {
                        true
                    } else if pos_styles.grid_lanes_direction.contains(GridLanesDirection::COLUMN) {
                        false
                    } else {
                        matches!(pos_styles.grid_template_columns, GridTemplateComponent::None)
                            && !matches!(pos_styles.grid_template_rows, GridTemplateComponent::None)
                    };
                    (property_name == "grid-template-rows") == is_rows
                };
                if resolve_grid_axis
                    && let Some(info) = node.element_data().and_then(|data| match data.detailed_layout_info() {
                        taffy::DetailedLayoutInfo::Grid(info) => Some(info),
                        _ => None,
                    })
                {
                    let pos_styles = styles.get_position();
                    return if property_name == "grid-template-columns" {
                        if matches!(pos_styles.grid_template_columns, GridTemplateComponent::Subgrid(_))
                            && !info.columns.subgrid
                        {
                            "none".into()
                        } else {
                            info.grid_template_columns(zoom)
                        }
                    } else if matches!(pos_styles.grid_template_rows, GridTemplateComponent::Subgrid(_))
                        && !info.rows.subgrid
                    {
                        "none".into()
                    } else {
                        info.grid_template_rows(zoom)
                    };
                }
            }
            // Browsers serialize the `grid-template` shorthand from the computed
            // track lists, except that a `none` track list on a grid container
            // is replaced by the used (implicit) track sizes.
            "grid-template" if display.inside() == DisplayInside::Grid => {
                let pos_styles = styles.get_position();
                let rows_are_none =
                    matches!(pos_styles.grid_template_rows, GridTemplateComponent::None);
                let columns_are_none = matches!(
                    pos_styles.grid_template_columns,
                    GridTemplateComponent::None
                );
                let info = node
                    .element_data()
                    .and_then(|data| match data.detailed_layout_info() {
                        taffy::DetailedLayoutInfo::Grid(info) => Some(info),
                        _ => None,
                    });
                if let Some(info) = info
                    && (rows_are_none || columns_are_none)
                    && matches!(pos_styles.grid_template_areas, GridTemplateAreas::None)
                {
                    let rows = if rows_are_none {
                        info.grid_template_rows(zoom)
                    } else {
                        pos_styles.grid_template_rows.to_css_string()
                    };
                    let columns = if columns_are_none {
                        info.grid_template_columns(zoom)
                    } else {
                        pos_styles.grid_template_columns.to_css_string()
                    };
                    return format!("{rows} / {columns}");
                }
            }
            "width" | "height" if has_layout_box => {
                // Used value: the layout size interpreted according to `box-sizing`
                // (border-box size for `border-box`, content-box size for `content-box`)
                let layout = self.physical_unrounded_layout(node_id);
                let border_box = styles.get_position().box_sizing == BoxSizing::BorderBox;
                let size = if property_name == "width" {
                    if border_box {
                        layout.size.width
                    } else {
                        layout.size.width
                            - layout.border.left
                            - layout.border.right
                            - layout.padding.left
                            - layout.padding.right
                    }
                } else if border_box {
                    layout.size.height
                } else {
                    layout.size.height
                        - layout.border.top
                        - layout.border.bottom
                        - layout.padding.top
                        - layout.padding.bottom
                };
                return format_used_px(size.max(0.0));
            }
            "margin-top" | "margin-right" | "margin-bottom" | "margin-left" if has_layout_box => {
                // Used value: the margin resolved by layout (percentages and
                // `auto` margins resolved to lengths)
                let layout = node.final_layout();
                // An `auto` margin of an anchor-positioned box (position-area, anchor-center, valid
                // anchor) behaves as 0 on that axis.
                let margins = styles.get_margin();
                let specified = match property_name {
                    "margin-top" => &margins.margin_top,
                    "margin-right" => &margins.margin_right,
                    "margin-bottom" => &margins.margin_bottom,
                    _ => &margins.margin_left,
                };
                if matches!(specified, style::values::computed::length::Margin::Auto)
                    && node.is_out_of_flow()
                    && self.anchor_zeroes_auto(node, matches!(property_name, "margin-left" | "margin-right"))
                {
                    return format_px(0.0);
                }
                // CSS Box 4 § 2: `margin-trim` discards margins for layout, not for the resolved
                // value of `margin-*`. Resolve non-auto percentage margins against the containing
                // block's inline content size when an ancestor trims margins.
                if let style::values::computed::length::Margin::LengthPercentage(lp) = specified {
                    if let Some(cb_id) = node.containing_block()
                        && let Some(cb) = self.get_node(cb_id)
                        && (sampled_style.is_some()
                            || cb.primary_styles().is_some_and(|s| !s.get_margin().margin_trim.is_empty()))
                    {
                        let pl = cb.final_layout();
                        let vertical = cb.primary_styles().is_some_and(|s| s.writing_mode.is_vertical());
                        let cb_inline = if vertical {
                            (pl.size.height - pl.border.top - pl.border.bottom - pl.padding.top - pl.padding.bottom).max(0.0)
                        } else {
                            (pl.size.width - pl.border.left - pl.border.right - pl.padding.left - pl.padding.right).max(0.0)
                        };
                        return format_used_px(lp.resolve(CSSPixelLength::new(cb_inline)).px());
                    }
                }
                let margin = match property_name {
                    "margin-top" => layout.margin.top,
                    "margin-right" => layout.margin.right,
                    "margin-bottom" => layout.margin.bottom,
                    "margin-left" => layout.margin.left,
                    _ => unreachable!(),
                };
                return format_used_px(margin);
            }
            "padding-top" | "padding-right" | "padding-bottom" | "padding-left"
                if has_layout_box =>
            {
                // Used value: the padding resolved by layout (percentages
                // resolved to lengths)
                let layout = self.physical_unrounded_geometry(node_id).1;
                let padding = match property_name {
                    "padding-top" => layout.padding.top,
                    "padding-right" => layout.padding.right,
                    "padding-bottom" => layout.padding.bottom,
                    "padding-left" => layout.padding.left,
                    _ => unreachable!(),
                };
                return format_used_px(padding);
            }
            "transform-origin" | "perspective-origin" if has_layout_box => {
                // Used value: percentages resolved against the border box
                let layout = self.physical_unrounded_geometry(node_id).1;
                let resolve = |value: &LengthPercentage, basis: f32| {
                    format_used_px(value.resolve(CSSPixelLength::new(basis)).px())
                };
                let box_styles = styles.get_box();
                return if property_name == "transform-origin" {
                    let origin = &box_styles.transform_origin;
                    let x = resolve(&origin.horizontal, layout.size.width);
                    let y = resolve(&origin.vertical, layout.size.height);
                    if origin.depth.px() == 0.0 {
                        format!("{x} {y}")
                    } else {
                        format!("{x} {y} {}", format_used_px(origin.depth.px()))
                    }
                } else {
                    let origin = &box_styles.perspective_origin;
                    let x = resolve(&origin.horizontal, layout.size.width);
                    let y = resolve(&origin.vertical, layout.size.height);
                    format!("{x} {y}")
                };
            }
            "top" | "right" | "bottom" | "left" if has_layout_box => {
                let position = styles.clone_position();
                let parent_layout = node
                    .containing_block()
                    .and_then(|id| self.get_node(id))
                    .map(|parent| *parent.final_layout());

                match position {
                    // Used value: the relative offset. An `auto` side resolves
                    // to the negation of the opposite side. When both sides
                    // are set the axis is overconstrained and each side
                    // resolves to its computed value instead.
                    Position::Relative => {
                        let (cb_width, cb_height) = parent_layout
                            .map(|pl| {
                                (
                                    pl.size.width
                                        - pl.border.left
                                        - pl.border.right
                                        - pl.padding.left
                                        - pl.padding.right,
                                    pl.size.height
                                        - pl.border.top
                                        - pl.border.bottom
                                        - pl.padding.top
                                        - pl.padding.bottom,
                                )
                            })
                            .unwrap_or((0.0, 0.0));
                        let pos_styles = styles.get_position();
                        let is_vertical = matches!(property_name, "top" | "bottom");
                        let basis = if is_vertical { cb_height } else { cb_width };
                        let (start, end) = if is_vertical {
                            (
                                resolve_inset(&pos_styles.top, basis),
                                resolve_inset(&pos_styles.bottom, basis),
                            )
                        } else {
                            (
                                resolve_inset(&pos_styles.left, basis),
                                resolve_inset(&pos_styles.right, basis),
                            )
                        };
                        let is_start = matches!(property_name, "top" | "left");
                        let used = match (start, end) {
                            (Some(start), Some(end)) => {
                                if is_start {
                                    start
                                } else {
                                    end
                                }
                            }
                            (Some(start), None) => {
                                if is_start {
                                    start
                                } else {
                                    -start
                                }
                            }
                            (None, Some(end)) => {
                                if is_start {
                                    -end
                                } else {
                                    end
                                }
                            }
                            (None, None) => 0.0,
                        };
                        return format_used_px(used);
                    }
                    // A specified (non-`auto`) inset resolves as-is (with
                    // percentages resolved against the containing block), even
                    // when overconstrained. An `auto` inset resolves to the
                    // used distance between the box's margin edge and the
                    // corresponding edge of the containing block's padding box.
                    Position::Absolute | Position::Fixed => {
                        let cb_node = node.containing_block().and_then(|id| self.get_node(id));
                        if let Some((cb_node, pl)) = cb_node.zip(parent_layout) {
                            let mut area_left = 0.0;
                            let mut area_top = 0.0;
                            let mut area_right = pl.size.width - pl.border.left - pl.border.right;
                            let mut area_bottom = pl.size.height - pl.border.top - pl.border.bottom;
                            if node.layout_parent.get() == Some(cb_node.id)
                                && let Some(el_data) = cb_node.element_data()
                                && let taffy::DetailedLayoutInfo::Grid(grid_info) = el_data.detailed_layout_info()
                            {
                                use stylo_taffy::WritingModeExt as _;
                                use taffy::GridItemStyle as _;
                                let child_style = node.layout_style();
                                let wm = cb_node.writing_mode();
                                let logical_border = wm.logical_rect(pl.border);
                                let logical_size = wm.logical_size(pl.size);
                                let area_rect = taffy::Rect {
                                    left: logical_border.left,
                                    right: logical_size.width - logical_border.right,
                                    top: logical_border.top,
                                    bottom: logical_size.height - logical_border.bottom,
                                };
                                let grid_area = grid_info.resolve_absolute_grid_area(
                                    child_style.grid_row(),
                                    child_style.grid_column(),
                                    wm.direction(),
                                    area_rect,
                                );
                                let (phys_left, phys_right, phys_top, phys_bottom) = if wm.swaps_axes() {
                                    let (x0, x1) = if wm.block_left_is_end() {
                                        (pl.size.width - grid_area.bottom, pl.size.width - grid_area.top)
                                    } else {
                                        (grid_area.top, grid_area.bottom)
                                    };
                                    (x0, x1, grid_area.left, grid_area.right)
                                } else {
                                    (grid_area.left, grid_area.right, grid_area.top, grid_area.bottom)
                                };
                                area_left = phys_left - pl.border.left;
                                area_top = phys_top - pl.border.top;
                                area_right = phys_right - pl.border.left;
                                area_bottom = phys_bottom - pl.border.top;
                            }
                            let cb_width = area_right - area_left;
                            let cb_height = area_bottom - area_top;

                            // The rendered `position-try-fallbacks` option replaces the box's own
                            // declarations (css-anchor-position-1 § 5: getComputedStyle reports the
                            // fallback style in use).
                            let try_style = self.rendered_position_try_style(node_id, node, styles);
                            let pos_styles = try_style.as_deref().unwrap_or(styles).get_position();
                            let (inset, basis) = match property_name {
                                "top" => (&pos_styles.top, cb_height),
                                "bottom" => (&pos_styles.bottom, cb_height),
                                "left" => (&pos_styles.left, cb_width),
                                "right" => (&pos_styles.right, cb_width),
                                _ => unreachable!(),
                            };
                            if let Some(value) = resolve_inset(inset, basis) {
                                return format_used_px(value);
                            }
                            // `auto` with position-area / anchor-center and a valid anchor: 0.
                            if matches!(inset, GenericInset::Auto)
                                && self.anchor_zeroes_auto(node, matches!(property_name, "left" | "right"))
                            {
                                return format_px(0.0);
                            }

                            let layout = node.final_layout();
                            let margin_box_top =
                                layout.location.y - layout.margin.top - pl.border.top;
                            let margin_box_left =
                                layout.location.x - layout.margin.left - pl.border.left;
                            let margin_box_width =
                                layout.margin.left + layout.size.width + layout.margin.right;
                            let margin_box_height =
                                layout.margin.top + layout.size.height + layout.margin.bottom;
                            // An `anchor()` inset of a box with a position-area measures from the
                            // area's edges, not the containing block's.
                            let [area_left, area_top, area_right, area_bottom] = self
                                .anchor_area_rect(node)
                                .filter(|_| !matches!(inset, GenericInset::Auto))
                                .unwrap_or([area_left, area_top, area_right, area_bottom]);
                            let used = match property_name {
                                "top" => margin_box_top - area_top,
                                "bottom" => area_bottom - margin_box_top - margin_box_height,
                                "left" => margin_box_left - area_left,
                                "right" => area_right - margin_box_left - margin_box_width,
                                _ => unreachable!(),
                            };
                            return format_used_px(used);
                        }
                    }
                    // `static` and `sticky` boxes resolve to the computed value
                    _ => {}
                }
            }
            // `min-width: auto` / `min-height: auto` resolve to `auto` only for
            // boxes with a preferred aspect ratio and for flex and grid items;
            // otherwise (including when no box is generated) they resolve to `0px`
            "min-width" | "min-height" => {
                let pos_styles = styles.get_position();
                let is_auto = if property_name == "min-width" {
                    pos_styles.min_width.is_auto()
                } else {
                    pos_styles.min_height.is_auto()
                };
                let has_aspect_ratio =
                    !matches!(pos_styles.aspect_ratio.ratio, PreferredRatio::None);
                let preserves_auto =
                    generates_box && (has_aspect_ratio || self.is_flex_or_grid_item(node_id));
                if is_auto && !preserves_auto {
                    return format_px(0.0);
                }
            }
            // HTML § 15.5.1 (The input element as a text entry widget): the used
            // value of `line-height` on a text-entry `<input>` is no smaller than
            // `normal`.
            "line-height"
                if *styles.get_box().get_appearance() != style::values::computed::Appearance::Base
                    && node.element_data().is_some_and(|e| {
                    *e.name.local == local_name!("input")
                        && !e.attr(local_name!("type")).is_some_and(|ty| {
                            matches!(
                                ty.to_ascii_lowercase().as_str(),
                                "hidden"
                                    | "checkbox"
                                    | "radio"
                                    | "range"
                                    | "button"
                                    | "submit"
                                    | "reset"
                                    | "image"
                                    | "color"
                                    | "file"
                                    | "date"
                                    | "datetime-local"
                                    | "month"
                                    | "week"
                                    | "time"
                                    | "number"
                            )
                        })
                }) =>
            {
                use style::values::generics::font::GenericLineHeight;
                let font = styles.get_font();
                let used_px = match font.line_height {
                    GenericLineHeight::Length(l) => l.0.px(),
                    GenericLineHeight::Number(n) => n.0 * font.font_size.computed_size().px(),
                    GenericLineHeight::Normal => return "normal".into(),
                    #[allow(unreachable_patterns)]
                    _ => return "normal".into(),
                };
                let mut normal_font = font.clone();
                normal_font.line_height = GenericLineHeight::Normal;
                let normal_px = self
                    .stylist
                    .device()
                    .calc_line_height(&normal_font, styles.writing_mode, None)
                    .0
                    .px();
                return format_used_px(used_px.max(normal_px));
            }
            // pyro: an element that generates no box at all (`display: none`, or inside such a subtree, or not in
            // the document) resolves to `none`, as Chrome (measured: `display:none; transform: translate(10px, 5px)`
            // reads "none"; it has no LayoutObject); WPT transform-2d-getComputedStyle-001 accepts that or the matrix.
            "transform" if !generates_box => return "none".to_string(),
            "transform" => {
                let transform = &styles.get_box().transform;
                if !transform.0.is_empty() {
                    // Used value: the transform list resolved to a matrix, with
                    // percentages resolved against the border box (an empty one for a
                    // non-replaced inline, which has no box of its own; Chrome reports a matrix there too)
                    let (width, height) = if has_layout_box {
                        let size = node.final_layout().size;
                        (size.width, size.height)
                    } else {
                        (0.0, 0.0)
                    };
                    let reference_box = euclid::Rect::new(
                        euclid::Point2D::new(CSSPixelLength::new(0.0), CSSPixelLength::new(0.0)),
                        euclid::Size2D::new(
                            CSSPixelLength::new(width / zoom),
                            CSSPixelLength::new(height / zoom),
                        ),
                    );
                    use resolved::ToResolvedValue;
                    let longhand = style::properties::LonghandId::Transform;
                    let transform = transform.clone().to_resolved_value(&resolved::Context {
                        style: styles,
                        for_property: PropertyId::NonCustom(longhand.into()),
                        current_longhand: Some(longhand),
                    });
                    if let Ok((matrix, _)) =
                        transform.to_transform_3d_matrix_f64(Some(&reference_box))
                    {
                        return format_matrix(&matrix);
                    }
                }
            }
            _ => {}
        }

        // General case: serialize the stylo computed value
        let css = match property_id.as_shorthand() {
            // Serialize shorthands from the resolved values of their longhands
            Ok(shorthand) => serialize_resolved_shorthand(styles, shorthand),
            Err(declaration_id) => styles.computed_value_to_string(declaration_id),
        };
        canonicalize_computed_alignment(property_name, css)
    }

    /// Whether the node's box is a flex or grid item, i.e. its nearest ancestor
    /// that generates a box (skipping `display: contents` ancestors) is a flex
    /// or grid container.
    fn is_flex_or_grid_item(&self, node_id: NodeId) -> bool {
        let mut parent_id = self.get_node(node_id).and_then(|node| node.parent);
        while let Some(parent) = parent_id.and_then(|id| self.get_node(id)) {
            let Some(parent_styles) = parent.primary_styles() else {
                return false;
            };
            let display = parent_styles.clone_display();
            if display.is_contents() {
                parent_id = parent.parent;
                continue;
            }
            return matches!(display.inside(), DisplayInside::Flex | DisplayInside::Grid | DisplayInside::GridLanes);
        }
        false
    }
}

/// Serialize the values of a two-sided (start, end) or four-sided (top, right,
/// bottom, left) shorthand, omitting sides that repeat the opposite side.
fn serialize_sides(sides: &[String]) -> String {
    let len = match sides {
        [start, end] if start == end => 1,
        [top, right, bottom, left] if right == left => {
            if top != bottom {
                3
            } else if top != right {
                2
            } else {
                1
            }
        }
        _ => sides.len(),
    };
    sides[..len].join(" ")
}

/// Serialize the resolved value of a shorthand property by resolving each of
/// its longhands and re-serializing them as the shorthand (as
/// `getComputedStyle()` does for shorthands). Returns an empty string if the
/// longhand values cannot be represented as the shorthand.
fn serialize_resolved_shorthand(styles: &ComputedValues, shorthand: ShorthandId) -> String {
    // `all` cannot be serialized from longhands
    if shorthand == ShorthandId::All {
        return String::new();
    }

    let declarations: Vec<PropertyDeclaration> = shorthand
        .longhands()
        .map(|longhand| {
            let mut context = resolved::Context {
                style: styles,
                for_property: PropertyId::NonCustom(longhand.into()),
                current_longhand: Some(longhand),
            };
            styles.computed_or_resolved_declaration(longhand, Some(&mut context))
        })
        .collect();
    let declaration_refs: Vec<&PropertyDeclaration> = declarations.iter().collect();

    let mut css = CssStringWriter::new();
    let _ = shorthand.longhands_to_css(&declaration_refs, &mut css);
    css
}

/// Canonicalize the computed value of an alignment property the way css-align-3
/// now requires: `flex-start`/`flex-end` compute to `flow-start`/`flow-end`
/// (e.g. `align-self: flex-start` resolves to `flow-start`, `safe flex-end` to
/// `safe flow-end`). Stylo does not yet do this, so patch the serialized value
/// here until it does (see https://github.com/servo/stylo).
fn canonicalize_computed_alignment(property_name: &str, value: String) -> String {
    const ALIGNMENT_PROPERTIES: [&str; 9] = [
        "align-content",
        "align-items",
        "align-self",
        "justify-content",
        "justify-items",
        "justify-self",
        "place-content",
        "place-items",
        "place-self",
    ];
    if !ALIGNMENT_PROPERTIES.contains(&property_name) || !value.contains("flex-") {
        return value;
    }
    value
        .replace("flex-start", "flow-start")
        .replace("flex-end", "flow-end")
}
