/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! A struct to encapsulate all the style fixups and flags propagations
//! a computed style needs in order for it to adhere to the CSS spec.

use crate::computed_value_flags::ComputedValueFlags;
use crate::dom::TElement;
use crate::logical_geometry::PhysicalSide;
#[cfg(feature = "gecko")]
use crate::properties::LonghandId;
use crate::properties::longhands::display::computed_value::T as Display;
use crate::properties::longhands::float::computed_value::T as Float;
use crate::properties::longhands::position::computed_value::T as Position;
#[cfg(feature = "gecko")]
use crate::properties::longhands::{
    contain::computed_value::T as Contain, container_type::computed_value::T as ContainerType,
    content_visibility::computed_value::T as ContentVisibility,
};
use crate::properties::{ComputedValues, LonghandIdSet, StyleBuilder};
use crate::values::computed::position::{
    PositionTryFallbacksTryTactic, PositionTryFallbacksTryTacticKeyword, TryTacticAdjustment,
};
use crate::values::specified::align::AlignFlags;

/// A struct that implements all the adjustment methods.
///
/// NOTE(emilio): If new adjustments are introduced that depend on reset
/// properties of the parent, you may need tweaking the
/// `ChildCascadeRequirement` code in `matching.rs`.
///
/// NOTE(emilio): Also, if new adjustments are introduced that break the
/// following invariant:
///
///   Given same tag name, namespace, rules and parent style, two elements would
///   end up with exactly the same style.
///
/// Then you need to adjust the lookup_by_rules conditions in the sharing cache.
pub struct StyleAdjuster<'a, 'b: 'a> {
    style: &'a mut StyleBuilder<'b>,
}

fn is_topmost_svg_svg_element<E>(e: E) -> bool
where
    E: TElement,
{
    debug_assert!(e.is_svg_element());
    if e.local_name() != &*atom!("svg") {
        return false;
    }

    let parent = match e.traversal_parent() {
        Some(n) => n,
        None => return true,
    };

    if !parent.is_svg_element() {
        return true;
    }

    parent.local_name() == &*atom!("foreignObject")
}

// https://drafts.csswg.org/css-display/#unbox
fn is_effective_display_none_for_display_contents<E>(element: E) -> bool
where
    E: TElement,
{
    use crate::Atom;

    const SPECIAL_HTML_ELEMENTS: [Atom; 16] = [
        atom!("br"),
        atom!("wbr"),
        atom!("meter"),
        atom!("progress"),
        atom!("canvas"),
        atom!("embed"),
        atom!("object"),
        atom!("audio"),
        atom!("iframe"),
        atom!("img"),
        atom!("video"),
        atom!("frame"),
        atom!("frameset"),
        atom!("input"),
        atom!("textarea"),
        atom!("select"),
    ];

    // https://drafts.csswg.org/css-display/#unbox-svg
    //
    // There's a note about "Unknown elements", but there's not a good way to
    // know what that means, or to get that information from here, and no other
    // UA implements this either.
    const SPECIAL_SVG_ELEMENTS: [Atom; 6] = [
        atom!("svg"),
        atom!("a"),
        atom!("g"),
        atom!("use"),
        atom!("tspan"),
        atom!("textPath"),
    ];

    // https://drafts.csswg.org/css-display/#unbox-html
    if element.is_html_element() {
        let local_name = element.local_name();
        return SPECIAL_HTML_ELEMENTS
            .iter()
            .any(|name| &**name == local_name);
    }

    // https://drafts.csswg.org/css-display/#unbox-svg
    if element.is_svg_element() {
        if is_topmost_svg_svg_element(element) {
            return true;
        }
        let local_name = element.local_name();
        return !SPECIAL_SVG_ELEMENTS
            .iter()
            .any(|name| &**name == local_name);
    }

    // https://drafts.csswg.org/css-display/#unbox-mathml
    if element.is_mathml_element() {
        return true;
    }

    false
}

impl<'a, 'b: 'a> StyleAdjuster<'a, 'b> {
    /// Trivially constructs a new StyleAdjuster.
    #[inline]
    pub fn new(style: &'a mut StyleBuilder<'b>) -> Self {
        StyleAdjuster { style }
    }

    /// <https://fullscreen.spec.whatwg.org/#new-stacking-layer>
    ///
    ///    Any position value other than 'absolute' and 'fixed' are
    ///    computed to 'absolute' if the element is in a top layer.
    ///
    fn adjust_for_top_layer(&mut self) {
        if !self.style.in_top_layer() {
            return;
        }
        if !self.style.is_absolutely_positioned() {
            self.style.mutate_box().set_position(Position::Absolute);
        }
        if self.style.get_box().get_display().is_contents() {
            self.style.mutate_box().set_display(Display::Block);
        }
    }

    /// -webkit-box with line-clamp and vertical orientation gets turned into
    /// flow-root at computed-value time.
    ///
    /// This makes the element not be a flex container, with all that it
    /// implies, but it should be safe. It matches blink, see
    /// https://bugzilla.mozilla.org/show_bug.cgi?id=1786147#c10
    #[cfg(feature = "gecko")]
    fn adjust_for_webkit_line_clamp(&mut self) {
        use crate::properties::longhands::_moz_box_orient::computed_value::T as BoxOrient;
        use crate::values::specified::box_::{DisplayInside, DisplayOutside};
        let box_style = self.style.get_box();
        let line_clamp = box_style.get_line_clamp();
        if line_clamp.is_none() {
            return;
        }

        let disp = *box_style.get_display();
        if disp.inside() != DisplayInside::WebkitBox
            || *self.style.get_xul().get__moz_box_orient() != BoxOrient::Vertical
        {
            return;
        }
        let new_display = if disp.outside() == DisplayOutside::Block {
            Display::FlowRoot
        } else {
            debug_assert_eq!(disp.outside(), DisplayOutside::Inline);
            Display::InlineBlock
        };
        self.style
            .mutate_box()
            .set_adjusted_display(new_display, false);
    }

    /// pyro: `display: -webkit-box` in the servo engine, which has no legacy box layout. With
    /// `-webkit-box-orient: vertical` and a line clamp the box is a block container whose lines
    /// are clamped, as in Blink and Gecko (above); the style keeps that in
    /// `WEBKIT_LINE_CLAMP_APPLIES`, since the display that made it apply is gone. Any other
    /// `-webkit-box` (horizontal or non-clamping vertical) is a single-line flex container.
    /// Runs before every other display fixup, so none sees `-webkit-box`.
    #[cfg(feature = "servo")]
    fn adjust_for_webkit_box<E>(&mut self, element: Option<E>)
    where
        E: TElement,
    {
        use crate::values::specified::box_::{BoxOrient, DisplayInside, DisplayOutside};
        let box_style = self.style.get_box();
        let disp = box_style.slow_clone_display();
        if disp.inside() != DisplayInside::WebkitBox {
            return;
        }
        let block = disp.outside() == DisplayOutside::Block;
        // pyro: `<fieldset>` does not support legacy `-webkit-box` layout (WPT
        // `compat/webkit-box-fieldset.html`); lay it out as a normal block/inline-block.
        if element.is_some_and(|e| e.is_html_element() && &**e.local_name() == "fieldset") {
            let new_display = if block { Display::Block } else { Display::InlineBlock };
            self.style.mutate_box().set_adjusted_display(new_display, false);
            return;
        }
        let vertical = box_style.slow_clone__webkit_box_orient() == BoxOrient::Vertical;
        let clamps = vertical
            && (!box_style.slow_clone_line_clamp().is_none()
                || matches!(
                    box_style.slow_clone_continue_(),
                    crate::values::computed::Continue::Collapse
                        | crate::values::computed::Continue::Discard
                        | crate::values::computed::Continue::WebkitLegacy
                ));
        let new_display = match (clamps, block) {
            (true, true) => Display::FlowRoot,
            (true, false) => Display::InlineBlock,
            (false, true) => Display::Flex,
            (false, false) => Display::InlineFlex,
        };
        // pyro: a non-clamping `-webkit-box` is a single-line flex container:
        // `-webkit-box-orient`, `-webkit-box-direction`, `-webkit-box-align` and
        // `-webkit-box-pack` give its direction and alignment.
        if !clamps {
            use crate::values::computed::{BoxAlign, BoxDirection, BoxPack};
            use crate::values::specified::align::{AlignFlags, ContentDistribution, ItemPlacement};
            use crate::values::specified::position::{FlexDirection, FlexWrap};
            let (align, pack, direction) = (
                box_style.slow_clone__webkit_box_align(),
                box_style.slow_clone__webkit_box_pack(),
                box_style.slow_clone__webkit_box_direction(),
            );
            let pos = self.style.mutate_position();
            pos.set_flex_direction(match (vertical, direction) {
                (false, BoxDirection::Normal) => FlexDirection::Row,
                (false, BoxDirection::Reverse) => FlexDirection::RowReverse,
                (true, BoxDirection::Normal) => FlexDirection::Column,
                (true, BoxDirection::Reverse) => FlexDirection::ColumnReverse,
            });
            pos.set_flex_wrap(FlexWrap::NOWRAP);
            pos.set_align_items(ItemPlacement(match align {
                BoxAlign::Stretch => AlignFlags::STRETCH,
                BoxAlign::Start => AlignFlags::FLEX_START,
                BoxAlign::Center => AlignFlags::CENTER,
                BoxAlign::Baseline => AlignFlags::BASELINE,
                BoxAlign::End => AlignFlags::FLEX_END,
            }));
            pos.set_justify_content(ContentDistribution::new(match pack {
                BoxPack::Start => AlignFlags::FLEX_START,
                BoxPack::Center => AlignFlags::CENTER,
                BoxPack::End => AlignFlags::FLEX_END,
                BoxPack::Justify => AlignFlags::SPACE_BETWEEN,
            }));
            self.style.add_flags(ComputedValueFlags::IS_WEBKIT_BOX);
        }
        // (`original_display` stays `-webkit-box`: CSSOM's computed `display` is that keyword unless
        // the line clamp applies, as in Blink and Gecko; its outside is what the flex or block
        // display has, so the hypothetical-box users of it see no difference.)
        self.style.mutate_box().set_adjusted_display(new_display, false);
        if clamps {
            self.style.add_flags(ComputedValueFlags::WEBKIT_LINE_CLAMP_APPLIES);
        }
    }

    /// pyro: a child of a legacy horizontal `-webkit-box` (laid out as flex) flexes by
    /// `-webkit-box-flex`, growing and shrinking alike, and its `align-self` does nothing (the
    /// box's `-webkit-box-align` aligns it): Blink's `LayoutDeprecatedFlexibleBox`.
    #[cfg(feature = "servo")]
    fn adjust_for_webkit_box_child(&mut self, layout_parent_style: &ComputedValues) {
        use crate::values::generics::NonNegative;
        use crate::values::specified::align::SelfAlignment;
        use crate::values::specified::position::FlexDirection;
        use crate::values::computed::Size;
        if !layout_parent_style.flags.contains(ComputedValueFlags::IS_WEBKIT_BOX) {
            return;
        }
        let flex = self.style.get_box().slow_clone__webkit_box_flex();
        let row = matches!(
            layout_parent_style.get_position().slow_clone_flex_direction(),
            FlexDirection::Row | FlexDirection::RowReverse
        );
        let pos = self.style.mutate_position();
        pos.set_flex_grow(flex);
        pos.set_flex_shrink(flex);
        pos.set_align_self(SelfAlignment::auto());
        if row {
            if matches!(pos.min_width, Size::Auto) {
                pos.set_min_width(Size::LengthPercentage(NonNegative(crate::Zero::zero())));
            }
        } else if matches!(pos.min_height, Size::Auto) {
            pos.set_min_height(Size::LengthPercentage(NonNegative(crate::Zero::zero())));
        }
    }

    /// CSS 2.1 section 9.7:
    ///
    ///    If 'position' has the value 'absolute' or 'fixed', [...] the computed
    ///    value of 'float' is 'none'.
    ///
    fn adjust_for_position(&mut self) {
        if self.style.is_absolutely_positioned() && self.style.is_floating() {
            self.style.mutate_box().set_float(Float::None);
        }
    }

    /// pyro: MathML Core § 2.1: `float` does not apply to a MathML element nor to a child of one
    /// (an HTML element in an `mi` or an `annotation-xml`): layout positions them, as Chromium's
    /// `display: math` boxes ignore it (WPT mathml `not-floating-001`, `ignored-properties-001`).
    #[cfg(feature = "servo")]
    fn adjust_for_math_float<E>(&mut self, element: Option<E>)
    where
        E: TElement,
    {
        if !self.style.is_floating() {
            return;
        }
        let Some(element) = element else { return };
        if element.implemented_pseudo_element().is_some() {
            return;
        }
        // MathML Core § 2.1: `float` applies to a MathML element in a non-MathML container (e.g.
        // `<math style="float: left">` in HTML) and to children of a non-`<math>` MathML element
        // whose `display` was overridden to a CSS block/flow-root box, but is ignored on children
        // of MathML layout boxes.
        if let Some(parent) = element.traversal_parent().filter(|parent| parent.is_mathml_element()) {
            use crate::values::specified::box_::{DisplayInside, DisplayOutside};
            let parent_display = self.style.get_parent_box().display;
            let parent_is_css_block = &**parent.local_name() != "math"
                && matches!(parent_display.inside(), DisplayInside::Flow | DisplayInside::FlowRoot)
                && (parent_display.outside() == DisplayOutside::Block || parent_display.inside() == DisplayInside::FlowRoot);
            if !parent_is_css_block {
                self.style.mutate_box().set_float(Float::None);
            }
        }
    }

    /// Whether we should skip any item-based display property blockification on
    /// this element.
    fn skip_item_display_fixup<E>(&self, element: Option<E>) -> bool
    where
        E: TElement,
    {
        if let Some(pseudo) = self.style.pseudo {
            return pseudo.skip_item_display_fixup();
        }

        element.is_some_and(|e| e.skip_item_display_fixup())
    }

    /// Apply the blockification rules based on the table in CSS 2.2 section 9.7.
    /// <https://drafts.csswg.org/css2/visuren.html#dis-pos-flo>
    /// A ::marker pseudo-element with 'list-style-position:outside' needs to
    /// have its 'display' blockified, unless the ::marker is for an inline
    /// list-item (for which 'list-style-position:outside' behaves as 'inside').
    /// https://drafts.csswg.org/css-lists-3/#list-style-position-property
    fn blockify_if_necessary<E>(&mut self, layout_parent_style: &ComputedValues, element: Option<E>)
    where
        E: TElement,
    {
        let mut blockify = false;
        macro_rules! blockify_if {
            ($if_what:expr) => {
                if !blockify {
                    blockify = $if_what;
                }
            };
        }

        blockify_if!(self.style.is_root_element);
        if !self.skip_item_display_fixup(element) {
            let parent_box = layout_parent_style.get_box();
            let parent_is_base_select = *parent_box.get_appearance() == crate::values::computed::Appearance::BaseSelect
                && matches!(
                    *parent_box.get__moz_default_appearance(),
                    crate::values::computed::Appearance::Listbox | crate::values::computed::Appearance::Menulist
                );
            if !parent_is_base_select {
                use crate::values::specified::box_::{DisplayInside, DisplayOutside};
                let parent_display = *parent_box.get_display();
                // pyro: MathML Core § 2.1: HTML children of a MathML layout box (`display: math`,
                // represented in the UA sheet by inline-flow MathML elements) are blockified, as
                // Chromium's `LayoutNG` MathML box does (`first-line-first-letter-pseudo-elements-004`).
                let in_math_layout = element.is_some_and(|e| {
                    e.traversal_parent().is_some_and(|p| p.is_mathml_element())
                        && (!e.is_mathml_element() || self.style.get_box().get_display().is_pyro_math())
                }) && parent_display.outside() == DisplayOutside::Inline
                    && parent_display.inside() == DisplayInside::Flow;
                blockify_if!(parent_display.is_item_container() || parent_display.is_pyro_math() || in_math_layout);
            }
        }

        let is_item_or_root = blockify;

        blockify_if!(self.style.is_floating());
        blockify_if!(self.style.is_absolutely_positioned());

        let is_top_layer = self.style.pseudo == Some(&crate::selector_parser::PseudoElement::Backdrop)
            || element.is_some_and(|e| {
                let s = e.state();
                s.contains(dom::ElementState::MODAL) || s.contains(dom::ElementState::FULLSCREEN)
            });
        blockify_if!(is_top_layer);

        if !blockify {
            return;
        }

        let display = *self.style.get_box().get_display();
        let blockified_display = display.equivalent_block_display(self.style.is_root_element || is_top_layer);
        if display != blockified_display {
            self.style
                .mutate_box()
                .set_adjusted_display(blockified_display, is_item_or_root);
        }
    }

    /// Compute a few common flags for both text and element's style.
    fn set_bits(&mut self) {
        let box_style = self.style.get_box();
        let display = *box_style.get_display();

        if !display.is_contents() {
            if !self.style.get_text().get_text_decoration_line().is_empty() {
                self.style
                    .add_flags(ComputedValueFlags::HAS_TEXT_DECORATION_LINES);
            }

            if *self.style.get_effects().get_opacity() == 0. {
                self.style
                    .add_flags(ComputedValueFlags::IS_IN_OPACITY_ZERO_SUBTREE);
            }
        } else if self
            .style
            .get_parent_box()
            .get_display()
            .is_item_container()
            || self
                .style
                .get_parent_box()
                .get_display()
                .is_pyro_math()
            || self
                .style
                .get_parent_flags()
                .contains(ComputedValueFlags::DISPLAY_CONTENTS_IN_ITEM_CONTAINER)
        {
            self.style
                .add_flags(ComputedValueFlags::DISPLAY_CONTENTS_IN_ITEM_CONTAINER);
        }

        if self.style.pseudo.is_some_and(|p| p.is_first_line()) {
            self.style
                .add_flags(ComputedValueFlags::IS_IN_FIRST_LINE_SUBTREE);
        }

        if self.style.is_root_element {
            self.style
                .add_flags(ComputedValueFlags::IS_ROOT_ELEMENT_STYLE);
        }

        #[cfg(feature = "gecko")]
        if box_style
            .get_effective_containment()
            .contains(Contain::STYLE)
        {
            self.style
                .add_flags(ComputedValueFlags::SELF_OR_ANCESTOR_HAS_CONTAIN_STYLE);
        }

        if box_style.get_container_type().is_size_container_type() {
            self.style
                .add_flags(ComputedValueFlags::SELF_OR_ANCESTOR_HAS_SIZE_CONTAINER_TYPE);
        }
    }

    /// Adjust the style for text style.
    ///
    /// The adjustments here are a subset of the adjustments generally, because
    /// text only inherits properties.
    ///
    /// Note that this, for Gecko, comes through Servo_ComputedValues_Inherit.
    #[cfg(feature = "gecko")]
    pub fn adjust_for_text(&mut self) {
        debug_assert!(!self.style.is_root_element);
        self.adjust_for_text_combine_upright();
        self.adjust_for_text_in_ruby();
        self.set_bits();
    }

    /// Change writing mode of the text frame for text-combine-upright.
    ///
    /// It is safe to look at our own style because we are looking at inherited
    /// properties, and text is just plain inheritance.
    ///
    /// TODO(emilio): we should (Gecko too) revise these adjustments in presence
    /// of display: contents.
    ///
    /// FIXME(emilio): How does this play with logical properties? Doesn't
    /// mutating writing-mode change the potential physical sides chosen?
    #[cfg(feature = "gecko")]
    fn adjust_for_text_combine_upright(&mut self) {
        use crate::computed_values::text_combine_upright::T as TextCombineUpright;
        use crate::computed_values::writing_mode::T as WritingMode;
        use crate::logical_geometry;

        let writing_mode = *self.style.get_inherited_box().get_writing_mode();
        let text_combine_upright = *self.style.get_inherited_text().get_text_combine_upright();

        if matches!(
            writing_mode,
            WritingMode::VerticalRl | WritingMode::VerticalLr
        ) && text_combine_upright == TextCombineUpright::All
        {
            self.style.add_flags(ComputedValueFlags::IS_TEXT_COMBINED);
            self.style
                .mutate_inherited_box()
                .set_writing_mode(WritingMode::HorizontalTb);
            self.style.writing_mode =
                logical_geometry::WritingMode::new(self.style.get_inherited_box());
        }
    }

    /// Unconditionally propagates the line break suppression flag to text, and
    /// additionally it applies it if it is in any ruby box.
    ///
    /// This is necessary because its parent may not itself have the flag set
    /// (e.g. ruby or ruby containers), thus we may not inherit the flag from
    /// them.
    #[cfg(feature = "gecko")]
    fn adjust_for_text_in_ruby(&mut self) {
        let parent_display = *self.style.get_parent_box().get_display();
        if parent_display.is_ruby_type()
            || self
                .style
                .get_parent_flags()
                .contains(ComputedValueFlags::SHOULD_SUPPRESS_LINEBREAK)
        {
            self.style
                .add_flags(ComputedValueFlags::SHOULD_SUPPRESS_LINEBREAK);
        }
    }

    /// <https://drafts.csswg.org/css-writing-modes-3/#block-flow:>
    ///
    ///    If a box has a different writing-mode value than its containing
    ///    block:
    ///
    ///        - If the box has a specified display of inline, its display
    ///          computes to inline-block. [CSS21]
    ///
    /// This matches the adjustment that Gecko does, not exactly following
    /// the spec. See also:
    ///
    /// <https://lists.w3.org/Archives/Public/www-style/2017Mar/0045.html>
    /// <https://github.com/servo/servo/issues/15754>
    fn adjust_for_writing_mode(&mut self, layout_parent_style: &ComputedValues) {
        let our_writing_mode = *self.style.get_inherited_box().get_writing_mode();
        let parent_writing_mode = *layout_parent_style.get_inherited_box().get_writing_mode();

        if our_writing_mode != parent_writing_mode
            // pyro: `ruby` and `ruby-text` are inline boxes too (`Display::without_ruby`).
            && self.style.get_box().get_display().without_ruby() == Display::Inline
        {
            // TODO(emilio): Figure out if we can just set the adjusted display
            // on Gecko too and unify this code path.
            if cfg!(feature = "servo") {
                self.style
                    .mutate_box()
                    .set_adjusted_display(Display::InlineBlock, false);
            } else {
                self.style.mutate_box().set_display(Display::InlineBlock);
            }
        }
    }

    /// pyro: `text-combine-upright: all` on an inline box in a vertical (not sideways) line: its
    /// text is combined into one upright 1em square (CSS Writing Modes 4 § 9.1.1). Laid out as an
    /// inline-block of `horizontal-tb` writing (`adjust_for_writing_mode` below makes it one), 1em
    /// by 1em, on one centred line; blitz-paint compresses it horizontally to 1em when wider.
    /// Its descendants inherit `horizontal-tb`, so they combine with it rather than on their own.
    #[cfg(feature = "servo")]
    fn adjust_for_text_combine_upright(&mut self, layout_parent_style: &ComputedValues) {
        use crate::computed_values::writing_mode::T as WritingModeProperty;
        use crate::values::computed::{Length, LengthPercentage, Size, TextCombineUpright};
        use crate::values::generics::NonNegative;
        use crate::values::specified::text::TextWrapMode;
        if self.style.get_inherited_text().text_combine_upright != TextCombineUpright::All {
            return;
        }
        let parent = layout_parent_style.writing_mode;
        if !parent.is_vertical() || parent.is_sideways() || self.style.get_box().get_display().without_ruby() != Display::Inline {
            return;
        }
        // Emphasis marks of combined text go beside the composition, as for one glyph of the
        // vertical line, which an inline-block's own text cannot draw: such text is left as it
        // was (upright glyphs), until the line marks combined boxes itself.
        if !matches!(
            self.style.get_inherited_text().text_emphasis_style,
            crate::values::computed::TextEmphasisStyle::None
        ) {
            return;
        }
        let em = self.style.get_font().slow_clone_font_size().computed_size();
        // pyro: the box of combined text (blitz-dom: no letter spacing, width variants, one glued
        // letter in the line).
        self.style.add_flags(ComputedValueFlags::IS_TEXT_COMBINED);
        self.style.mutate_inherited_box().set_writing_mode(WritingModeProperty::HorizontalTb);
        self.style.writing_mode = crate::logical_geometry::WritingMode::new(self.style.get_inherited_box());
        let text = self.style.mutate_inherited_text();
        text.set_text_wrap_mode(TextWrapMode::Nowrap);
        text.set_text_align(crate::values::computed::TextAlign::Center);
        let one_em = || Size::LengthPercentage(NonNegative(LengthPercentage::new_length(em)));
        let pos = self.style.mutate_position();
        pos.set_width(one_em());
        pos.set_height(one_em());
        self.style
            .mutate_font()
            .set_line_height(crate::values::computed::LineHeight::Length(NonNegative(Length::new(em.px()))));
    }

    /// CSS overflow-x and overflow-y require some fixup as well in some cases.
    /// https://drafts.csswg.org/css-overflow-3/#overflow-properties
    /// "Computed value: as specified, except with `visible`/`clip` computing to
    /// `auto`/`hidden` (respectively) if one of `overflow-x` or `overflow-y` is
    /// neither `visible` nor `clip`."
    fn adjust_for_overflow(&mut self) {
        let overflow_x = *self.style.get_box().get_overflow_x();
        let overflow_y = *self.style.get_box().get_overflow_y();
        if overflow_x == overflow_y {
            return; // optimization for the common case
        }

        if overflow_x.is_scrollable() != overflow_y.is_scrollable() {
            use crate::values::computed::Overflow;
            let adjust = |own: Overflow| match own {
                Overflow::Clip => Overflow::Clip,
                _ => own.to_scrollable(),
            };
            let box_style = self.style.mutate_box();
            box_style.set_overflow_x(adjust(overflow_x));
            box_style.set_overflow_y(adjust(overflow_y));
        }
    }

    #[cfg(feature = "gecko")]
    fn adjust_for_contain(&mut self) {
        let box_style = self.style.get_box();
        let container_type = *box_style.get_container_type();
        let content_visibility = *box_style.get_content_visibility();
        if !container_type.is_size_container_type()
            && content_visibility == ContentVisibility::Visible
        {
            debug_assert_eq!(
                box_style.get_contain(),
                box_style.get_effective_containment()
            );
            return;
        }
        let old_contain = *box_style.get_contain();
        let mut new_contain = old_contain;
        match content_visibility {
            ContentVisibility::Visible => {},
            // `content-visibility:auto` also applies size containment when content
            // is not relevant (and therefore skipped). This is checked in
            // nsIFrame::GetContainSizeAxes.
            ContentVisibility::Auto => {
                new_contain.insert(Contain::LAYOUT | Contain::PAINT | Contain::STYLE)
            },
            ContentVisibility::Hidden => new_contain
                .insert(Contain::LAYOUT | Contain::PAINT | Contain::SIZE | Contain::STYLE),
        }
        if container_type.intersects(ContainerType::INLINE_SIZE) {
            // https://drafts.csswg.org/css-contain-3/#valdef-container-type-inline-size:
            //     Applies layout containment, style containment, and inline-size
            //     containment to the principal box.
            new_contain.insert(Contain::STYLE | Contain::INLINE_SIZE);
        } else if container_type.intersects(ContainerType::SIZE) {
            // https://drafts.csswg.org/css-contain-3/#valdef-container-type-size:
            //     Applies layout containment, style containment, and size
            //     containment to the principal box.
            new_contain.insert(Contain::STYLE | Contain::SIZE);
        }
        if new_contain == old_contain {
            debug_assert_eq!(
                box_style.get_contain(),
                box_style.get_effective_containment()
            );
            return;
        }
        self.style
            .mutate_box()
            .set_effective_containment(new_contain);
    }

    /// content-visibility: auto should force contain-intrinsic-size to gain
    /// an auto value
    ///
    /// <https://github.com/w3c/csswg-drafts/issues/8407>
    #[cfg(feature = "gecko")]
    fn adjust_for_contain_intrinsic_size(&mut self) {
        let content_visibility = *self.style.get_box().get_content_visibility();
        if content_visibility != ContentVisibility::Auto {
            return;
        }

        let pos = self.style.get_position();
        let new_width = pos.get_contain_intrinsic_width().add_auto_if_needed();
        let new_height = pos.get_contain_intrinsic_height().add_auto_if_needed();
        if new_width.is_none() && new_height.is_none() {
            return;
        }

        let pos = self.style.mutate_position();
        if let Some(width) = new_width {
            pos.set_contain_intrinsic_width(width);
        }
        if let Some(height) = new_height {
            pos.set_contain_intrinsic_height(height);
        }
    }

    /// pyro: the servo build's twin of the gecko adjustment above: `content-visibility: auto`
    /// gives `contain-intrinsic-width` and `-height` an `auto` (computed `auto 1000vmax`, not
    /// `1000vmax`), whose last remembered size a skipped box then takes (WPT css-sizing
    /// `contain-intrinsic-size/auto-013`).
    #[cfg(feature = "servo")]
    fn adjust_for_contain_intrinsic_size(&mut self) {
        use crate::values::specified::box_::ContentVisibility;
        if self.style.get_box().slow_clone_content_visibility() != ContentVisibility::Auto {
            return;
        }
        let pos = self.style.get_position();
        let new_width = pos.contain_intrinsic_width.add_auto_if_needed();
        let new_height = pos.contain_intrinsic_height.add_auto_if_needed();
        if new_width.is_none() && new_height.is_none() {
            return;
        }
        let pos = self.style.mutate_position();
        if let Some(width) = new_width {
            pos.set_contain_intrinsic_width(width);
        }
        if let Some(height) = new_height {
            pos.set_contain_intrinsic_height(height);
        }
    }

    /// Handles the relevant sections in:
    ///
    /// https://drafts.csswg.org/css-display/#unbox-html
    ///
    /// And forbidding display: contents in pseudo-elements, at least for now.
    fn adjust_for_prohibited_display_contents<E>(&mut self, element: Option<E>)
    where
        E: TElement,
    {
        if *self.style.get_box().get_display() != Display::Contents {
            return;
        }

        // FIXME(emilio): ::before and ::after should support display: contents, see bug 1418138.
        #[cfg(feature = "gecko")]
        if self.style.pseudo.is_some_and(|p| !p.is_element_backed()) {
            self.style.mutate_box().set_display(Display::Inline);
            return;
        }

        let element = match element {
            Some(e) => e,
            None => return,
        };

        if is_effective_display_none_for_display_contents(element) {
            self.style.mutate_box().set_display(Display::None);
        }
    }

    /// <textarea>'s editor root needs to inherit the overflow value from its
    /// parent, but we need to make sure it's still scrollable.
    #[cfg(feature = "gecko")]
    fn adjust_for_text_control_editing_root(&mut self) {
        use crate::properties::longhands::white_space_collapse::computed_value::T as WhiteSpaceCollapse;
        use crate::selector_parser::PseudoElement;

        if self.style.pseudo != Some(&PseudoElement::MozTextControlEditingRoot) {
            return;
        }

        let old_collapse = *self.style.get_inherited_text().get_white_space_collapse();
        let new_collapse = match old_collapse {
            WhiteSpaceCollapse::Preserve | WhiteSpaceCollapse::BreakSpaces => old_collapse,
            WhiteSpaceCollapse::Collapse
            | WhiteSpaceCollapse::Discard
            | WhiteSpaceCollapse::PreserveSpaces
            | WhiteSpaceCollapse::PreserveBreaks => WhiteSpaceCollapse::Preserve,
        };
        if new_collapse != old_collapse {
            self.style
                .mutate_inherited_text()
                .set_white_space_collapse(new_collapse);
        }
    }

    /// If a <fieldset> has grid/flex display type, we need to inherit
    /// this type into its ::-moz-fieldset-content anonymous box.
    #[cfg(feature = "gecko")]
    fn adjust_for_fieldset_content(&mut self) {
        use crate::selector_parser::PseudoElement;
        if self.style.pseudo != Some(&PseudoElement::MozFieldsetContent) {
            return;
        }
        let parent_display = *self.style.get_parent_box().get_display();
        debug_assert!(
            !parent_display.is_contents(),
            "How did we create a fieldset-content box with display: contents?"
        );
        let new_display = match parent_display {
            Display::Flex | Display::InlineFlex => Some(Display::Flex),
            Display::Grid | Display::InlineGrid => Some(Display::Grid),
            _ => None,
        };
        if let Some(new_display) = new_display {
            self.style.mutate_box().set_display(new_display);
        }
    }

    /// -moz-center, -moz-left and -moz-right are used for HTML's alignment.
    ///
    /// This is covering the <div align="right"><table>...</table></div> case.
    ///
    /// In this case, we don't want to inherit the text alignment into the
    /// table.
    fn adjust_for_table_text_align(&mut self) {
        use crate::properties::longhands::text_align::computed_value::T as TextAlign;
        if *self.style.get_box().get_display() != Display::Table {
            return;
        }

        match *self.style.get_inherited_text().get_text_align() {
            TextAlign::MozLeft | TextAlign::MozCenter | TextAlign::MozRight => {},
            _ => return,
        }

        self.style
            .mutate_inherited_text()
            .set_text_align(TextAlign::Start)
    }

    fn should_suppress_linebreak<E>(&self, element: Option<E>) -> bool
    where
        E: TElement,
    {
        let self_box = self.style.get_box();
        // Line break suppression should only be propagated to in-flow children.
        if !self_box.get_display().is_contents()
            && (self_box.get_float().is_floating()
                || self_box.get_position().is_absolutely_positioned())
        {
            return false;
        }
        let parent_display = *self.style.get_parent_box().get_display();
        if self
            .style
            .get_parent_flags()
            .contains(ComputedValueFlags::SHOULD_SUPPRESS_LINEBREAK)
        {
            // Line break suppression is propagated to any children of
            // line participants, and across display: contents boundaries.
            if parent_display.is_line_participant() || parent_display.is_contents() {
                return true;
            }
        }
        let self_display = *self_box.get_display();
        #[cfg(feature = "servo")]
        if self_display == Display::PyroRubyText || self_display.is_pyro_ruby_base() {
            return true;
        }
        #[cfg(feature = "servo")]
        if self_display.is_pyro_ruby_base_container() || self_display.is_pyro_ruby_text_container() {
            return false;
        }
        match self_display {
            // Ruby base and text are always non-breakable.
            #[cfg(feature = "gecko")]
            Display::RubyBase | Display::RubyText => true,
            // Ruby base container and text container are breakable.
            #[cfg(feature = "gecko")]
            Display::RubyBaseContainer | Display::RubyTextContainer
                if element.is_none_or(|e| e.is_html_element()) =>
            {
                false
            },
            // Anything else is non-breakable if and only if its layout parent
            // has a ruby display type, because any of the ruby boxes can be
            // anonymous.
            _ => parent_display.is_ruby_type(),
        }
    }

    /// Do ruby-related style adjustments, which include:
    /// * propagate the line break suppression flag,
    /// * inlinify block descendants,
    /// * suppress border and padding for ruby level containers,
    /// * correct unicode-bidi.
    fn adjust_for_ruby<E>(&mut self, element: Option<E>)
    where
        E: TElement,
    {
        let self_display = *self.style.get_box().get_display();
        // Check whether line break should be suppressed for this element.
        if self.should_suppress_linebreak(element) {
            self.style
                .add_flags(ComputedValueFlags::SHOULD_SUPPRESS_LINEBREAK);
            // Inlinify the display type if allowed.
            if !self.skip_item_display_fixup(element) {
                let inline_display = self_display.inlinify();
                if self_display != inline_display {
                    self.style
                        .mutate_box()
                        .set_adjusted_display(inline_display, false);
                }
            }
        }
        // Suppress border and padding for ruby level containers.
        // This is actually not part of the spec. It is currently unspecified
        // how border and padding should be handled for ruby level container,
        // and suppressing them here make it easier for layout to handle.
        // pyro: a rendered `<legend>` inside `<fieldset>` is blockified at layout time (HTML § 15.3.13)
        // and must preserve its border/padding (WPT `legend-display-rendering`).
        if self_display.is_ruby_level_container()
            && !element.is_some_and(|e| {
                e.is_rendered_legend()
                    || (e.is_html_element()
                        && &**e.local_name() == "button"
                        && self.style.pseudo.is_none())
            })
        {
            self.style.reset_border_struct();
            self.style.reset_padding_struct();
        }

        // Force bidi isolation on all internal ruby boxes and ruby container
        // per spec https://drafts.csswg.org/css-ruby-1/#bidi
        // (pyro: kept gecko-only because Chrome leaves `ruby` and `rt` `unicode-bidi: normal`.)
        #[cfg(feature = "gecko")]
        if self_display.is_ruby_type() {
            use crate::properties::longhands::unicode_bidi::computed_value::T as UnicodeBidi;
            let new_value = match *self.style.get_text().get_unicode_bidi() {
                UnicodeBidi::Normal | UnicodeBidi::Embed => Some(UnicodeBidi::Isolate),
                UnicodeBidi::BidiOverride => Some(UnicodeBidi::IsolateOverride),
                _ => None,
            };
            if let Some(new_value) = new_value {
                self.style.mutate_text().set_unicode_bidi(new_value);
            }
        }
    }

    fn enforce_link_underline(&mut self) {
        use crate::values::computed::{Color, TextDecorationLine, TextDecorationStyle};

        let text_style = self.style.get_text();
        let old_line = *text_style.get_text_decoration_line();
        let needs_adjustment = !old_line.intersects(TextDecorationLine::UNDERLINE)
            || text_style.get_text_decoration_style() != &TextDecorationStyle::Solid
            || text_style.get_text_decoration_color() != &Color::CurrentColor;
        if !needs_adjustment {
            return;
        }

        let text_style = self.style.mutate_text();
        // Preserve any existing flags that could be mixed with underline.
        let new_line = (old_line & TextDecorationLine::MIXED_FLAGS) | TextDecorationLine::UNDERLINE;
        text_style.set_text_decoration_line(new_line);
        text_style.set_text_decoration_color(Color::CurrentColor);
        text_style.set_text_decoration_style(TextDecorationStyle::Solid);
    }

    /// Sets or unset the RELEVANT_LINK_VISITED flag if we're a link (note that it's otherwise
    /// propagated via flag inheritance), and enforces underlines if configured to do so.
    fn adjust_for_links<E>(&mut self, element: Option<E>)
    where
        E: TElement,
    {
        if !self.style.has_visited_style() {
            // Not inside a link.
            return;
        }

        let is_link_element = self.style.pseudo.is_none() && element.is_some_and(|e| e.is_link());
        if !is_link_element {
            return;
        }

        if crate::pref!("layout.css.always_underline_links") {
            self.enforce_link_underline();
        }

        if element.unwrap().is_visited_link() {
            self.style
                .add_flags(ComputedValueFlags::IS_RELEVANT_LINK_VISITED);
        } else {
            // Need to remove to handle unvisited link inside visited.
            self.style
                .remove_flags(ComputedValueFlags::IS_RELEVANT_LINK_VISITED);
        }
    }

    /// Resolves "justify-items: legacy" based on the inherited style if needed
    /// to comply with:
    ///
    /// <https://drafts.csswg.org/css-align/#valdef-justify-items-legacy>
    fn adjust_for_justify_items(&mut self) {
        use crate::values::specified::align;
        let justify_items = *self.style.get_position().get_justify_items();
        if justify_items.specified != align::JustifyItems::legacy() {
            return;
        }

        let parent_justify_items = *self.style.get_parent_position().get_justify_items();

        if !parent_justify_items.computed.contains(AlignFlags::LEGACY) {
            return;
        }

        if parent_justify_items.computed == justify_items.computed {
            return;
        }

        self.style
            .mutate_position()
            .set_computed_justify_items(parent_justify_items.computed);
    }

    /// If '-webkit-appearance' is 'menulist' on a <select> element then
    /// the computed value of 'line-height' is 'normal'.
    ///
    /// https://github.com/w3c/csswg-drafts/issues/3257
    fn adjust_for_appearance<E>(&mut self, element: Option<E>)
    where
        E: TElement,
    {
        use crate::properties::longhands::appearance::computed_value::T as Appearance;
        use crate::properties::longhands::line_height::computed_value::T as LineHeight;

        let box_ = self.style.get_box();
        let appearance = match *box_.get_appearance() {
            Appearance::Auto => *box_.get__moz_default_appearance(),
            a => a,
        };

        if appearance == Appearance::Menulist
            || (appearance == Appearance::MenulistButton && *box_.get__moz_default_appearance() == Appearance::Menulist)
        {
            if *self.style.get_font().get_line_height() != LineHeight::normal()
                && self.style.pseudo.is_none()
                && element.is_some_and(|e| e.is_html_element() && e.local_name() == &*atom!("select"))
            {
                self.style
                    .mutate_font()
                    .set_line_height(LineHeight::normal());
            }
        }
        #[cfg(feature = "servo")]
        {
            use crate::values::computed::Display;
            let is_switch = self.style.pseudo.is_none()
                && element.is_some_and(|e| {
                    e.is_html_element()
                        && e.local_name() == &*atom!("input")
                        && TElement::get_attr(&e, &crate::LocalName::from("type"), &crate::Namespace::default())
                            .is_some_and(|t| t.eq_ignore_ascii_case("checkbox"))
                        && TElement::get_attr(&e, &crate::LocalName::from("switch"), &crate::Namespace::default())
                            .is_some()
                });
            if is_switch && appearance != Appearance::None && *self.style.get_box().get_display() == Display::Inline {
                self.style.mutate_box().set_adjusted_display(Display::InlineBlock, false);
            }
        }
    }

    /// A legacy ::marker (i.e. no 'content') without an author-specified 'font-family'
    /// and 'list-style-type:disc|circle|square|disclosure-closed|disclosure-open'
    /// is assigned 'font-family:-moz-bullet-font'. (This is for <ul><li> etc.)
    /// We don't want synthesized italic/bold for this font, so turn that off too.
    /// Likewise for 'letter/word-spacing' -- unless the author specified it then reset
    /// them to their initial value because traditionally we never added such spacing
    /// between a legacy bullet and the list item's content, so we keep that behavior
    /// for web-compat reasons.
    /// We intentionally don't check 'list-style-image' below since we want it to use
    /// the same font as its fallback ('list-style-type') in case it fails to load.
        /// pyro: pyro's UA sheet rounds a button's corners (1px) as Chromium's native look does. A
    /// button whose border or background an author styles loses that look (its appearance
    /// devolves): its corners are square unless an author rounds them (WPT
    /// css-overflow/scroll-markers/scroll-buttons-001: `::scroll-button()`s are buttons).
    #[cfg(feature = "servo")]
    fn adjust_for_author_styled_button<E>(&mut self, element: Option<E>, specified: &LonghandIdSet)
    where
        E: TElement,
    {
        use crate::properties::LonghandId;
        use crate::values::computed::BorderCornerRadius;
        use crate::Zero;
        if !specified.contains_any(LonghandIdSet::border_background_properties()) {
            return;
        }
        let rounded_by_author = [
            LonghandId::BorderTopLeftRadius,
            LonghandId::BorderTopRightRadius,
            LonghandId::BorderBottomRightRadius,
            LonghandId::BorderBottomLeftRadius,
        ]
        .iter()
        .any(|id| specified.contains(*id));
        if rounded_by_author {
            return;
        }
        let is_button = self.style.pseudo.is_some_and(|p| p.is_scroll_button())
            || element.is_some_and(|e| {
                e.is_html_element()
                    && match &**e.local_name() {
                        "button" => true,
                        "input" => TElement::get_attr(&e, &crate::LocalName::from("type"), &crate::Namespace::default())
                            .is_some_and(|t| {
                                t.eq_ignore_ascii_case("button")
                                    || t.eq_ignore_ascii_case("submit")
                                    || t.eq_ignore_ascii_case("reset")
                            }),
                        _ => false,
                    }
            });
        if !is_button {
            return;
        }
        let border = self.style.mutate_border();
        border.set_border_top_left_radius(BorderCornerRadius::zero());
        border.set_border_top_right_radius(BorderCornerRadius::zero());
        border.set_border_bottom_right_radius(BorderCornerRadius::zero());
        border.set_border_bottom_left_radius(BorderCornerRadius::zero());
    }

    /// pyro: the bounds a permission element (`<geolocation>`, `<install>`, `<usermedia>`,
    /// `<camera>`, `<microphone>`: WICG PEPC, tentative) puts on its own style, as Chromium does,
    /// so the control stays legible: `font-weight` at least 200, `font-style` normal or italic,
    /// `word-spacing` within [0, 0.5em], `letter-spacing` within [-0.05em, 0.2em], no inset
    /// `box-shadow`, no negative `outline-offset`, and no horizontal (vertical) padding unless
    /// `width` (`height`) is `auto`. The properties it ignores outright are `!important` in the
    /// UA sheet (WPT html/semantics/permission-element).
    #[cfg(feature = "servo")]
    fn adjust_for_permission_element<E>(&mut self, element: Option<E>)
    where
        E: TElement,
    {
        use crate::values::computed::font::{FontStyle, FontWeight};
        use crate::values::computed::text::GenericLetterSpacing;
        use crate::values::computed::{Length, LengthPercentage, OutlineOffset, Size};
        if self.style.pseudo.is_some() {
            return;
        }
        let is_permission_element = element.is_some_and(|e| {
            e.is_html_element()
                && matches!(&**e.local_name(), "geolocation" | "install" | "usermedia" | "camera" | "microphone")
        });
        if !is_permission_element {
            return;
        }
        let font = self.style.get_font();
        let em = font.font_size.computed_size().px();
        let weight = font.font_weight;
        let font_style = font.font_style;
        let light = weight.value() < 200.;
        let slanted = font_style != FontStyle::NORMAL && font_style != FontStyle::ITALIC;
        if light {
            self.style.set_font_weight(FontWeight::from_float(200.));
        }
        if slanted {
            self.style.set_font_style(FontStyle::NORMAL);
        }
        if light || slanted {
            // The font cache key covers weight and style.
            self.style.mutate_font().compute_font_hash();
        }
        let text = self.style.get_inherited_text();
        let word_spacing = text.word_spacing.to_length().map(|l| l.px());
        let letter_spacing = text.letter_spacing.0.to_length().map(|l| l.px());
        if let Some(px) = word_spacing {
            let clamped = px.max(0.).min(0.5 * em);
            if clamped != px {
                self.style.set_word_spacing(LengthPercentage::new_length(Length::new(clamped)));
            }
        }
        if let Some(px) = letter_spacing {
            let clamped = px.max(-0.05 * em).min(0.2 * em);
            if clamped != px {
                self.style.set_letter_spacing(GenericLetterSpacing(LengthPercentage::new_length(Length::new(clamped))));
            }
        }
        let initial = self.style.default_style();
        if self.style.get_effects().box_shadow.0.iter().any(|shadow| shadow.inset) {
            self.style.mutate_effects().reset_box_shadow(initial.get_effects());
        }
        let negative_offset = match self.style.get_outline().outline_offset {
            OutlineOffset::Length(length) => length.px() < 0.,
            OutlineOffset::Inset => true,
        };
        if negative_offset {
            self.style.set_outline_offset(OutlineOffset::Length(Length::new(0.)));
        }
        let position = self.style.get_position();
        let (width_auto, height_auto) = (matches!(position.width, Size::Auto), matches!(position.height, Size::Auto));
        if !width_auto {
            let padding = self.style.mutate_padding();
            padding.reset_padding_left(initial.get_padding());
            padding.reset_padding_right(initial.get_padding());
        }
        if !height_auto {
            let padding = self.style.mutate_padding();
            padding.reset_padding_top(initial.get_padding());
            padding.reset_padding_bottom(initial.get_padding());
        }
        // What padding is left (width or height `auto`): the left and top at most 5em and 1em,
        // the right and bottom copies of them, and the height between one and three lines
        // (`min-height` at least 1em, `max-height` at most 3em, the first not above the second).
        // The widths are bounded by the label (`min-width` fits it): a bound that needs the
        // laid-out text, which the style cannot see.
        use crate::values::computed::NonNegativeLengthPercentage;
        use crate::values::generics::length::GenericMaxSize;
        use crate::values::generics::NonNegative;
        let one_em = Length::new(em);
        let (max_left, max_top) = (Length::new(5. * em), one_em);
        let clamp = |value: &NonNegativeLengthPercentage, max: Length| -> NonNegativeLengthPercentage {
            // (A percentage or `calc()` that is not a length: the bound itself, the safe side.)
            let px = value.0.to_length().map_or(max.px(), |l| l.px());
            NonNegative(LengthPercentage::new_length(Length::new(px.max(0.).min(max.px()))))
        };
        if width_auto {
            let padding = self.style.mutate_padding();
            let left = clamp(&padding.padding_left, max_left);
            padding.set_padding_left(left.clone());
            padding.set_padding_right(left);
        }
        if height_auto {
            let padding = self.style.mutate_padding();
            let top = clamp(&padding.padding_top, max_top);
            padding.set_padding_top(top.clone());
            padding.set_padding_bottom(top);
        }
        let position = self.style.get_position();
        let line = |size: &Size, default: f32| match size {
            Size::LengthPercentage(lp) => lp.0.to_length().map_or(default, |l| l.px()),
            _ => default,
        };
        let min_px = line(&position.min_height, 0.).max(em).min(3. * em);
        let max_px = match &position.max_height {
            GenericMaxSize::LengthPercentage(lp) => lp.0.to_length().map_or(3. * em, |l| l.px()),
            _ => 3. * em,
        }
        .min(3. * em)
        .max(min_px);
        let pos = self.style.mutate_position();
        pos.set_min_height(Size::LengthPercentage(NonNegative(LengthPercentage::new_calc_length(min_px))));
        pos.set_max_height(GenericMaxSize::LengthPercentage(NonNegative(LengthPercentage::new_calc_length(max_px))));
        let min_w_override = match &pos.min_width {
            Size::LengthPercentage(lp) => Some(lp.0.to_length().is_some_and(|l| l.px() <= 3. * em)),
            Size::FitContent | Size::CalcSizeFitContent(_) => None,
            _ => Some(true),
        };
        if let Some(small) = min_w_override {
            pos.set_min_width(if small {
                Size::FitContent
            } else {
                Size::CalcSizeFitContent(NonNegative(LengthPercentage::new_percent(
                    crate::values::computed::Percentage(3.0),
                )))
            });
        }
        let max_w_override = match &pos.max_width {
            GenericMaxSize::LengthPercentage(lp) => Some(lp.0.to_length().is_some_and(|l| l.px() <= 3. * em)),
            GenericMaxSize::FitContent => None,
            GenericMaxSize::Calculation(b) if matches!(b.as_ref(), Size::CalcSizeFitContent(_)) => None,
            _ => Some(false),
        };
        if let Some(small) = max_w_override {
            pos.set_max_width(if small {
                GenericMaxSize::FitContent
            } else {
                GenericMaxSize::Calculation(Box::new(Size::CalcSizeFitContent(NonNegative(
                    LengthPercentage::new_percent(crate::values::computed::Percentage(3.0)),
                ))))
            });
        }
        // Clamp border widths to at most 1em (WICG PEPC bounded-sizes-reftest).
        let border = self.style.get_border();
        let bw = [
            border.border_top_width.0.to_f32_px(),
            border.border_right_width.0.to_f32_px(),
            border.border_bottom_width.0.to_f32_px(),
            border.border_left_width.0.to_f32_px(),
        ];
        if bw.iter().any(|&w| w > em) {
            let max_bw = crate::values::computed::BorderSideWidth(app_units::Au::from_f32_px(em));
            let b = self.style.mutate_border();
            if bw[0] > em {
                b.set_border_top_width(max_bw.clone());
            }
            if bw[1] > em {
                b.set_border_right_width(max_bw.clone());
            }
            if bw[2] > em {
                b.set_border_bottom_width(max_bw.clone());
            }
            if bw[3] > em {
                b.set_border_left_width(max_bw);
            }
        }
    }

    /// pyro: a `::scroll-marker-group` contains its layout always, and its size unless it is
    /// absolutely positioned, whatever its `contain` says (CSS Overflow 5 recommends the UA rule
    /// `::scroll-marker-group { contain: size !important }`; Chromium contains its layout too and
    /// lets an absolutely positioned group size to its markers: WPT css-overflow/scroll-markers
    /// scroll-marker-007..009, scroll-marker-group-016).
    #[cfg(feature = "servo")]
    fn adjust_for_scroll_marker_group(&mut self) {
        use crate::selector_parser::PseudoElement;
        use crate::values::specified::box_::Contain;
        if !self.style.pseudo.is_some_and(|p| *p == PseudoElement::ScrollMarkerGroup) {
            return;
        }
        let mut contain = self.style.get_box().slow_clone_contain() | Contain::LAYOUT;
        if !self.style.get_box().slow_clone_position().is_absolutely_positioned() {
            contain |= Contain::SIZE;
        }
        self.style.mutate_box().set_contain(contain);
    }

    /// pyro: outside `::marker` pseudo-elements are block containers (`inline-block`), while
    /// inside `::marker` pseudo-elements remain `inline` (CSS Lists 3 § 3.1; WPT css-pseudo
    /// `marker-display-computed`).
    #[cfg(feature = "servo")]
    fn adjust_for_marker_display(&mut self) {
        use crate::computed_values::list_style_position::T as ListStylePosition;
        use crate::selector_parser::PseudoElement;
        if !self.style.pseudo.is_some_and(|p| *p == PseudoElement::Marker) {
            return;
        }
        if self.style.get_box().slow_clone_display().is_none() {
            return;
        }
        if self.style.get_parent_box().slow_clone_display().is_list_item()
            && self.style.get_parent_list().slow_clone_list_style_position() == ListStylePosition::Outside
        {
            self.style.mutate_box().set_display(Display::InlineBlock);
        }
    }

    #[cfg(feature = "gecko")]
    fn adjust_for_marker_pseudo(&mut self, author_or_user_specified_properties: &LonghandIdSet) {
        use crate::values::computed::counters::Content;
        use crate::values::computed::font::{FontFamily, FontSynthesis, FontSynthesisStyle};
        use crate::values::computed::text::{LetterSpacing, WordSpacing};

        let is_legacy_marker = self.style.pseudo.is_some_and(|p| p.is_marker())
            && self.style.get_list().get_list_style_type().is_bullet()
            && matches!(self.style.get_counters().get_content(), Content::Normal);
        if !is_legacy_marker {
            return;
        }
        if !author_or_user_specified_properties.contains(LonghandId::FontFamily) {
            self.style
                .mutate_font()
                .set_font_family(FontFamily::moz_bullet().clone());

            // FIXME(mats): We can remove this if support for font-synthesis is added to @font-face rules.
            // Then we can add it to the @font-face rule in html.css instead.
            // https://github.com/w3c/csswg-drafts/issues/6081
            if !author_or_user_specified_properties.contains(LonghandId::FontSynthesisWeight) {
                self.style
                    .mutate_font()
                    .set_font_synthesis_weight(FontSynthesis::None);
            }
            if !author_or_user_specified_properties.contains(LonghandId::FontSynthesisStyle) {
                self.style
                    .mutate_font()
                    .set_font_synthesis_style(FontSynthesisStyle::None);
            }
        }
        if !author_or_user_specified_properties.contains(LonghandId::LetterSpacing) {
            self.style
                .mutate_inherited_text()
                .set_letter_spacing(LetterSpacing::normal());
        }
        if !author_or_user_specified_properties.contains(LonghandId::WordSpacing) {
            self.style
                .mutate_inherited_text()
                .set_word_spacing(WordSpacing::normal());
        }
    }

    /// Performs adjustments for position-try-fallbacks. The properties that need adjustments here
    /// are luckily not affected by previous adjustments nor by other computed-value-time effects,
    /// so we can just perform them here.
    ///
    /// NOTE(emilio): If we ever perform the interleaving dance, this could / should probably move
    /// around to the specific properties' to_computed_value implementations, but that seems
    /// overkill for now.
    fn adjust_for_try_tactic(&mut self, tactic: &PositionTryFallbacksTryTactic) {
        debug_assert!(!tactic.is_empty());
        // TODO: This is supposed to use the containing block's WM (bug 1995256).
        let wm = self.style.writing_mode;
        // TODO: Flip inset / margin / sizes percentages and anchor lookup sides as necessary.
        for tactic in tactic.iter() {
            use PositionTryFallbacksTryTacticKeyword::*;
            match tactic {
                FlipBlock => {
                    self.flip_self_alignment(/* block = */ true);
                    self.flip_insets_and_margins(/* horizontal = */ wm.is_vertical());
                },
                FlipInline => {
                    self.flip_self_alignment(/* block = */ false);
                    self.flip_insets_and_margins(/* horizontal = */ wm.is_horizontal());
                },
                FlipX => {
                    self.flip_self_alignment(/* block = */ wm.is_vertical());
                    self.flip_insets_and_margins(/* horizontal = */ true);
                },
                FlipY => {
                    self.flip_self_alignment(/* block = */ wm.is_horizontal());
                    self.flip_insets_and_margins(/* horizontal = */ false);
                },
                FlipStart => {
                    self.flip_start();
                },
            }
            self.apply_position_area_tactic(*tactic);
        }
    }

    fn apply_position_area_tactic(&mut self, tactic: PositionTryFallbacksTryTacticKeyword) {
        let pos = self.style.get_position();
        let old = *pos.get_position_area();
        let wm = self.style.writing_mode;
        let new = old.with_tactic(wm, tactic);
        if new == old {
            return;
        }
        let pos = self.style.mutate_position();
        pos.set_position_area(new);
    }

    // TODO: Could avoid some clones here and below.
    fn swap_insets(&mut self, a_side: PhysicalSide, b_side: PhysicalSide) {
        debug_assert_ne!(a_side, b_side);
        let pos = self.style.mutate_position();
        let mut a = pos.get_inset(a_side).clone();
        a.try_tactic_adjustment(a_side, b_side);
        let mut b = pos.get_inset(b_side).clone();
        b.try_tactic_adjustment(b_side, a_side);
        pos.set_inset(a_side, b);
        pos.set_inset(b_side, a);
    }

    fn swap_margins(&mut self, a_side: PhysicalSide, b_side: PhysicalSide) {
        debug_assert_ne!(a_side, b_side);
        let margin = self.style.get_margin();
        let mut a = margin.get_margin(a_side).clone();
        a.try_tactic_adjustment(a_side, b_side);
        let mut b = margin.get_margin(b_side).clone();
        b.try_tactic_adjustment(b_side, a_side);
        let margin = self.style.mutate_margin();
        margin.set_margin(a_side, b);
        margin.set_margin(b_side, a);
    }

    fn swap_sizes(&mut self, block_start: PhysicalSide, inline_start: PhysicalSide) {
        let pos = self.style.mutate_position();
        let mut min_width = pos.slow_clone_min_width();
        min_width.try_tactic_adjustment(inline_start, block_start);
        let mut max_width = pos.slow_clone_max_width();
        max_width.try_tactic_adjustment(inline_start, block_start);
        let mut width = pos.slow_clone_width();
        width.try_tactic_adjustment(inline_start, block_start);

        let mut min_height = pos.slow_clone_min_height();
        min_height.try_tactic_adjustment(block_start, inline_start);
        let mut max_height = pos.slow_clone_max_height();
        max_height.try_tactic_adjustment(block_start, inline_start);
        let mut height = pos.slow_clone_height();
        height.try_tactic_adjustment(block_start, inline_start);

        let pos = self.style.mutate_position();
        pos.set_width(height);
        pos.set_height(width);
        pos.set_max_width(max_height);
        pos.set_max_height(max_width);
        pos.set_min_width(min_height);
        pos.set_min_height(min_width);
    }

    fn flip_start(&mut self) {
        let wm = self.style.writing_mode;
        let bs = wm.block_start_physical_side();
        let is = wm.inline_start_physical_side();
        let be = wm.block_end_physical_side();
        let ie = wm.inline_end_physical_side();
        self.swap_sizes(bs, is);
        self.swap_insets(bs, is);
        self.swap_insets(ie, be);
        self.swap_margins(bs, is);
        self.swap_margins(ie, be);
        self.flip_alignment_start();
    }

    fn flip_insets_and_margins(&mut self, horizontal: bool) {
        if horizontal {
            self.swap_insets(PhysicalSide::Left, PhysicalSide::Right);
            self.swap_margins(PhysicalSide::Left, PhysicalSide::Right);
        } else {
            self.swap_insets(PhysicalSide::Top, PhysicalSide::Bottom);
            self.swap_margins(PhysicalSide::Top, PhysicalSide::Bottom);
        }
    }

    fn flip_alignment_start(&mut self) {
        let pos = self.style.get_position();
        let align = *pos.get_align_self();
        let mut justify = *pos.get_justify_self();
        if align == justify {
            return;
        }

        // Fix-up potential justify-self: {left, right} values which might end up as alignment
        // values.
        if matches!(justify.value(), AlignFlags::LEFT | AlignFlags::RIGHT) {
            let left = justify.value() == AlignFlags::LEFT;
            let ltr = self.style.writing_mode.is_bidi_ltr();
            justify = justify.with_value(if left == ltr {
                AlignFlags::SELF_START
            } else {
                AlignFlags::SELF_END
            });
        }

        let pos = self.style.mutate_position();
        pos.set_align_self(justify);
        pos.set_justify_self(align);
    }

    fn flip_self_alignment(&mut self, block: bool) {
        let pos = self.style.get_position();
        let cur = if block {
            *pos.get_align_self()
        } else {
            *pos.get_justify_self()
        };
        let flipped = cur.flip_position();
        if flipped == cur {
            return;
        }
        let pos = self.style.mutate_position();
        if block {
            pos.set_align_self(flipped);
        } else {
            pos.set_justify_self(flipped);
        }
    }

    /// pyro: `backface-visibility: hidden` on an element participating in a 3D rendering context
    /// (its layout parent `preserve-3d`) makes it the containing block of its absolutely and
    /// fixed positioned descendants, as in Chromium (WPT css-transforms
    /// `backface-visibility-hidden-003`, `-004`): marked as `will-change` of such a property
    /// marks it (`WillChangeBits::FIXPOS_CB_NON_SVG`), which every containing block check reads.
    /// Not on a non-atomic inline box, to which `backface-visibility` does not apply.
    #[cfg(feature = "servo")]
    fn adjust_for_backface_in_3d_context(&mut self, layout_parent_style: &ComputedValues) {
        use crate::computed_values::backface_visibility::T as BackfaceVisibility;
        use crate::computed_values::transform_style::T as TransformStyle;
        use crate::values::specified::box_::WillChangeBits;
        let box_style = self.style.get_box();
        if box_style.backface_visibility != BackfaceVisibility::Hidden
            || layout_parent_style.get_box().transform_style != TransformStyle::Preserve3d
            || box_style.will_change.bits.contains(WillChangeBits::FIXPOS_CB_NON_SVG)
        {
            return;
        }
        let display = *box_style.get_display();
        if display.is_none() || display.is_contents() || display.is_inline_flow() {
            return;
        }
        self.style.mutate_box().will_change.bits |= WillChangeBits::FIXPOS_CB_NON_SVG;
    }

    /// Adjusts the style to account for various fixups that don't fit naturally into the cascade.
    #[allow(unused_variables)]
    pub fn adjust<E>(
        &mut self,
        layout_parent_style: &ComputedValues,
        element: Option<E>,
        try_tactic: &PositionTryFallbacksTryTactic,
        author_or_user_specified_properties: &LonghandIdSet,
    ) where
        E: TElement,
    {
        if cfg!(debug_assertions)
            && let Some(e) = element
            && let Some(p) = e.implemented_pseudo_element()
        {
            // It'd be nice to assert `self.style.pseudo == Some(&pseudo)`,
            // but we do resolve ::-moz-list pseudos on ::before / ::after
            // content, sigh.
            debug_assert!(
                self.style.pseudo.is_some(),
                "Someone really messed up (no pseudo style for {e:?}, {p:?})"
            );
        }
        // FIXME(emilio): The apply_declarations callsite in Servo's
        // animation, and the font stuff for Gecko
        // (Stylist::compute_for_declarations) should pass an element to
        // cascade(), then we can make this assertion hold everywhere.
        // debug_assert!(
        //     element.is_some() || self.style.pseudo.is_some(),
        //     "Should always have an element around for non-pseudo styles"
        // );

        #[cfg(feature = "servo")]
        {
            self.adjust_for_webkit_box(element);
            self.adjust_for_webkit_box_child(layout_parent_style);
        }
        self.adjust_for_links(element);
        // pyro: the colours of a visited link come from its visited style (only the
        // visited-dependent properties; `StyleBuilder::pyro_take_visited_dependent`).
        #[cfg(feature = "servo")]
        if self.style.flags.get().contains(ComputedValueFlags::IS_RELEVANT_LINK_VISITED) {
            if let Some(visited) = self.style.visited_style.clone() {
                self.style.pyro_take_visited_dependent(&visited);
            }
        }
        self.adjust_for_prohibited_display_contents(element);
        #[cfg(feature = "gecko")]
        {
            self.adjust_for_fieldset_content();
            self.adjust_for_text_control_editing_root();
        }
        self.adjust_for_top_layer();
        #[cfg(feature = "servo")]
        self.adjust_for_math_float(element);
        #[cfg(feature = "servo")]
        if self.style.get_box().get_display().is_pyro_math()
            && (!element.is_some_and(|e| e.is_mathml_element()) || self.style.pseudo.is_some())
        {
            let d = self.style.get_box().get_display().without_math();
            self.style.mutate_box().set_display(d);
        }
        self.blockify_if_necessary(layout_parent_style, element);
        #[cfg(feature = "gecko")]
        self.adjust_for_webkit_line_clamp();
        self.adjust_for_position();
        self.adjust_for_overflow();
        #[cfg(feature = "gecko")]
        {
            self.adjust_for_contain();
            self.adjust_for_contain_intrinsic_size();
        }
        #[cfg(feature = "servo")]
        self.adjust_for_contain_intrinsic_size();
        self.adjust_for_justify_items();
        self.adjust_for_table_text_align();
        #[cfg(feature = "servo")]
        self.adjust_for_text_combine_upright(layout_parent_style);
        self.adjust_for_writing_mode(layout_parent_style);
        self.adjust_for_ruby(element);
        self.adjust_for_appearance(element);
        #[cfg(feature = "gecko")]
        self.adjust_for_marker_pseudo(author_or_user_specified_properties);
        #[cfg(feature = "servo")]
        {
            self.adjust_for_marker_display();
            self.adjust_for_scroll_marker_group();
            self.adjust_for_author_styled_button(element, author_or_user_specified_properties);
            self.adjust_for_permission_element(element);
            self.adjust_for_backface_in_3d_context(layout_parent_style);
        }
        if !try_tactic.is_empty() {
            self.adjust_for_try_tactic(try_tactic);
        }
        self.set_bits();
    }
}
