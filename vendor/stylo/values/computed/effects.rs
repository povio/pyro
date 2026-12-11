/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Computed types for CSS values related to effects.

use crate::Zero;
use crate::derives::*;
use crate::values::computed::color::Color;
use crate::values::computed::length::{Length, NonNegativeLength};
use crate::values::computed::url::ComputedUrl;
use crate::values::computed::{Angle, Number};
use crate::values::generics::effects::BoxShadow as GenericBoxShadow;
use crate::values::generics::effects::Filter as GenericFilter;
use crate::values::generics::effects::SimpleShadow as GenericSimpleShadow;
pub use crate::values::specified::effects::{Blend, BoxShadowPosition};
use std::fmt::{self, Write};
use style_traits::{CssWriter, ToCss};

/// A computed value for a single shadow of the `box-shadow` property.
pub type BoxShadow = GenericBoxShadow<Color, Length, NonNegativeLength, Length>;

/// A computed value for a single `filter`. (pyro: a `url()` in servo too.)
pub type Filter = GenericFilter<Angle, Number, Length, SimpleShadow, ComputedUrl>;

/// A computed value for the `drop-shadow()` filter.
pub type SimpleShadow = GenericSimpleShadow<Color, Length, NonNegativeLength>;

/// Computed value for a single item of `box-shadow-offset`.
#[derive(
    Animate,
    Clone,
    ComputeSquaredDistance,
    Copy,
    Debug,
    Deserialize,
    MallocSizeOf,
    PartialEq,
    Serialize,
    ToAnimatedValue,
    ToAnimatedZero,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[typed(todo_derive_fields)]
#[repr(C)]
pub struct BoxShadowOffset {
    /// Horizontal offset.
    pub x: Length,
    /// Vertical offset.
    pub y: Length,
}

impl BoxShadowOffset {
    /// Initial `0px 0px` (`0px`) offset.
    pub fn zero() -> Self {
        Self {
            x: Length::zero(),
            y: Length::zero(),
        }
    }
}

impl ToCss for BoxShadowOffset {
    fn to_css<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: Write,
    {
        self.x.to_css(dest)?;
        if self.x != self.y {
            dest.write_char(' ')?;
            self.y.to_css(dest)?;
        }
        Ok(())
    }
}
