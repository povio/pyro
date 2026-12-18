//! Animated values handed to the layout engine at one moment: per element,
//! the keyframe effects in effect and how far along each one is. The page
//! keeps the timing of CSS animations, CSS transitions and Web Animations
//! (pyro-webapi) and samples it into an [`AnimationFrame`]; the layout
//! engine resolves the keyframes against each element's style and cascades
//! the interpolated values (blitz-dom's `animation` module). Plain data, so
//! the render thread can take a frame with a snapshot.

use std::rc::Rc;
use std::sync::Arc;

/// Offset, declared timing, composition, property values (name, computed, underlying) and, for a
/// keyframe at a timeline range offset (`entry 25%`), its range name and percentage (the offset is
/// then NaN).
pub type CssKeyframeStep = (f64, Option<String>, Option<String>, Vec<(String, String, String)>, Option<(String, f64)>);

/// How a keyframe's value combines with the value underneath it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Composite {
    #[default]
    Replace,
    Add,
    Accumulate,
}

impl Composite {
    /// `replace`, `add` or `accumulate`; `None` for anything else (`auto`).
    pub fn parse(text: &str) -> Option<Composite> {
        match text {
            "replace" => Some(Composite::Replace),
            "add" => Some(Composite::Add),
            "accumulate" => Some(Composite::Accumulate),
            _ => None,
        }
    }
}

/// Where an effect's keyframes come from.
#[derive(Clone, Debug, PartialEq)]
pub enum Keyframes {
    /// The `@keyframes` rule `name` that applies to the element (a CSS
    /// animation), with the animation's `animation-timing-function` (each
    /// keyframe's unless it declares one; `None`: `ease`) and
    /// `animation-composition`.
    Css { name: Arc<str>, easing: Option<Arc<str>>, composite: Composite },
    /// Keyframes written as CSS text (Web Animations, CSS transitions).
    Text(Arc<TextKeyframes>),
}

/// Keyframes as CSS text, in offset order.
#[derive(Debug, Default, PartialEq)]
pub struct TextKeyframes {
    pub frames: Vec<TextKeyframe>,
}

#[derive(Debug, PartialEq)]
pub struct TextKeyframe {
    /// The computed keyframe offset, 0 to 1.
    pub offset: f64,
    /// `None`: `linear`.
    pub easing: Option<String>,
    /// `None`: the effect's composite operation.
    pub composite: Option<Composite>,
    /// Declarations, as in a `style` attribute.
    pub declarations: String,
    /// Whether this keyframe's custom property value is `attr()`-tainted.
    pub attr_tainted: bool,
}

/// One keyframe effect in effect.
#[derive(Clone, Debug, PartialEq)]
pub struct Effect {
    pub keyframes: Keyframes,
    /// The iteration progress: the directed progress, before the effect's
    /// easing.
    pub progress: f64,
    /// The before flag the effect's easing takes (step functions).
    pub before: bool,
    /// The effect's easing (`None`: `linear`).
    pub easing: Option<Arc<str>>,
    pub composite: Composite,
    /// The current iteration when the effect's iteration composite operation is `accumulate`
    /// (Web Animations 2), else 0: the value at offset 1 is accumulated this many times onto the
    /// interpolated value.
    pub iteration_accumulate: u64,
    /// A CSS animation driven by a scroll or view progress timeline: the layout engine takes its
    /// progress from the scroll position (`progress` is unused).
    pub timeline: Option<TimelineDriven>,
}

/// A scroll-driven CSS animation's index in its target's `animation-*` lists and its timing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimelineDriven {
    pub index: usize,
    pub iterations: f64,
    /// 0 `normal`, 1 `reverse`, 2 `alternate`, 3 `alternate-reverse`.
    pub direction: u8,
    /// 0 `none`, 1 `forwards`, 2 `backwards`, 3 `both`.
    pub fill: u8,
    /// `animation-delay` (ms) and `animation-duration` (ms; `None`: `auto`): on a progress-based
    /// timeline they are shares of the whole (Web Animations 2, "converting time values").
    pub delay_ms: f64,
    pub duration_ms: Option<f64>,
    /// 0 the element, 1 its `::before`, 2 its `::after`.
    pub pseudo: u8,
}

/// One element's effects, each list in composite order: `transitions` at the
/// cascade's transitions level, `animations` (CSS animations, then script
/// animations) at its animations level.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ElementAnimations {
    /// The element's render key ([`crate::snapshot::render_key`]).
    pub key: u64,
    pub transitions: Vec<Effect>,
    pub animations: Vec<Effect>,
    /// CSS and script animations that are current but not in effect (in their delay, without a
    /// backwards fill): they give no values, but the properties they animate act as if
    /// `will-change` named them (Web Animations 1, "side effects of animation"), so one that
    /// makes a stacking context makes the element one meanwhile.
    pub current: Vec<Effect>,
    /// Script animations in effect on the element's `::marker` (`pseudoElement: '::marker'`), in
    /// composite order: their values go into the marker's style.
    pub marker: Vec<Effect>,
    /// Script animations in effect on a top-layer element's `::backdrop`: their values go into
    /// the backdrop's style.
    pub backdrop: Vec<Effect>,
    /// Script animations in effect on the element's `::first-letter`.
    pub first_letter: Vec<Effect>,
    /// Script animations in effect on the element's `::first-line`.
    pub first_line: Vec<Effect>,
    /// Script animations in effect on an `<option>`'s `::checkmark`.
    pub checkmark: Vec<Effect>,
    /// Script animations in effect on a `<select>`'s `::picker-icon`.
    pub picker_icon: Vec<Effect>,
    /// Effects on the element's `::before` (`[0]`) and `::after` (`[1]`): their values go into
    /// the pseudo-element's style.
    pub pseudos: [PseudoAnimations; 2],
    /// Effects on a `<select>`'s `::picker(select)` popover pseudo-element.
    pub picker: PseudoAnimations,
}

/// The effects on one of an element's `::before`/`::after`, each list in composite order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PseudoAnimations {
    pub transitions: Vec<Effect>,
    pub animations: Vec<Effect>,
}

/// The document's animated elements at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AnimationFrame {
    pub elements: Vec<ElementAnimations>,
}

/// What the layout engine samples into its cascade at each sync (set by the
/// page, [`crate::style::StyleEngine::set_animation_source`]).
pub trait AnimationSource {
    /// Changes whenever [`AnimationSource::frame`] would answer differently:
    /// the effects in effect and their state, and, while an effect's value
    /// moves with time, the clock (one value per frame).
    fn stamp(&self) -> u64;
    /// [`AnimationSource::stamp`] for layout and geometry queries: moves with
    /// the clock only while an effect animates a property that can change
    /// layout, bounding-box geometry, or hit-testing (not paint-only
    /// animations like `opacity` or colors such as `animate-pulse`).
    fn layout_stamp(&self) -> u64 {
        self.stamp()
    }
    /// The effects in effect now, for layout queries and computed styles.
    fn frame(&self) -> AnimationFrame;
    /// The value a running CSS transition of `longhand` gives `el` now, serialized
    /// ([`transition_value`]); `None` when none runs. `getComputedStyle` reports it: the layout
    /// engine samples no transitions.
    fn transition_value(&self, _el: crate::NodeId, _longhand: &str) -> Option<TransitionValue> {
        None
    }
    /// [`AnimationSource::transition_value`] of `el`'s `::before`/`::after`.
    fn pseudo_transition_value(
        &self,
        _el: crate::NodeId,
        _pseudo: crate::style::PseudoElement,
        _longhand: &str,
    ) -> Option<TransitionValue> {
        None
    }
}

pub type SharedAnimationSource = Rc<dyn AnimationSource>;

/// What a CSS transition gives `getComputedStyle` now ([`transition_value`]).
#[derive(Clone, Debug)]
pub enum TransitionValue {
    /// The serialized value (`display`, whose computed value the caller does not read from a style).
    Text(String),
    /// A serialized custom property value that is `attr()`-tainted.
    TaintedText(String),
    /// The after-change style with the transitioning longhand set to its value now, for the caller
    /// to serialize as it serializes any computed style.
    Style(crate::timing::StyleSnapshot),
}

/// Absolute inset transition endpoints are already computed layout lengths. CSS
/// keyframes instead interpolate their specified expressions before range limiting.
fn bounded_transition_inset(
    property: style::properties::PropertyDeclarationId,
    style: &style::properties::ComputedValues,
) -> Option<style::properties::animated_properties::AnimationValue> {
    use style::properties::{LonghandId as L, PropertyDeclarationId::Longhand};
    use style::properties::animated_properties::AnimationValue;
    use style::values::computed::{CSSPixelLength, LengthPercentage};
    use style::values::generics::position::GenericInset;

    let pos = style.get_position();
    let inset = match property {
        Longhand(L::Left) => &pos.left,
        Longhand(L::Right) => &pos.right,
        Longhand(L::Top) => &pos.top,
        Longhand(L::Bottom) => &pos.bottom,
        _ => return None,
    };
    let GenericInset::LengthPercentage(lp) = inset else { return None };
    let px = lp.to_length()?.px();
    let bounded = crate::layout::bounded_layout_px(px);
    if px == bounded {
        return None;
    }
    let inset = GenericInset::LengthPercentage(LengthPercentage::new_length(CSSPixelLength::new(bounded)));
    Some(match property {
        Longhand(L::Left) => AnimationValue::Left(inset),
        Longhand(L::Right) => AnimationValue::Right(inset),
        Longhand(L::Top) => AnimationValue::Top(inset),
        Longhand(L::Bottom) => AnimationValue::Bottom(inset),
        _ => unreachable!(),
    })
}

/// Whether `style`'s value in anchor slot `slot` (`left`, `right`, `top`, `bottom`, `width`,
/// `height`, `min-width`, `min-height`, `max-width`, `max-height`) has an `anchor()` or
/// `anchor-size()`, which layout resolves ([`crate::style::StyleEngine::anchor_used`]).
pub fn anchor_slot_queries(style: &style::properties::ComputedValues, slot: usize) -> bool {
    use style::values::computed::length::{MaxSize, Size};
    use style::values::computed::position::Inset;
    let pos = style.get_position();
    let inset = |v: &Inset| matches!(v, Inset::AnchorFunction(_) | Inset::AnchorSizeFunction(_) | Inset::AnchorContainingCalcFunction(_));
    let size = |v: &Size| matches!(v, Size::AnchorSizeFunction(_) | Size::AnchorContainingCalcFunction(_));
    let max = |v: &MaxSize| matches!(v, MaxSize::AnchorSizeFunction(_) | MaxSize::AnchorContainingCalcFunction(_));
    match slot {
        0 => inset(&pos.left),
        1 => inset(&pos.right),
        2 => inset(&pos.top),
        3 => inset(&pos.bottom),
        4 => size(&pos.width),
        5 => size(&pos.height),
        6 => size(&pos.min_width),
        7 => size(&pos.min_height),
        8 => max(&pos.max_width),
        9 => max(&pos.max_height),
        _ => false,
    }
}

/// `style` with the `anchor()`/`anchor-size()` values of the anchor slots `slots` picks
/// ([`anchor_slot_queries`]) replaced by their used px `px`: the computed values a CSS transition
/// runs between, as Chrome computes `anchor()` to px before it transitions (WPT css-anchor-position
/// `anchor-transition-*`). `None`: nothing to replace.
pub fn with_anchor_px(
    style: &crate::timing::StyleSnapshot,
    px: &[Option<f32>; 10],
    slots: impl Fn(usize) -> bool,
) -> Option<crate::timing::StyleSnapshot> {
    use style::properties::animated_properties::AnimationValue;
    use style::values::computed::length::{MaxSize, Size};
    use style::values::computed::position::Inset;
    use style::values::computed::{CSSPixelLength, LengthPercentage};
    use style::values::generics::NonNegative;
    let mut out: Option<style::properties::ComputedValues> = None;
    for (slot, px) in px.iter().enumerate() {
        let Some(px) = *px else { continue };
        if !slots(slot) || !anchor_slot_queries(style, slot) {
            continue;
        }
        let lp = LengthPercentage::new_length(CSSPixelLength::new(px));
        let value = match slot {
            0 => AnimationValue::Left(Inset::LengthPercentage(lp)),
            1 => AnimationValue::Right(Inset::LengthPercentage(lp)),
            2 => AnimationValue::Top(Inset::LengthPercentage(lp)),
            3 => AnimationValue::Bottom(Inset::LengthPercentage(lp)),
            4 => AnimationValue::Width(Size::LengthPercentage(NonNegative(lp))),
            5 => AnimationValue::Height(Size::LengthPercentage(NonNegative(lp))),
            6 => AnimationValue::MinWidth(Size::LengthPercentage(NonNegative(lp))),
            7 => AnimationValue::MinHeight(Size::LengthPercentage(NonNegative(lp))),
            8 => AnimationValue::MaxWidth(MaxSize::LengthPercentage(NonNegative(lp))),
            9 => AnimationValue::MaxHeight(MaxSize::LengthPercentage(NonNegative(lp))),
            _ => continue,
        };
        value.set_longhand_in_style(out.get_or_insert_with(|| (**style).clone()));
    }
    out.map(style::servo_arc::Arc::new)
}

pub(crate) fn transition_endpoint_value(
    physical: style::properties::PropertyDeclarationId,
    style: &style::properties::ComputedValues,
) -> Option<style::properties::animated_properties::AnimationValue> {
    use style::properties::animated_properties::AnimationValue;
    bounded_transition_inset(physical, style).or_else(|| AnimationValue::from_computed_values(physical, style))
}

/// Serialize the same computed endpoint for transition creation, interruption and keyframes.
pub(crate) fn transition_endpoint_css(
    property: style::properties::PropertyDeclarationId,
    style: &style::properties::ComputedValues,
) -> String {
    use style::properties::PropertyDeclarationId::Longhand;
    let physical = match property {
        Longhand(id) => Longhand(id.to_physical(style.writing_mode)),
        custom => custom,
    };
    // pyro: a border width compares by its computed value, which a `none`/`hidden` style does not zero
    // (only the resolved value `computed_value_to_string` gives is): `border-width: 30px` to `0` while the
    // style changes from `none` to `solid` is a change (css-backgrounds-3 "border-width"; WPT
    // css-backgrounds animations/border-width-transition-with-style-change).
    if let Longhand(id) = physical {
        use style::properties::LonghandId as L;
        let border = style.get_border();
        let width = match id {
            L::BorderTopWidth => Some(border.border_top_width.0),
            L::BorderRightWidth => Some(border.border_right_width.0),
            L::BorderBottomWidth => Some(border.border_bottom_width.0),
            L::BorderLeftWidth => Some(border.border_left_width.0),
            _ => None,
        };
        if let Some(width) = width {
            use style_traits::ToCss;
            return style::values::computed::CSSPixelLength::from(width).to_css_string();
        }
    }
    let Some(inset) = bounded_transition_inset(physical, style) else {
        return style.computed_value_to_string(property);
    };
    let mut bounded = style.clone();
    inset.set_longhand_in_style(&mut bounded);
    bounded.computed_value_to_string(physical)
}

/// The value of `longhand` a CSS transition from the style `before` to `after` gives at iteration
/// progress `progress` (before `easing`, CSS text; `None`: `ease`; `before_flag` for step easings).
/// Values that do not interpolate flip halfway; a transform's ends are the ends' own lists.
/// `au_per_dev_px`: the device's app units per device pixel, which an interpolated border-like
/// width snaps to.
pub fn transition_value(
    longhand: &str,
    before: &crate::timing::StyleSnapshot,
    after: &crate::timing::StyleSnapshot,
    progress: f64,
    before_flag: bool,
    easing: Option<&str>,
    au_per_dev_px: i32,
) -> Option<TransitionValue> {
    use style::properties::animated_properties::AnimationValue;
    use style::properties::PropertyDeclarationId;
    use style::values::animated::Procedure;
    let id = crate::stylo::property_id(longhand)?;
    let eased = eased_progress(progress, before_flag, easing.unwrap_or("ease"));
    let id = match id.as_shorthand().err()? {
        PropertyDeclarationId::Longhand(id) => id,
        custom => {
            let from = AnimationValue::from_computed_values(custom, before)?;
            let to = AnimationValue::from_computed_values(custom, after)?;
            let value = from.animate_with_size_policy(&to, Procedure::Interpolate { progress: eased }, false)
                .unwrap_or_else(|_| if eased < 0.5 { from } else { to });
            let attr_tainted = matches!(&value, AnimationValue::Custom(c) if c.is_attr_tainted());
            let mut text = String::new();
            value.uncompute().to_css(&mut text).ok()?;
            return Some(if attr_tainted {
                TransitionValue::TaintedText(text)
            } else {
                TransitionValue::Text(text)
            });
        }
    };
    let physical = PropertyDeclarationId::Longhand(id.to_physical(after.writing_mode));
    let from = transition_endpoint_value(physical, before)?;
    let to = transition_endpoint_value(physical, after)?;
    // `display` and `overlay` to or from `none` show the other value throughout, `none` only at
    // its end (css-display-4 §2.1, css-position-4 #overlay, which the discrete path skips).
    if matches!(longhand, "display" | "overlay") {
        let (a, b) = (before.computed_value_to_string(physical), after.computed_value_to_string(physical));
        return Some(TransitionValue::Text(match (a == "none", b == "none") {
            (false, true) => if eased < 1.0 { a } else { b },
            (true, false) => if eased > 0.0 { b } else { a },
            _ => if eased < 0.5 { a } else { b },
        }));
    }
    let discrete = || if eased < 0.5 { from.clone() } else { to.clone() };
    // A transform at an end is that end's own list (a `rotate3d()` axis not normalized), unless it
    // is `none`, which interpolates as the identity (`matrix(1, 0, 0, 1, 0, 0)`), as in Chromium;
    // any other property interpolates at its ends too (`blur(0px)` from `none`, `calc(0% + 16px)`).
    let own_end = |style: &crate::timing::StyleSnapshot| {
        // (Origins too: Chromium resolves them to lengths, never `calc(0% + 20px)`.)
        use style::properties::LonghandId as L;
        matches!(id, L::TransformOrigin | L::PerspectiveOrigin)
            || (matches!(id, L::Transform) && style.computed_value_to_string(physical) != "none")
    };
    let value = if eased == 0.0 && own_end(before) {
        from.clone()
    } else if eased == 1.0 && own_end(after) {
        to.clone()
    } else {
        match from.animate_with_size_policy(&to, Procedure::Interpolate { progress: eased }, after.slow_clone_interpolate_size() == style::values::computed::InterpolateSize::AllowKeywords) {
            // A transform interpolation Stylo defers (a matrix it cannot decompose) is discrete,
            // as in Chromium.
            Ok(v) if matches!(id, style::properties::LonghandId::Transform) && defers_matrix(&v) => discrete(),
            Ok(v) => v,
            Err(_) => discrete(),
        }
    };
    let mut style = (**after).clone();
    value.set_longhand_in_style(&mut style);
    // pyro: an animated value is zoom-independent (`to_animated_value` unzooms its lengths and
    // `from_animated_value`, with no style at hand, cannot zoom them again), so the length just set
    // is the unzoomed one: serialized under the style's `zoom` it would be unzoomed once more (a
    // `font-size` transition at `zoom: 2` read half of what it is; WPT css-fonts
    // animations/font-size-interpolation-003). The sample is read for this longhand only, so it is
    // read as the unzoomed style it holds. (`line-height: <number>` is a multiple of the zoomed font size.)
    if longhand != "line-height" {
        style.effective_zoom = style::values::computed::Zoom::ONE;
    }
    // A computed `<opacity-value>` is clamped to [0, 1] (an easing can overshoot), as the
    // cascade clamps an animation's value.
    use style::properties::LonghandId as L;
    match id {
        L::Opacity => {
            let v = style.get_effects().opacity.clamp(0.0, 1.0);
            style.mutate_effects().set_opacity(v);
        }
        L::ShapeImageThreshold => {
            let v = style.get_box().shape_image_threshold.clamp(0.0, 1.0);
            style.mutate_box().set_shape_image_threshold(v);
        }
        L::FloodOpacity => {
            let v = style.get_svg().flood_opacity.clamp(0.0, 1.0);
            style.mutate_svg().set_flood_opacity(v);
        }
        L::StopOpacity => {
            let v = style.get_svg().stop_opacity.clamp(0.0, 1.0);
            style.mutate_svg().set_stop_opacity(v);
        }
        // A border-like width is snapped as a border width after interpolation (down to whole
        // device pixels, a non-zero one to at least one), as the cascade snaps a specified one and
        // as Chromium snaps an animated one (css-values-4 § snap a length as a border width).
        L::BorderTopWidth => {
            let v = style.get_border().border_top_width.snapped(au_per_dev_px);
            style.mutate_border().set_border_top_width(v);
        }
        L::BorderRightWidth => {
            let v = style.get_border().border_right_width.snapped(au_per_dev_px);
            style.mutate_border().set_border_right_width(v);
        }
        L::BorderBottomWidth => {
            let v = style.get_border().border_bottom_width.snapped(au_per_dev_px);
            style.mutate_border().set_border_bottom_width(v);
        }
        L::BorderLeftWidth => {
            let v = style.get_border().border_left_width.snapped(au_per_dev_px);
            style.mutate_border().set_border_left_width(v);
        }
        L::OutlineWidth => {
            let v = style.get_outline().outline_width.snapped(au_per_dev_px);
            style.mutate_outline().set_outline_width(v);
        }
        L::ColumnRuleWidth => {
            let v = style.get_column().column_rule_width.map(|w| w.snapped(au_per_dev_px));
            style.mutate_column().set_column_rule_width(v);
        }
        L::RowRuleWidth => {
            let v = style.get_column().row_rule_width.map(|w| w.snapped(au_per_dev_px));
            style.mutate_column().set_row_rule_width(v);
        }
        _ => {}
    }
    Some(TransitionValue::Style(style::servo_arc::Arc::new(style)))
}

/// `progress` (an effect's iteration progress, with its before flag `before`) through easing
/// `easing` (CSS text; not one: linear), as a transition's timing function gives it (its "current
/// portion").
pub fn eased_progress(progress: f64, before: bool, easing: &str) -> f64 {
    use style::values::generics::easing::BeforeFlag;
    let flag = if before { BeforeFlag::Set } else { BeforeFlag::Unset };
    easing_function(easing).map_or(progress, |function| function.calculate_output(progress, flag, 1e-7))
}

/// A computed easing from CSS text; `None`: not one.
pub(crate) fn easing_function(text: &str) -> Option<style::values::computed::TimingFunction> {
    use style::properties::PropertyDeclaration;
    let url = crate::stylo::url_data();
    let block = style::properties::declaration_block::parse_style_attribute(
        &format!("animation-timing-function: {text}"),
        &url,
        None,
        style::context::QuirksMode::NoQuirks,
        style::stylesheets::CssRuleType::Style,
    );
    block.declarations().iter().find_map(|d| match d {
        PropertyDeclaration::AnimationTimingFunction(v) => v.0.iter().next().map(|f| f.to_computed_value_without_context()),
        _ => None,
    })
}

/// The physical property corresponding to a longhand in a given writing mode.
pub fn physical_property(name: &str, style: &crate::timing::StyleSnapshot) -> Option<&'static str> {
    let id = crate::stylo::property_id(name)?;
    let style::properties::PropertyDeclarationId::Longhand(id) = id.as_shorthand().err()? else { return None };
    Some(id.to_physical(style.writing_mode).name())
}

/// The longhands of the shorthand `name` (`None`: a longhand, `all` or unknown).
pub fn shorthand_longhands(name: &str) -> Option<Vec<&'static str>> {
    let id = crate::stylo::property_id(name)?;
    let shorthand = id.as_shorthand().ok()?;
    if shorthand == style::properties::ShorthandId::All {
        return None;
    }
    let longhands: Vec<&'static str> = shorthand.longhands().map(|l| l.name()).collect();
    Some(longhands)
}

/// `into` with `longhand` set to its value in `from` (the physical longhand, as
/// [`transition_value`] sets it).
pub fn with_longhand_of(
    into: crate::timing::StyleSnapshot,
    from: &crate::timing::StyleSnapshot,
    longhand: &str,
) -> crate::timing::StyleSnapshot {
    use style::properties::animated_properties::AnimationValue;
    use style::properties::PropertyDeclarationId;
    let Some(id) = crate::stylo::property_id(longhand) else { return into };
    let Some(PropertyDeclarationId::Longhand(id)) = id.as_shorthand().err() else { return into };
    let physical = PropertyDeclarationId::Longhand(id.to_physical(from.writing_mode));
    let Some(value) = AnimationValue::from_computed_values(physical, from) else { return into };
    let mut style = (*into).clone();
    value.set_longhand_in_style(&mut style);
    style::servo_arc::Arc::new(style)
}

/// Interpolated `after` style for an interrupted custom-property transition at `progress`.
pub fn custom_transition_sample(
    longhand: &str,
    before: &crate::timing::StyleSnapshot,
    after: &crate::timing::StyleSnapshot,
    progress: f64,
) -> Option<crate::timing::StyleSnapshot> {
    use style::properties::animated_properties::AnimationValue;
    use style::values::animated::Procedure;
    let id = crate::stylo::property_id(longhand)?;
    let id = id.as_shorthand().err()?;
    let from = AnimationValue::from_computed_values(id, before)?;
    let to = AnimationValue::from_computed_values(id, after)?;
    let value = from
        .animate_with_size_policy(&to, Procedure::Interpolate { progress }, false)
        .unwrap_or_else(|_| if progress < 0.5 { from } else { to });
    let mut style = (**after).clone();
    value.set_longhand_in_style(&mut style);
    Some(style::servo_arc::Arc::new(style))
}

/// Whether `longhand` has the same computed value in the styles `a` and `b`.
pub fn same_computed_value(longhand: &str, a: &crate::timing::StyleSnapshot, b: &crate::timing::StyleSnapshot) -> bool {
    let Some(id) = crate::stylo::property_id(longhand) else { return false };
    let Some(id) = id.as_shorthand().err() else { return false };
    if let style::properties::PropertyDeclarationId::Custom(custom_name) = id {
        let taint_a = a.custom_properties().get_for_cssom(custom_name).map(|v| v.attr_tainted);
        let taint_b = b.custom_properties().get_for_cssom(custom_name).map(|v| v.attr_tainted);
        if taint_a != taint_b {
            return false;
        }
    }
    if id == style::properties::PropertyDeclarationId::Longhand(style::properties::LonghandId::ListStyleType)
        && a.get_list().list_style_type != b.get_list().list_style_type
    {
        return false;
    }
    transition_endpoint_css(id, a) == transition_endpoint_css(id, b)
}

/// Whether `style` uses font-relative or writing-mode-relative units.
pub fn uses_font_relative_units(style: &style::properties::ComputedValues) -> bool {
    style
        .flags
        .contains(style::computed_value_flags::ComputedValueFlags::USES_FONT_OR_WM_RELATIVE_UNITS)
}

/// Whether `longhand`'s computed value in `style` comes from its inheritance parent (explicit
/// `inherit`, `unset` on an inherited property, or no non-reverted declaration on an inherited
/// property).
pub fn is_inherited_longhand(style: &style::properties::ComputedValues, longhand: &str) -> bool {
    use style::properties::{CSSWideKeyword, PropertyDeclaration, PropertyDeclarationId};
    use style::rule_tree::{CascadeOrigin, RuleCascadeFlags};
    let Some(id) = crate::stylo::property_id(longhand) else { return false };
    let Some(PropertyDeclarationId::Longhand(target)) = id.as_shorthand().err() else {
        return false;
    };
    let physical = target.to_physical(style.writing_mode);
    for node in style.rules().self_and_ancestors() {
        let priority = node.cascade_priority();
        if priority.flags().intersects(RuleCascadeFlags::STARTING_STYLE) {
            continue;
        }
        let origin = priority.cascade_level().origin();
        if matches!(origin, CascadeOrigin::Transitions | CascadeOrigin::Animations) {
            continue;
        }
        let Some(source) = node.style_source() else { continue };
        let decision = source.get().with_read(|block| {
            for decl in block.declarations().iter().rev() {
                let PropertyDeclarationId::Longhand(decl_id) = decl.id() else { continue };
                if decl_id != target && decl_id.to_physical(style.writing_mode) != physical {
                    continue;
                }
                return match decl {
                    PropertyDeclaration::CSSWideKeyword(wide) => match wide.keyword {
                        CSSWideKeyword::Revert | CSSWideKeyword::RevertLayer | CSSWideKeyword::RevertRule => continue,
                        CSSWideKeyword::Inherit => Some(true),
                        CSSWideKeyword::Unset => Some(decl_id.inherited()),
                        _ => Some(false),
                    },
                    _ => Some(false),
                };
            }
            None
        });
        if let Some(inherited) = decision {
            return inherited;
        }
    }
    target.inherited()
}

/// Whether an interpolated transform is one Stylo defers (`interpolatematrix()`,
/// `accumulatematrix()`: a matrix it cannot decompose), which Chromium does not interpolate.
pub(crate) fn defers_matrix(value: &style::properties::animated_properties::AnimationValue) -> bool {
    let mut css = String::new();
    let _ = value.uncompute().to_css(&mut css);
    css.contains("interpolatematrix") || css.contains("accumulatematrix")
}
