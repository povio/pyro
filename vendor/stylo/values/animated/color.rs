/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Animated types for CSS colors.

use style_traits::owned_slice::OwnedSlice;

use crate::color::AbsoluteColor;
use crate::color::mix::ColorInterpolationMethod;
use crate::values::animated::{Animate, Procedure, ToAnimatedZero};
use crate::values::computed::Percentage;
use crate::values::distance::{ComputeSquaredDistance, SquaredDistance};
use crate::values::generics::Optional;
use crate::values::generics::color::{
    ColorMixFlags, GenericColor, GenericColorMix, GenericColorMixItem,
};

impl Animate for AbsoluteColor {
    #[inline]
    fn animate(&self, other: &Self, procedure: Procedure) -> Result<Self, ()> {
        use crate::color::mix;

        let (left_weight, right_weight) = procedure.weights();

        // pyro: the alpha of a legacy `rgb()` colour is held in eight bits (Chrome: `rgba(0, 0, 255, 0.5)`
        // is 128/255), so the premultiplied mix rounds as Chrome's does (WPT css-backgrounds
        // animations/background-color-interpolation `currentcolor` to `rgba(0, 255, 0, 0.75)` at 0.75).
        let eight_bit = |color: &AbsoluteColor| {
            let mut color = *color;
            if color.color_space == crate::color::ColorSpace::Srgb && color.is_legacy_syntax() {
                color.alpha = (color.alpha * 255.0).round() / 255.0;
            }
            color
        };
        let (this, that) = (eight_bit(self), eight_bit(other));

        Ok(mix::mix_many(
            ColorInterpolationMethod::best_interpolation_between(self, other),
            [
                mix::ColorMixItem::new(this, left_weight),
                mix::ColorMixItem::new(that, right_weight),
            ],
            ColorMixFlags::empty(),
        ))
    }
}

impl ComputeSquaredDistance for AbsoluteColor {
    #[inline]
    fn compute_squared_distance(&self, other: &Self) -> Result<SquaredDistance, ()> {
        let start = [
            self.alpha,
            self.components.0 * self.alpha,
            self.components.1 * self.alpha,
            self.components.2 * self.alpha,
        ];
        let end = [
            other.alpha,
            other.components.0 * other.alpha,
            other.components.1 * other.alpha,
            other.components.2 * other.alpha,
        ];
        start
            .iter()
            .zip(&end)
            .map(|(this, other)| this.compute_squared_distance(other))
            .sum()
    }
}

/// An animated value for `<color>`.
pub type Color = GenericColor<Percentage>;

impl crate::values::animated::ToAnimatedValue for crate::values::computed::color::OutlineColor {
    type AnimatedValue = Self;

    fn to_animated_value(self, context: &crate::values::animated::Context) -> Self {
        use crate::values::generics::color::{GenericColorOrAuto, GenericOutlineColor};
        use crate::values::specified::OutlineStyle;
        match self.0 {
            GenericColorOrAuto::Auto if !matches!(context.style.get_outline().outline_style, OutlineStyle::Auto) => {
                GenericOutlineColor(GenericColorOrAuto::Color(Color::currentcolor()))
            },
            _ => self,
        }
    }

    fn from_animated_value(animated: Self) -> Self { animated }
}

/// An animated value for `<color-mix>`.
pub type ColorMix = GenericColorMix<Color, Percentage>;

impl Animate for Color {
    #[inline]
    fn animate(&self, other: &Self, procedure: Procedure) -> Result<Self, ()> {
        // pyro: two absolute colors mix now, at the weights' f64 precision (a mix's percentages
        // are f32, whose `(1 - p, p)` cancel at a large extrapolated progress such as 2^31), as
        // the mix of the color-mix() below gives them (in the animation space).
        if let (Self::Absolute(left), Self::Absolute(right)) = (self, other) {
            return Ok(Self::Absolute(left.animate(right, procedure)?));
        }
        let (left_weight, right_weight) = procedure.weights();

        Ok(Self::from_color_mix(ColorMix {
            interpolation: ColorInterpolationMethod::default(),
            items: OwnedSlice::from_slice(&[
                GenericColorMixItem {
                    color: self.clone(),
                    percentage: Optional::Some(Percentage(left_weight as f32)),
                },
                GenericColorMixItem {
                    color: other.clone(),
                    percentage: Optional::Some(Percentage(right_weight as f32)),
                },
            ]),
            // See https://github.com/w3c/csswg-drafts/issues/7324
            flags: ColorMixFlags::ANIMATION_SPACE,
        }))
    }
}

impl ComputeSquaredDistance for Color {
    #[inline]
    fn compute_squared_distance(&self, other: &Self) -> Result<SquaredDistance, ()> {
        let current_color = AbsoluteColor::TRANSPARENT_BLACK;
        self.resolve_to_absolute(&current_color)
            .compute_squared_distance(&other.resolve_to_absolute(&current_color))
    }
}

impl ToAnimatedZero for Color {
    #[inline]
    fn to_animated_zero(&self) -> Result<Self, ()> {
        Ok(Color::Absolute(AbsoluteColor::TRANSPARENT_BLACK))
    }
}
