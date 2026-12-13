/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Specified types for box properties.

use crate::derives::*;
pub use crate::logical_geometry::WritingModeProperty;
use crate::parser::{Parse, ParserContext};
use crate::properties::{LonghandId, PropertyDeclarationId, PropertyId};
pub use crate::typed_om::{KeywordValue, ToTyped, TypedValue};
use crate::values::CustomIdent;
use crate::values::generics::box_::{
    BaselineShiftKeyword, BlockEllipsis, GenericBaselineShift,
    GenericContainIntrinsicSize, GenericLineClamp, GenericMaxLinesProp, GenericOverflowClipMargin,
    GenericPerspective, GenericScrollbarInset, MaxLines, OverflowClipMarginBox,
};
use crate::values::specified::length::{Length, LengthPercentage, NonNegativeLength};
use crate::values::specified::{AllowQuirks, NonNegativeNumberOrPercentage, PositiveInteger};
use cssparser::Parser;
use num_traits::FromPrimitive;
use std::fmt::{self, Write};
use style_traits::{CssWriter, KeywordsCollectFn, ParseError /*CssString*/};
use style_traits::{SpecifiedValueInfo, StyleParseErrorKind, ToCss};
use thin_vec::ThinVec;

#[inline]
fn appearance_base_enabled(_context: &ParserContext) -> bool {
    crate::pref!("layout.css.appearance-base.enabled")
}

#[inline]
fn appearance_base_select_enabled(_context: &ParserContext) -> bool {
    crate::pref!("dom.select.customizable_select.enabled")
}

#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    MallocSizeOf,
    PartialEq,
    Parse,
    ToCss,
    SpecifiedValueInfo,
    ToComputedValue,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[css(bitflags(
    single = "none",
    mixed = "block,block-start,block-end",
    overlapping_bits
))]
#[repr(C)]
/// Specified value of the `margin-trim` property, which trims the margins of a
/// container's children where they meet the container's edges.
/// https://drafts.csswg.org/css-box-4/#propdef-margin-trim
/// Pending https://github.com/w3c/csswg-drafts/issues/13731, we're only targetting block
/// trimming for now and skipping `inline-start` and `inline-end`
pub struct MarginTrim(u8);
bitflags! {
    impl MarginTrim: u8 {
        /// `none` variant, no margins are trimmed.
        const NONE = 0;
        /// Trim the block-start margin of the first child.
        const BLOCK_START = 1 << 0;
        /// Trim the block-end margin of the last child.
        const BLOCK_END = 1 << 1;
        /// `block` shorthand: both block-axis margins.
        const BLOCK = MarginTrim::BLOCK_START.bits() | MarginTrim::BLOCK_END.bits();
    }
}

/// The specified value of `overflow-clip-margin`.
/// pyro: any length, as Blink takes it (a negative one moves the clip edge inwards; WPT
/// `overflow-clip-margin-016`, `-017`), where the specification has `<length [0,∞]>`.
pub type OverflowClipMargin = GenericOverflowClipMargin<Length>;

impl Parse for OverflowClipMargin {
    // <visual-box> || <length>
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        use crate::Zero;
        let mut offset = None;
        let mut visual_box = None;
        loop {
            if offset.is_none() {
                offset = input.try_parse(|i| Length::parse(context, i)).ok();
            }
            if visual_box.is_none() {
                visual_box = input.try_parse(OverflowClipMarginBox::parse).ok();
                if visual_box.is_some() {
                    continue;
                }
            }
            break;
        }
        if offset.is_none() && visual_box.is_none() {
            return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
        }
        Ok(Self {
            offset: offset.unwrap_or_else(Length::zero),
            visual_box: visual_box.unwrap_or(OverflowClipMarginBox::PaddingBox),
        })
    }
}

/// The specified value of `-moz-scrollbar-inset-block` / `-inline`.
pub type ScrollbarInset = GenericScrollbarInset<NonNegativeLength>;

impl Parse for ScrollbarInset {
    // <length>{1,2}
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        let start = NonNegativeLength::parse(context, input)?;
        let end = input
            .try_parse(|i| NonNegativeLength::parse(context, i))
            .unwrap_or_else(|_| start.clone());
        Ok(Self { start, end })
    }
}

#[inline]
fn is_display_grid_lanes_enabled() -> bool {
    static_prefs::pref!("layout.css.display-grid-lanes.enabled")
}

/// Defines an element’s display type, which consists of
/// the two basic qualities of how an element generates boxes
/// <https://drafts.csswg.org/css-display/#propdef-display>
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Eq, FromPrimitive, Hash, MallocSizeOf, PartialEq, ToCss, ToShmem)]
#[repr(u8)]
pub enum DisplayOutside {
    None = 0,
    Inline,
    Block,
    TableCaption,
    InternalTable,
    #[cfg(feature = "gecko")]
    InternalRuby,
}

#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Eq, FromPrimitive, Hash, MallocSizeOf, PartialEq, ToCss, ToShmem)]
#[repr(u8)]
pub enum DisplayInside {
    None = 0,
    Contents,
    Flow,
    FlowRoot,
    Flex,
    Grid,
    GridLanes,
    Layout,
    Table,
    TableRowGroup,
    TableColumn,
    TableColumnGroup,
    TableHeaderGroup,
    TableFooterGroup,
    TableRow,
    TableCell,
    #[cfg(feature = "gecko")]
    Ruby,
    #[cfg(feature = "gecko")]
    RubyBase,
    #[cfg(feature = "gecko")]
    RubyBaseContainer,
    #[cfg(feature = "gecko")]
    RubyText,
    #[cfg(feature = "gecko")]
    RubyTextContainer,
    /// pyro: parsed by the servo engine too; never a computed value there
    /// (`StyleAdjuster::adjust_for_webkit_box`).
    WebkitBox,
}

impl DisplayInside {
    fn is_valid_for_list_item(self) -> bool {
        match self {
            DisplayInside::Flow => true,
            // pyro: `flow-root list-item` in servo too (CSS Display 3; Blink parses it).
            DisplayInside::FlowRoot => true,
            _ => false,
        }
    }

    /// https://drafts.csswg.org/css-display/#inside-model:
    ///     If <display-outside> is omitted, the element’s outside display type defaults to block
    ///     — except for ruby, which defaults to inline.
    fn default_display_outside(self) -> DisplayOutside {
        match self {
            #[cfg(feature = "gecko")]
            DisplayInside::Ruby => DisplayOutside::Inline,
            _ => DisplayOutside::Block,
        }
    }
}

/// pyro: interned custom layout names for `display: layout(<ident>)` so `Display` stays `Copy`.
fn layout_name_table() -> &'static std::sync::RwLock<(Vec<&'static str>, std::collections::HashMap<&'static str, u16>)> {
    use std::collections::HashMap;
    use std::sync::{OnceLock, RwLock};
    static NAMES: OnceLock<RwLock<(Vec<&'static str>, HashMap<&'static str, u16>)>> = OnceLock::new();
    NAMES.get_or_init(|| RwLock::new((Vec::new(), HashMap::new())))
}

fn intern_layout_name(name: &str) -> u16 {
    let lock = layout_name_table();
    if let Ok(guard) = lock.read() {
        if let Some(&id) = guard.1.get(name) {
            return id;
        }
    }
    if let Ok(mut guard) = lock.write() {
        if let Some(&id) = guard.1.get(name) {
            return id;
        }
        if guard.0.len() >= u16::MAX as usize {
            return 0;
        }
        let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
        let id = (guard.0.len() + 1) as u16;
        guard.0.push(leaked);
        guard.1.insert(leaked, id);
        return id;
    }
    0
}

fn lookup_layout_name(id: u16) -> Option<&'static str> {
    if id == 0 {
        return None;
    }
    layout_name_table().read().ok()?.0.get((id - 1) as usize).copied()
}

#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    PartialEq,
    ToAnimatedValue,
    ToComputedValue,
    ToResolvedValue,
    ToShmem,
)]
#[repr(C)]
pub struct Display(u32);

/// Gecko-only impl block for Display (shared stuff later in this file):
#[allow(missing_docs)]
#[allow(non_upper_case_globals)]
impl Display {
    // Our u32 bits are used as follows: [16-bit layout name id] LOOOOOOOIIIIIIII
    pub const LAYOUT_NAME_MASK: u32 = 0xFFFF_0000;
    pub const LAYOUT_NAME_SHIFT: u32 = 16;
    pub const LIST_ITEM_MASK: u32 = 0b1000000000000000;
    pub const OUTSIDE_MASK: u32 = 0b0000111100000000;
    pub const INSIDE_MASK: u32 = 0b0000000001111111;
    /// pyro: `display: math` / `block math` (MathML Core): `inline flow` or `block flow` with this
    /// bit on MathML elements (stripped to plain `flow` on non-MathML elements in StyleAdjuster).
    pub const MATH_MASK: u32 = 0b0001000000000000;
    /// pyro: `display: ruby` / `block ruby` (CSS Ruby 1, as Blink parses them): `inline flow` or
    /// `block flow` with this bit. It changes only how the value parses and serializes: layout
    /// sees the inline or block box it says (blitz-dom finds `<ruby>` by tag name), and
    /// [`Self::without_ruby`] strips it where a computed value is compared with a plain one.
    pub const RUBY_MASK: u32 = 0b0100000000000000;
    /// pyro: `display: ruby-text` (CSS Ruby 1, as Blink): `inline flow` with this bit, like
    /// [`Self::RUBY_MASK`]. It blockifies to `block`, as in Blink.
    pub const RUBY_TEXT_MASK: u32 = 0b0010000000000000;
    /// pyro: `ruby-base`, `ruby-base-container`, `ruby-text-container` sub-kinds stored in bits
    /// 16..18 when `inside() != DisplayInside::Layout`.
    pub const RUBY_KIND_MASK: u32 = 0x0007_0000;
    pub const RUBY_BASE_KIND: u32 = 1 << 16;
    pub const RUBY_BASE_CONTAINER_KIND: u32 = 2 << 16;
    pub const RUBY_TEXT_CONTAINER_KIND: u32 = 3 << 16;
    /// pyro: `display: run-in` (CSS 2.1 § 9.2.3), a block (`block flow`) with this bit: where it
    /// runs in, the next block box lays it out as its first inline box (blitz-dom
    /// `layout::construct`); everywhere else it is the block box it says.
    pub const RUN_IN_MASK: u32 = 0b0000000010000000;
    pub const OUTSIDE_SHIFT: u32 = 8;

    /// pyro: `display: run-in` (see [`Self::RUN_IN_MASK`]).
    pub const RunIn: Self = Self(
        ((DisplayOutside::Block as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Flow as u32 | Self::RUN_IN_MASK,
    );

    /// pyro: `display: ruby` (`inline ruby`; see [`Self::RUBY_MASK`]).
    pub const PyroRuby: Self = Self(
        ((DisplayOutside::Inline as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Flow as u32 | Self::RUBY_MASK,
    );
    /// pyro: `display: block ruby` (see [`Self::RUBY_MASK`]).
    pub const PyroBlockRuby: Self = Self(
        ((DisplayOutside::Block as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Flow as u32 | Self::RUBY_MASK,
    );
    /// pyro: `display: ruby-text` (see [`Self::RUBY_TEXT_MASK`]).
    pub const PyroRubyText: Self = Self(
        ((DisplayOutside::Inline as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Flow as u32 | Self::RUBY_TEXT_MASK,
    );
    /// pyro: `display: ruby-base` (CSS Ruby 1).
    pub const PyroRubyBase: Self = Self(
        ((DisplayOutside::Inline as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Flow as u32 | Self::RUBY_BASE_KIND,
    );
    /// pyro: `display: ruby-base-container` (CSS Ruby 1).
    pub const PyroRubyBaseContainer: Self = Self(
        ((DisplayOutside::Inline as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Flow as u32 | Self::RUBY_BASE_CONTAINER_KIND,
    );
    /// pyro: `display: ruby-text-container` (CSS Ruby 1).
    pub const PyroRubyTextContainer: Self = Self(
        ((DisplayOutside::Inline as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Flow as u32 | Self::RUBY_TEXT_CONTAINER_KIND,
    );

    /// https://drafts.csswg.org/css-display/#the-display-properties
    /// ::new() inlined so cbindgen can use it
    pub const None: Self =
        Self(((DisplayOutside::None as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::None as u32);
    pub const Contents: Self = Self(
        ((DisplayOutside::None as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Contents as u32,
    );
    pub const Inline: Self =
        Self(((DisplayOutside::Inline as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Flow as u32);
    pub const InlineBlock: Self = Self(
        ((DisplayOutside::Inline as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::FlowRoot as u32,
    );
    pub const Block: Self =
        Self(((DisplayOutside::Block as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Flow as u32);
    pub const FlowRoot: Self = Self(
        ((DisplayOutside::Block as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::FlowRoot as u32,
    );
    pub const Flex: Self =
        Self(((DisplayOutside::Block as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Flex as u32);
    pub const InlineFlex: Self =
        Self(((DisplayOutside::Inline as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Flex as u32);
    pub const Grid: Self =
        Self(((DisplayOutside::Block as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Grid as u32);
    pub const InlineGrid: Self =
        Self(((DisplayOutside::Inline as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Grid as u32);
    pub const GridLanes: Self = Self(
        ((DisplayOutside::Block as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::GridLanes as u32,
    );
    pub const InlineGridLanes: Self = Self(
        ((DisplayOutside::Inline as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::GridLanes as u32,
    );
    pub const Table: Self =
        Self(((DisplayOutside::Block as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Table as u32);
    pub const InlineTable: Self = Self(
        ((DisplayOutside::Inline as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Table as u32,
    );
    pub const TableCaption: Self = Self(
        ((DisplayOutside::TableCaption as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Flow as u32,
    );
    #[cfg(feature = "gecko")]
    pub const Ruby: Self =
        Self(((DisplayOutside::Inline as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::Ruby as u32);
    pub const WebkitBox: Self = Self(
        ((DisplayOutside::Block as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::WebkitBox as u32,
    );
    pub const WebkitInlineBox: Self = Self(
        ((DisplayOutside::Inline as u32) << Self::OUTSIDE_SHIFT) | DisplayInside::WebkitBox as u32,
    );

    // Internal table boxes.

    pub const TableRowGroup: Self = Self(
        ((DisplayOutside::InternalTable as u32) << Self::OUTSIDE_SHIFT)
            | DisplayInside::TableRowGroup as u32,
    );
    pub const TableHeaderGroup: Self = Self(
        ((DisplayOutside::InternalTable as u32) << Self::OUTSIDE_SHIFT)
            | DisplayInside::TableHeaderGroup as u32,
    );
    pub const TableFooterGroup: Self = Self(
        ((DisplayOutside::InternalTable as u32) << Self::OUTSIDE_SHIFT)
            | DisplayInside::TableFooterGroup as u32,
    );
    pub const TableColumn: Self = Self(
        ((DisplayOutside::InternalTable as u32) << Self::OUTSIDE_SHIFT)
            | DisplayInside::TableColumn as u32,
    );
    pub const TableColumnGroup: Self = Self(
        ((DisplayOutside::InternalTable as u32) << Self::OUTSIDE_SHIFT)
            | DisplayInside::TableColumnGroup as u32,
    );
    pub const TableRow: Self = Self(
        ((DisplayOutside::InternalTable as u32) << Self::OUTSIDE_SHIFT)
            | DisplayInside::TableRow as u32,
    );
    pub const TableCell: Self = Self(
        ((DisplayOutside::InternalTable as u32) << Self::OUTSIDE_SHIFT)
            | DisplayInside::TableCell as u32,
    );

    /// Internal ruby boxes.
    #[cfg(feature = "gecko")]
    pub const RubyBase: Self = Self(
        ((DisplayOutside::InternalRuby as u32) << Self::OUTSIDE_SHIFT)
            | DisplayInside::RubyBase as u32,
    );
    #[cfg(feature = "gecko")]
    pub const RubyBaseContainer: Self = Self(
        ((DisplayOutside::InternalRuby as u32) << Self::OUTSIDE_SHIFT)
            | DisplayInside::RubyBaseContainer as u32,
    );
    #[cfg(feature = "gecko")]
    pub const RubyText: Self = Self(
        ((DisplayOutside::InternalRuby as u32) << Self::OUTSIDE_SHIFT)
            | DisplayInside::RubyText as u32,
    );
    #[cfg(feature = "gecko")]
    pub const RubyTextContainer: Self = Self(
        ((DisplayOutside::InternalRuby as u32) << Self::OUTSIDE_SHIFT)
            | DisplayInside::RubyTextContainer as u32,
    );

    /// Make a raw display value from <display-outside> and <display-inside> values.
    #[inline]
    const fn new(outside: DisplayOutside, inside: DisplayInside) -> Self {
        Self((outside as u32) << Self::OUTSIDE_SHIFT | inside as u32)
    }

    /// Make a display enum value from <display-outside> and <display-inside> values.
    #[inline]
    fn from3(outside: DisplayOutside, inside: DisplayInside, list_item: bool) -> Self {
        let v = Self::new(outside, inside);
        if !list_item {
            return v;
        }
        Self(v.0 | Self::LIST_ITEM_MASK)
    }

    #[inline]
    fn from3_preserving_layout(outside: DisplayOutside, inside: DisplayInside, list_item: bool, layout_bits: u32) -> Self {
        let v = Self::from3(outside, inside, list_item);
        if inside == DisplayInside::Layout {
            Self(v.0 | layout_bits)
        } else {
            v
        }
    }

    /// pyro: `display: layout(<ident>)` / `inline layout(<ident>)`.
    #[inline]
    pub fn layout(outside: DisplayOutside, name: &str) -> Self {
        let id = intern_layout_name(name);
        Self(((id as u32) << Self::LAYOUT_NAME_SHIFT) | Self::new(outside, DisplayInside::Layout).0)
    }

    /// pyro: returns the custom layout name for `display: layout(<ident>)`, if any.
    #[inline]
    pub fn layout_name(&self) -> Option<&'static str> {
        if self.inside() == DisplayInside::Layout {
            let id = ((self.0 & Self::LAYOUT_NAME_MASK) >> Self::LAYOUT_NAME_SHIFT) as u16;
            lookup_layout_name(id)
        } else {
            None
        }
    }

    /// Accessor for the <display-inside> value.
    #[inline]
    pub fn inside(&self) -> DisplayInside {
        DisplayInside::from_u32(self.0 & Self::INSIDE_MASK).unwrap()
    }

    /// Accessor for the <display-outside> value.
    #[inline]
    pub fn outside(&self) -> DisplayOutside {
        DisplayOutside::from_u32((self.0 & Self::OUTSIDE_MASK) >> Self::OUTSIDE_SHIFT).unwrap()
    }

    /// Returns the raw underlying low-16-bit value.
    #[inline]
    pub const fn to_u16(&self) -> u16 {
        self.0 as u16
    }

    /// Whether this is `display: inline` (or `inline list-item`).
    #[inline]
    pub fn is_inline_flow(&self) -> bool {
        self.outside() == DisplayOutside::Inline && self.inside() == DisplayInside::Flow
    }

    /// pyro: whether this is `display: run-in` (see [`Self::RUN_IN_MASK`]).
    #[inline]
    pub const fn is_run_in(&self) -> bool {
        (self.0 & Self::RUN_IN_MASK) != 0
    }

    /// pyro: whether this is `display: math` or `block math` (see [`Self::MATH_MASK`]).
    #[inline]
    pub const fn is_pyro_math(&self) -> bool {
        (self.0 & Self::MATH_MASK) != 0
    }

    /// pyro: this value without the math bit.
    #[inline]
    pub const fn without_math(&self) -> Self {
        Self(self.0 & !Self::MATH_MASK)
    }

    /// pyro: whether this is `display: ruby` or `block ruby` (see [`Self::RUBY_MASK`]).
    #[inline]
    pub const fn is_pyro_ruby(&self) -> bool {
        (self.0 & Self::RUBY_MASK) != 0
    }

    /// pyro: whether this is `display: ruby-text` (see [`Self::RUBY_TEXT_MASK`]).
    #[inline]
    pub const fn is_pyro_ruby_text(&self) -> bool {
        (self.0 & Self::RUBY_TEXT_MASK) != 0
    }

    /// pyro: whether this is `display: ruby-base`.
    #[inline]
    pub const fn is_pyro_ruby_base(&self) -> bool {
        (self.0 & Self::INSIDE_MASK) != DisplayInside::Layout as u32
            && (self.0 & Self::RUBY_KIND_MASK) == Self::RUBY_BASE_KIND
    }

    /// pyro: whether this is `display: ruby-base-container`.
    #[inline]
    pub const fn is_pyro_ruby_base_container(&self) -> bool {
        (self.0 & Self::INSIDE_MASK) != DisplayInside::Layout as u32
            && (self.0 & Self::RUBY_KIND_MASK) == Self::RUBY_BASE_CONTAINER_KIND
    }

    /// pyro: whether this is `display: ruby-text-container`.
    #[inline]
    pub const fn is_pyro_ruby_text_container(&self) -> bool {
        (self.0 & Self::INSIDE_MASK) != DisplayInside::Layout as u32
            && (self.0 & Self::RUBY_KIND_MASK) == Self::RUBY_TEXT_CONTAINER_KIND
    }

    /// pyro: this value without the ruby bits: the `inline` or `block` box layout sees for
    /// `ruby`, `block ruby`, `ruby-text`, `ruby-base`, `ruby-base-container`, `ruby-text-container`
    /// (any other value is unchanged).
    #[inline]
    pub const fn without_ruby(&self) -> Self {
        if (self.0 & Self::INSIDE_MASK) == DisplayInside::Layout as u32 {
            Self(self.0 & !(Self::RUBY_MASK | Self::RUBY_TEXT_MASK))
        } else {
            Self(self.0 & !(Self::RUBY_MASK | Self::RUBY_TEXT_MASK | Self::RUBY_KIND_MASK))
        }
    }

    /// Returns whether this `display` value is some kind of list-item.
    #[inline]
    pub const fn is_list_item(&self) -> bool {
        (self.0 & Self::LIST_ITEM_MASK) != 0
    }

    /// Returns whether this `display` value is a ruby level container.
    pub fn is_ruby_level_container(&self) -> bool {
        #[cfg(feature = "servo")]
        if self.is_pyro_ruby_base_container() || self.is_pyro_ruby_text_container() {
            return true;
        }
        match *self {
            #[cfg(feature = "gecko")]
            Display::RubyBaseContainer | Display::RubyTextContainer => true,
            _ => false,
        }
    }

    /// Returns whether this `display` value is one of the types for ruby.
    pub fn is_ruby_type(&self) -> bool {
        #[cfg(feature = "servo")]
        if (self.0 & (Self::RUBY_MASK | Self::RUBY_TEXT_MASK)) != 0
            || self.is_pyro_ruby_base()
            || self.is_pyro_ruby_base_container()
            || self.is_pyro_ruby_text_container()
        {
            return true;
        }
        match self.inside() {
            #[cfg(feature = "gecko")]
            DisplayInside::Ruby
            | DisplayInside::RubyBase
            | DisplayInside::RubyText
            | DisplayInside::RubyBaseContainer
            | DisplayInside::RubyTextContainer => true,
            _ => false,
        }
    }
}

/// Shared Display impl for both Gecko and Servo.
impl Display {
    /// The initial display value.
    #[inline]
    pub fn inline() -> Self {
        Display::Inline
    }

    /// Returns whether this `display` value is the display of a flex or
    /// grid container.
    ///
    /// This is used to implement various style fixups.
    pub fn is_item_container(&self) -> bool {
        match self.inside() {
            DisplayInside::Flex | DisplayInside::Grid | DisplayInside::GridLanes | DisplayInside::Layout => true,
            _ => false,
        }
    }

    /// Returns whether an element with this display type is a line
    /// participant, which means it may lay its children on the same
    /// line as itself.
    pub fn is_line_participant(&self) -> bool {
        if self.is_inline_flow() {
            return true;
        }
        match *self {
            Display::Contents => true,
            #[cfg(feature = "gecko")]
            Display::Ruby | Display::RubyBaseContainer => true,
            _ => false,
        }
    }

    /// Convert this display into an equivalent block display.
    ///
    /// Also used for :root style adjustments.
    pub fn equivalent_block_display(&self, is_root_element: bool) -> Self {
        // Special handling for `contents` and `list-item`s on the root element.
        if is_root_element && (self.is_contents() || self.is_list_item()) {
            return Display::Block;
        }
        // pyro: `run-in` (or `run-in <display-inside>`) blockifies to `block` / `block <inside>`.
        if self.is_run_in() {
            if self.is_pyro_ruby() {
                return Display::PyroBlockRuby;
            }
            return Display::from3(DisplayOutside::Block, self.inside(), self.is_list_item());
        }
        // pyro: `math` blockifies to `block math`.
        if self.is_pyro_math() {
            return Self(Display::new(DisplayOutside::Block, DisplayInside::Flow).0 | Self::MATH_MASK);
        }
        // pyro: `ruby` blockifies to `block ruby`, `ruby-text` to `block` (as Blink).
        if self.is_pyro_ruby() {
            return Display::PyroBlockRuby;
        }
        if self.is_pyro_ruby_text()
            || self.is_pyro_ruby_base()
            || self.is_pyro_ruby_base_container()
            || self.is_pyro_ruby_text_container()
        {
            return Display::Block;
        }

        match self.outside() {
            DisplayOutside::Inline => {
                let inside = match self.inside() {
                    // `inline-block` blockifies to `block` rather than
                    // `flow-root`, for legacy reasons.
                    DisplayInside::FlowRoot => DisplayInside::Flow,
                    inside => inside,
                };
                Display::from3_preserving_layout(DisplayOutside::Block, inside, self.is_list_item(), self.0 & Self::LAYOUT_NAME_MASK)
            },
            DisplayOutside::Block | DisplayOutside::None => *self,
            _ => Display::Block,
        }
    }

    /// Convert this display into an equivalent inline-outside display.
    /// https://drafts.csswg.org/css-display/#inlinify
    pub fn inlinify(&self) -> Self {
        #[cfg(feature = "servo")]
        if (self.0 & Self::RUBY_MASK) != 0 && self.outside() == DisplayOutside::Block {
            return Self::PyroRuby;
        }
        match self.outside() {
            DisplayOutside::Block => {
                let inside = match self.inside() {
                    // `display: block` inlinifies to `display: inline-block`,
                    // rather than `inline`, for legacy reasons.
                    DisplayInside::Flow => DisplayInside::FlowRoot,
                    inside => inside,
                };
                Display::from3_preserving_layout(DisplayOutside::Inline, inside, self.is_list_item(), self.0 & Self::LAYOUT_NAME_MASK)
            },
            _ => *self,
        }
    }

    /// Returns true if the value is `Contents`
    #[inline]
    pub fn is_contents(&self) -> bool {
        match *self {
            Display::Contents => true,
            _ => false,
        }
    }

    /// Returns true if the value is `None`
    #[inline]
    pub fn is_none(&self) -> bool {
        *self == Display::None
    }
}

enum DisplayKeyword {
    Full(Display),
    Inside(DisplayInside),
    Outside(DisplayOutside),
    RunIn,
    ListItem,
    /// pyro: the `math` inside keyword (CSS Display 4, MathML Core): an inside of its own on a
    /// MathML element; on any other element it computes to `flow`, as it is kept here (pyro lays
    /// no MathML out). Its default outside is `inline`.
    Math,
    /// pyro: `display: layout(<ident>)`.
    Layout(CustomIdent),
    /// pyro: the `ruby` inside keyword (see [`Display::RUBY_MASK`]). Its default outside is
    /// `inline`; it takes no `list-item` (as Blink).
    #[cfg(feature = "servo")]
    Ruby,
}

impl DisplayKeyword {
    fn parse(input: &mut Parser) -> Result<Self, ParseError> {
        use self::DisplayKeyword::*;
        if let Ok(name) = input.try_parse(|i| {
            i.expect_function_matching("layout")?;
            i.parse_nested_block(|i| {
                let ident = i.expect_ident()?;
                CustomIdent::from_ident(ident, &[])
            })
        }) {
            return Ok(Layout(name));
        }
        Ok(try_match_ident_ignore_ascii_case! { input,
            "none" => Full(Display::None),
            "contents" => Full(Display::Contents),
            "inline-block" => Full(Display::InlineBlock),
            "inline-table" => Full(Display::InlineTable),
            "-webkit-flex" => Full(Display::Flex),
            "inline-flex" | "-webkit-inline-flex" => Full(Display::InlineFlex),
            "inline-grid" => Full(Display::InlineGrid),
            "inline-grid-lanes" if is_display_grid_lanes_enabled() => Full(Display::InlineGridLanes),
            "table-caption" => Full(Display::TableCaption),
            "table-row-group" => Full(Display::TableRowGroup),
            "table-header-group" => Full(Display::TableHeaderGroup),
            "table-footer-group" => Full(Display::TableFooterGroup),
            "table-column" => Full(Display::TableColumn),
            "table-column-group" => Full(Display::TableColumnGroup),
            "table-row" => Full(Display::TableRow),
            "table-cell" => Full(Display::TableCell),
            #[cfg(feature = "gecko")]
            "ruby-base" => Full(Display::RubyBase),
            #[cfg(feature = "servo")]
            "ruby-base" => Full(Display::PyroRubyBase),
            #[cfg(feature = "gecko")]
            "ruby-base-container" => Full(Display::RubyBaseContainer),
            #[cfg(feature = "servo")]
            "ruby-base-container" => Full(Display::PyroRubyBaseContainer),
            #[cfg(feature = "gecko")]
            "ruby-text" => Full(Display::RubyText),
            #[cfg(feature = "servo")]
            "ruby-text" => Full(Display::PyroRubyText),
            #[cfg(feature = "gecko")]
            "ruby-text-container" => Full(Display::RubyTextContainer),
            #[cfg(feature = "servo")]
            "ruby-text-container" => Full(Display::PyroRubyTextContainer),
            "-webkit-box" => Full(Display::WebkitBox),
            "-webkit-inline-box" => Full(Display::WebkitInlineBox),

            /// <display-outside> = block | inline | run-in
            /// https://drafts.csswg.org/css-display/#typedef-display-outside
            "block" => Outside(DisplayOutside::Block),
            "inline" => Outside(DisplayOutside::Inline),
            "run-in" => RunIn,

            "list-item" => ListItem,

            /// <display-inside> = flow | flow-root | table | flex | grid | ruby
            /// https://drafts.csswg.org/css-display/#typedef-display-inside
            "flow" => Inside(DisplayInside::Flow),
            "math" => Math,
            "flex" => Inside(DisplayInside::Flex),
            "flow-root" => Inside(DisplayInside::FlowRoot),
            "table" => Inside(DisplayInside::Table),
            "grid" => Inside(DisplayInside::Grid),
            "grid-lanes" if is_display_grid_lanes_enabled() => Inside(DisplayInside::GridLanes),
            #[cfg(feature = "gecko")]
            "ruby" => Inside(DisplayInside::Ruby),
            #[cfg(feature = "servo")]
            "ruby" => Ruby,
        })
    }
}

impl ToCss for Display {
    fn to_css<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: fmt::Write,
    {
        let outside = self.outside();
        let inside = self.inside();
        if self.is_run_in() {
            dest.write_str("run-in")?;
            if self.is_pyro_ruby() {
                dest.write_str(" ruby")?;
            } else if inside != DisplayInside::Flow {
                dest.write_char(' ')?;
                inside.to_css(dest)?;
            }
            if self.is_list_item() {
                dest.write_str(" list-item")?;
            }
            return Ok(());
        }
        // pyro: see `Display::MATH_MASK`.
        if self.is_pyro_math() {
            return dest.write_str(if outside == DisplayOutside::Block { "block math" } else { "math" });
        }
        // pyro: see `Display::RUBY_MASK`.
        if self.is_pyro_ruby() {
            return dest.write_str(if outside == DisplayOutside::Block { "block ruby" } else { "ruby" });
        }
        if self.is_pyro_ruby_text() {
            return dest.write_str("ruby-text");
        }
        if self.is_pyro_ruby_base() {
            return dest.write_str("ruby-base");
        }
        if self.is_pyro_ruby_base_container() {
            return dest.write_str("ruby-base-container");
        }
        if self.is_pyro_ruby_text_container() {
            return dest.write_str("ruby-text-container");
        }
        if inside == DisplayInside::Layout {
            if outside == DisplayOutside::Inline {
                dest.write_str("inline ")?;
            }
            dest.write_str("layout(")?;
            if let Some(name) = self.layout_name() {
                cssparser::serialize_identifier(name, dest)?;
            }
            return dest.write_char(')');
        }
        match *self {
            Display::Block | Display::Inline => outside.to_css(dest),
            Display::InlineBlock => dest.write_str("inline-block"),
            Display::WebkitInlineBox => dest.write_str("-webkit-inline-box"),
            Display::TableCaption => dest.write_str("table-caption"),
            _ => match (outside, inside) {
                (DisplayOutside::Inline, DisplayInside::Grid) => dest.write_str("inline-grid"),
                (DisplayOutside::Inline, DisplayInside::GridLanes) => {
                    dest.write_str("inline-grid-lanes")
                },
                (DisplayOutside::Inline, DisplayInside::Flex) => dest.write_str("inline-flex"),
                (DisplayOutside::Inline, DisplayInside::Table) => dest.write_str("inline-table"),
                #[cfg(feature = "gecko")]
                (DisplayOutside::Block, DisplayInside::Ruby) => dest.write_str("block ruby"),
                (_, inside) => {
                    if self.is_list_item() {
                        if outside != DisplayOutside::Block {
                            outside.to_css(dest)?;
                            dest.write_char(' ')?;
                        }
                        if inside != DisplayInside::Flow {
                            inside.to_css(dest)?;
                            dest.write_char(' ')?;
                        }
                        dest.write_str("list-item")
                    } else {
                        inside.to_css(dest)
                    }
                },
            },
        }
    }
}

impl ToTyped for Display {
    fn to_typed(&self, dest: &mut ThinVec<TypedValue>) -> Result<(), ()> {
        // Note: The specification does not currently define how display multi
        // keywords should be reified into Typed OM. The current behavior
        // follows existing WPT coverage (display.html). Syncing spec with
        // UA/WPT behavior tracked in
        // https://github.com/w3c/csswg-drafts/issues/13907

        let outside = self.outside();
        let inside = self.inside();
        if inside == DisplayInside::Layout {
            return Err(());
        }

        #[cfg(feature = "gecko")]
        if outside == DisplayOutside::Block && inside == DisplayInside::Ruby {
            return Err(());
        }
        // pyro: `block ruby`, two keywords, as gecko's above.
        if self.is_pyro_ruby() && outside == DisplayOutside::Block {
            return Err(());
        }

        if self.is_run_in() && (inside != DisplayInside::Flow || self.is_pyro_ruby() || self.is_list_item()) {
            return Err(());
        }

        if self.is_list_item()
            && (outside != DisplayOutside::Block || inside != DisplayInside::Flow)
        {
            return Err(());
        }

        let keyword = self.to_css_cssstring();
        debug_assert!(!AsRef::<[u8]>::as_ref(&keyword).contains(&b' '));

        dest.push(TypedValue::Keyword(KeywordValue(keyword)));
        Ok(())
    }
}

impl Parse for Display {
    fn parse(_: &ParserContext, input: &mut Parser) -> Result<Display, ParseError> {
        let mut got_list_item = false;
        let mut got_run_in = false;
        let mut got_math = false;
        // pyro: see `Display::RUBY_MASK`.
        let mut got_ruby = false;
        let mut inside = None;
        let mut outside = None;
        let mut layout_name: Option<CustomIdent> = None;
        match DisplayKeyword::parse(input)? {
            DisplayKeyword::Full(d) => return Ok(d),
            DisplayKeyword::Layout(name) => {
                layout_name = Some(name);
                inside = Some(DisplayInside::Layout);
            },
            DisplayKeyword::Math => {
                got_math = true;
                inside = Some(DisplayInside::Flow);
            },
            #[cfg(feature = "servo")]
            DisplayKeyword::Ruby => {
                got_ruby = true;
                inside = Some(DisplayInside::Flow);
            },
            DisplayKeyword::Outside(o) => {
                outside = Some(o);
            },
            DisplayKeyword::Inside(i) => {
                inside = Some(i);
            },
            DisplayKeyword::RunIn => {
                got_run_in = true;
            },
            DisplayKeyword::ListItem => {
                got_list_item = true;
            },
        };

        while let Ok(kw) = input.try_parse(DisplayKeyword::parse) {
            match kw {
                DisplayKeyword::ListItem if !got_list_item => {
                    got_list_item = true;
                },
                DisplayKeyword::RunIn if !got_run_in => {
                    got_run_in = true;
                },
                DisplayKeyword::Outside(o) if outside.is_none() => {
                    outside = Some(o);
                },
                DisplayKeyword::Inside(i) if inside.is_none() => {
                    inside = Some(i);
                },
                DisplayKeyword::Layout(name) if inside.is_none() => {
                    layout_name = Some(name);
                    inside = Some(DisplayInside::Layout);
                },
                DisplayKeyword::Math if inside.is_none() => {
                    got_math = true;
                    inside = Some(DisplayInside::Flow);
                },
                #[cfg(feature = "servo")]
                DisplayKeyword::Ruby if inside.is_none() => {
                    got_ruby = true;
                    inside = Some(DisplayInside::Flow);
                },
                _ => return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError)),
            }
        }

        if got_run_in && (outside.is_some() || got_math || layout_name.is_some()) {
            return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
        }

        let inside = inside.unwrap_or(DisplayInside::Flow);
        let outside = outside.unwrap_or_else(|| {
            if got_math || got_ruby { DisplayOutside::Inline } else { inside.default_display_outside() }
        });
        if got_list_item && (got_math || got_ruby || !inside.is_valid_for_list_item()) {
            return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
        }
        if got_math {
            return Ok(Display(Display::new(outside, inside).0 | Display::MATH_MASK));
        }
        if got_ruby {
            let mut raw = Display::new(outside, inside).0 | Display::RUBY_MASK;
            if got_run_in {
                raw |= Display::RUN_IN_MASK;
            }
            return Ok(Display(raw));
        }

        if let Some(name) = layout_name {
            return Ok(Display::layout(outside, name.0.as_ref()));
        }

        let mut display = Display::from3(outside, inside, got_list_item);
        if got_run_in {
            display.0 |= Display::RUN_IN_MASK;
        }
        Ok(display)
    }
}

impl SpecifiedValueInfo for Display {
    fn collect_completion_keywords(f: KeywordsCollectFn) {
        f(&[
            "block",
            "contents",
            "flex",
            "flow-root",
            "flow-root list-item",
            "grid",
            "grid-lanes",
            "inline",
            "inline-block",
            "inline-flex",
            "inline-grid",
            "inline-grid-lanes",
            "inline-table",
            "inline list-item",
            "inline flow-root list-item",
            "list-item",
            "none",
            "block ruby",
            "ruby",
            "ruby-base",
            "ruby-base-container",
            "ruby-text",
            "ruby-text-container",
            "table",
            "table-caption",
            "table-cell",
            "table-column",
            "table-column-group",
            "table-footer-group",
            "table-header-group",
            "table-row",
            "table-row-group",
            "-webkit-box",
            "-webkit-inline-box",
        ]);
    }
}

/// A specified value for the `contain-intrinsic-size` property.
pub type ContainIntrinsicSize = GenericContainIntrinsicSize<NonNegativeLength>;

/// A specified value for the `line-clamp` property.
pub type LineClamp = GenericLineClamp<PositiveInteger>;

pub use crate::values::generics::box_::{BlockEllipsisProp, Continue};

/// Specified value of `max-lines`.
pub type MaxLinesProp = GenericMaxLinesProp<PositiveInteger>;

impl Parse for BlockEllipsisProp {
    fn parse(_context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        if input.try_parse(|i| i.expect_ident_matching("no-ellipsis")).is_ok() {
            return Ok(Self::NoEllipsis);
        }
        if input.try_parse(|i| i.expect_ident_matching("ellipsis")).is_ok() {
            return Ok(Self::Ellipsis);
        }
        let s = input.expect_string()?.as_ref();
        Ok(Self::String(crate::values::AtomString::from(s)))
    }
}

/// A specified value for the `baseline-shift` property.
pub type BaselineShift = GenericBaselineShift<LengthPercentage>;

impl Parse for BaselineShift {
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        if let Ok(lp) =
            input.try_parse(|i| LengthPercentage::parse_quirky(context, i, AllowQuirks::Yes))
        {
            return Ok(BaselineShift::Length(lp));
        }

        Ok(BaselineShift::Keyword(BaselineShiftKeyword::parse(input)?))
    }
}

/// A specified value for the `dominant-baseline` property.
/// https://drafts.csswg.org/css-inline-3/#dominant-baseline
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    SpecifiedValueInfo,
    ToCss,
    ToShmem,
    ToComputedValue,
    ToResolvedValue,
    ToTyped,
)]
#[repr(u8)]
pub enum DominantBaseline {
    /// Equivalent to 'alphabetic' in horizontal writing modes and in vertical writing
    /// modes when 'text-orientation' is sideways. Equivalent to 'central' in vertical
    /// writing modes when 'text-orientation' is 'mixed' or 'upright'.
    Auto,
    /// Use the text-under baseline.
    #[parse(aliases = "text-after-edge")]
    TextBottom,
    /// Use the alphabetic baseline.
    Alphabetic,
    /// Use the ideographic-under baseline.
    Ideographic,
    /// In general, use the x-middle baselines; except under text-orientation: upright
    /// (where the alphabetic and x-height baselines are essentially meaningless) use
    /// the central baseline instead.
    Middle,
    /// Use the central baseline.
    Central,
    /// Use the math baseline.
    Mathematical,
    /// Use the hanging baseline.
    Hanging,
    /// Use the text-over baseline.
    #[parse(aliases = "text-before-edge")]
    TextTop,
}

/// A specified value for the `alignment-baseline` property.
/// https://drafts.csswg.org/css-inline-3/#alignment-baseline
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    SpecifiedValueInfo,
    ToShmem,
    ToComputedValue,
    ToResolvedValue,
    ToTyped,
)]
#[repr(u8)]
pub enum AlignmentBaseline {
    /// Use the dominant baseline choice of the parent.
    Baseline,
    /// Use the text-under baseline.
    TextBottom,
    /// Use the alphabetic baseline.
    // pyro: also for servo (blitz-dom aligns by the font's `BASE` baselines).
    Alphabetic,
    /// Use the ideographic-under baseline.
    // pyro: also for servo (blitz-dom aligns by the font's `BASE` baselines).
    Ideographic,
    /// In general, use the x-middle baselines; except under text-orientation: upright
    /// (where the alphabetic and x-height baselines are essentially meaningless) use
    /// the central baseline instead.
    Middle,
    /// Use the central baseline.
    // pyro: also for servo (blitz-dom aligns by the font's `BASE` baselines).
    Central,
    /// Use the math baseline.
    // pyro: also for servo (blitz-dom aligns by the font's `BASE` baselines).
    Mathematical,
    /// Use the hanging baseline.
    // pyro: also for servo (blitz-dom aligns by the font's `BASE` baselines).
    Hanging,
    /// Use the text-over baseline.
    TextTop,
    /// Used to implement the deprecated "align=middle" attribute for HTML img elements.
    #[cfg(feature = "gecko")]
    MozMiddleWithBaseline,
    /// pyro: `text-bottom` set through the `vertical-align` shorthand: CSS 2.1's alignment (the
    /// bottom of the box with the bottom of the parent's content area), which browsers keep for
    /// `vertical-align`; the longhand's `text-bottom` aligns text-under baselines (css-inline-3).
    #[cfg(feature = "servo")]
    #[css(skip)]
    VerticalAlignTextBottom,
    /// pyro: `middle` set through `vertical-align`: the box's vertical midpoint with the parent's
    /// baseline plus half its x-height (CSS 2.1); the longhand's aligns x-middle baselines.
    #[cfg(feature = "servo")]
    #[css(skip)]
    VerticalAlignMiddle,
    /// pyro: `text-top` set through `vertical-align` (CSS 2.1: the top of the box with the top of
    /// the parent's content area); the longhand's aligns text-over baselines.
    #[cfg(feature = "servo")]
    #[css(skip)]
    VerticalAlignTextTop,
    /// pyro: the deprecated `align=middle | center` of HTML's embedded content and images (HTML
    /// § 15.4.3, Gecko's `-moz-middle-with-baseline`, Blink's `-webkit-baseline-middle`): the
    /// box's vertical midpoint on the parent's baseline.
    #[cfg(feature = "servo")]
    #[css(skip)]
    WebkitBaselineMiddle,
}

#[cfg(feature = "servo")]
impl AlignmentBaseline {
    /// pyro: the value `vertical-align` sets for a keyword of this longhand (see
    /// `VerticalAlignMiddle`).
    pub fn from_vertical_align(self) -> Self {
        match self {
            Self::TextBottom => Self::VerticalAlignTextBottom,
            Self::Middle => Self::VerticalAlignMiddle,
            Self::TextTop => Self::VerticalAlignTextTop,
            other => other,
        }
    }

    /// pyro: the longhand keyword of a value `vertical-align` set.
    pub fn keyword(self) -> Self {
        match self {
            Self::VerticalAlignTextBottom => Self::TextBottom,
            Self::VerticalAlignMiddle => Self::Middle,
            Self::VerticalAlignTextTop => Self::TextTop,
            other => other,
        }
    }
}

impl ToCss for AlignmentBaseline {
    fn to_css<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: Write,
    {
        #[cfg(feature = "servo")]
        let value = self.keyword();
        #[cfg(not(feature = "servo"))]
        let value = *self;
        dest.write_str(match value {
            Self::Baseline => "baseline",
            Self::TextBottom => "text-bottom",
            Self::Alphabetic => "alphabetic",
            Self::Ideographic => "ideographic",
            Self::Middle => "middle",
            Self::Central => "central",
            Self::Mathematical => "mathematical",
            Self::Hanging => "hanging",
            Self::TextTop => "text-top",
            #[cfg(feature = "gecko")]
            Self::MozMiddleWithBaseline => "-moz-middle-with-baseline",
            #[cfg(feature = "servo")]
            Self::VerticalAlignTextBottom | Self::VerticalAlignMiddle | Self::VerticalAlignTextTop => unreachable!(),
            // (What Blink's computed style says for it.)
            #[cfg(feature = "servo")]
            Self::WebkitBaselineMiddle => "-webkit-baseline-middle",
        })
    }
}

/// A specified value for the `baseline-source` property.
/// https://drafts.csswg.org/css-inline-3/#baseline-source
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    SpecifiedValueInfo,
    ToCss,
    ToShmem,
    ToComputedValue,
    ToResolvedValue,
    ToTyped,
)]
#[repr(u8)]
pub enum BaselineSource {
    /// `Last` for `inline-block`, `First` otherwise.
    Auto,
    /// Use first baseline for alignment.
    First,
    /// Use last baseline for alignment.
    Last,
}

impl BaselineSource {
    /// Parse baseline source, but without the auto keyword, for the shorthand.
    pub fn parse_non_auto(input: &mut Parser) -> Result<Self, ParseError> {
        Ok(try_match_ident_ignore_ascii_case! { input,
            "first" => Self::First,
            "last" => Self::Last,
        })
    }
}

/// https://drafts.csswg.org/css-scroll-snap-1/#snap-axis
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
)]
#[repr(u8)]
pub enum ScrollSnapAxis {
    X,
    Y,
    Block,
    Inline,
    Both,
    /// pyro: CSS Scroll Snap 2: both axes snap together to one area aligned on both.
    Pair,
}

/// https://drafts.csswg.org/css-scroll-snap-1/#snap-strictness
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
)]
#[repr(u8)]
pub enum ScrollSnapStrictness {
    #[css(skip)]
    None, // Used to represent scroll-snap-type: none.  It's not parsed.
    Mandatory,
    Proximity,
}

/// https://drafts.csswg.org/css-scroll-snap-1/#scroll-snap-type
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    MallocSizeOf,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(C)]
#[typed(todo_derive_fields)]
pub struct ScrollSnapType {
    axis: ScrollSnapAxis,
    strictness: ScrollSnapStrictness,
}

impl ScrollSnapType {
    /// Returns `none`.
    #[inline]
    pub fn none() -> Self {
        Self {
            axis: ScrollSnapAxis::Both,
            strictness: ScrollSnapStrictness::None,
        }
    }
}

impl Parse for ScrollSnapType {
    /// none | [ x | y | block | inline | both | pair ] [ mandatory | proximity ]?
    fn parse(_context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        if input
            .try_parse(|input| input.expect_ident_matching("none"))
            .is_ok()
        {
            return Ok(ScrollSnapType::none());
        }

        let axis = ScrollSnapAxis::parse(input)?;
        let strictness = input
            .try_parse(ScrollSnapStrictness::parse)
            .unwrap_or(ScrollSnapStrictness::Proximity);
        Ok(Self { axis, strictness })
    }
}

impl ToCss for ScrollSnapType {
    fn to_css<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: Write,
    {
        if self.strictness == ScrollSnapStrictness::None {
            return dest.write_str("none");
        }
        self.axis.to_css(dest)?;
        if self.strictness != ScrollSnapStrictness::Proximity {
            dest.write_char(' ')?;
            self.strictness.to_css(dest)?;
        }
        Ok(())
    }
}

/// Specified value of scroll-snap-align keyword value.
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
)]
#[repr(u8)]
pub enum ScrollSnapAlignKeyword {
    None,
    Start,
    End,
    Center,
}

/// https://drafts.csswg.org/css-scroll-snap-1/#scroll-snap-align
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    MallocSizeOf,
    PartialEq,
    SpecifiedValueInfo,
    ToComputedValue,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(C)]
#[typed(todo_derive_fields)]
pub struct ScrollSnapAlign {
    block: ScrollSnapAlignKeyword,
    inline: ScrollSnapAlignKeyword,
}

impl ScrollSnapAlign {
    /// Returns `none`.
    #[inline]
    pub fn none() -> Self {
        ScrollSnapAlign {
            block: ScrollSnapAlignKeyword::None,
            inline: ScrollSnapAlignKeyword::None,
        }
    }
}

impl Parse for ScrollSnapAlign {
    /// [ none | start | end | center ]{1,2}
    fn parse(_context: &ParserContext, input: &mut Parser) -> Result<ScrollSnapAlign, ParseError> {
        let block = ScrollSnapAlignKeyword::parse(input)?;
        let inline = input
            .try_parse(ScrollSnapAlignKeyword::parse)
            .unwrap_or(block);
        Ok(ScrollSnapAlign { block, inline })
    }
}

impl ToCss for ScrollSnapAlign {
    fn to_css<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: Write,
    {
        self.block.to_css(dest)?;
        if self.block != self.inline {
            dest.write_char(' ')?;
            self.inline.to_css(dest)?;
        }
        Ok(())
    }
}

#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum ScrollSnapStop {
    Normal,
    Always,
    Before,
}

/// pyro: the `scroll-initial-target` property (CSS Scroll Snap 2): `none | nearest`. With
/// `nearest`, the element's nearest scroll container starts scrolled to it.
/// https://drafts.csswg.org/css-scroll-snap-2/#scroll-initial-target
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum ScrollInitialTarget {
    None,
    Nearest,
}

#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum OverscrollBehavior {
    Auto,
    Contain,
    Chain,
    None,
}

#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum OverflowAnchor {
    Auto,
    None,
}

#[derive(
    Clone,
    Debug,
    Default,
    MallocSizeOf,
    PartialEq,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[css(comma)]
#[repr(C)]
#[typed(no_multiple_values)]
/// Provides a rendering hint to the user agent, stating what kinds of changes
/// the author expects to perform on the element.
///
/// `auto` is represented by an empty `features` list.
///
/// <https://drafts.csswg.org/css-will-change/#will-change>
pub struct WillChange {
    /// The features that are supposed to change.
    ///
    /// TODO(emilio): Consider using ArcSlice since we just clone them from the
    /// specified value? That'd save an allocation, which could be worth it.
    #[css(iterable, if_empty = "auto")]
    features: crate::OwnedSlice<CustomIdent>,
    /// A bitfield with the kind of change that the value will create, based
    /// on the above field.
    #[css(skip)]
    pub bits: WillChangeBits,
}

impl WillChange {
    #[inline]
    /// Get default value of `will-change` as `auto`
    pub fn auto() -> Self {
        Self::default()
    }
}

/// The change bits that we care about.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Eq,
    MallocSizeOf,
    PartialEq,
    SpecifiedValueInfo,
    ToComputedValue,
    ToResolvedValue,
    ToShmem,
)]
#[repr(C)]
pub struct WillChangeBits(u16);
bitflags! {
    impl WillChangeBits: u16 {
        /// Whether a property which can create a stacking context **on any
        /// box** will change.
        const STACKING_CONTEXT_UNCONDITIONAL = 1 << 0;
        /// Whether `transform` or related properties will change.
        const TRANSFORM = 1 << 1;
        /// Whether `scroll-position` will change.
        const SCROLL = 1 << 2;
        /// Whether `contain` will change.
        const CONTAIN = 1 << 3;
        /// Whether `opacity` will change.
        const OPACITY = 1 << 4;
        /// Whether `perspective` will change.
        const PERSPECTIVE = 1 << 5;
        /// Whether `z-index` will change.
        const Z_INDEX = 1 << 6;
        /// Whether any property which creates a containing block for non-svg
        /// text frames will change.
        const FIXPOS_CB_NON_SVG = 1 << 7;
        /// Whether the position property will change.
        const POSITION = 1 << 8;
        /// Whether the view-transition-name property will change.
        const VIEW_TRANSITION_NAME = 1 << 9;
        /// Whether any property which establishes a backdrop-root will change.
        /// See https://drafts.fxtf.org/filter-effects-2/#BackdropFilterProperty
        const BACKDROP_ROOT = 1 << 10;
    }
}

fn change_bits_for_longhand(longhand: LonghandId) -> WillChangeBits {
    match longhand {
        LonghandId::Opacity => WillChangeBits::OPACITY | WillChangeBits::BACKDROP_ROOT,
        LonghandId::Contain => WillChangeBits::CONTAIN,
        LonghandId::Perspective => WillChangeBits::PERSPECTIVE,
        LonghandId::Position => {
            WillChangeBits::STACKING_CONTEXT_UNCONDITIONAL | WillChangeBits::POSITION
        },
        LonghandId::ZIndex => WillChangeBits::Z_INDEX,
        LonghandId::Transform
        | LonghandId::TransformStyle
        | LonghandId::Translate
        | LonghandId::Rotate
        | LonghandId::Scale
        | LonghandId::OffsetPath => WillChangeBits::TRANSFORM,
        LonghandId::Filter | LonghandId::BackdropFilter => {
            WillChangeBits::STACKING_CONTEXT_UNCONDITIONAL
                | WillChangeBits::BACKDROP_ROOT
                | WillChangeBits::FIXPOS_CB_NON_SVG
        },
        LonghandId::ViewTransitionName => {
            WillChangeBits::VIEW_TRANSITION_NAME | WillChangeBits::BACKDROP_ROOT
        },
        LonghandId::MixBlendMode => {
            WillChangeBits::STACKING_CONTEXT_UNCONDITIONAL | WillChangeBits::BACKDROP_ROOT
        },
        LonghandId::Isolation | LonghandId::MaskImage => {
            WillChangeBits::STACKING_CONTEXT_UNCONDITIONAL
        },
        LonghandId::ClipPath => {
            WillChangeBits::STACKING_CONTEXT_UNCONDITIONAL | WillChangeBits::BACKDROP_ROOT
        },
        _ => WillChangeBits::empty(),
    }
}

fn change_bits_for_maybe_property(ident: &str, context: &ParserContext) -> WillChangeBits {
    let id = match PropertyId::parse_ignoring_rule_type(ident, context) {
        Ok(id) => id,
        Err(..) => return WillChangeBits::empty(),
    };

    match id.as_shorthand() {
        Ok(shorthand) => shorthand
            .longhands()
            .fold(WillChangeBits::empty(), |flags, p| {
                flags | change_bits_for_longhand(p)
            }),
        Err(PropertyDeclarationId::Longhand(longhand)) => change_bits_for_longhand(longhand),
        Err(PropertyDeclarationId::Custom(..)) => WillChangeBits::empty(),
    }
}

impl Parse for WillChange {
    /// auto | <animateable-feature>#
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        if input
            .try_parse(|input| input.expect_ident_matching("auto"))
            .is_ok()
        {
            return Ok(Self::default());
        }

        let mut bits = WillChangeBits::empty();
        let custom_idents = input.parse_comma_separated(|i| {
            let parser_ident = i.expect_ident()?;
            let ident =
                CustomIdent::from_ident(parser_ident, &["will-change", "none", "all", "auto"])?;

            if context.in_ua_sheet() && ident.0 == atom!("-moz-fixed-pos-containing-block") {
                bits |= WillChangeBits::FIXPOS_CB_NON_SVG;
            } else if ident.0 == atom!("scroll-position") {
                bits |= WillChangeBits::SCROLL;
            } else {
                bits |= change_bits_for_maybe_property(parser_ident, context);
            }
            Ok(ident)
        })?;

        Ok(Self {
            features: custom_idents.into(),
            bits,
        })
    }
}

/// Values for the `touch-action` property.
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    MallocSizeOf,
    Parse,
    PartialEq,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
// pyro: `pan-left`, `pan-right`, `pan-up` and `pan-down` too (Pointer Events 3, as Chromium):
// `[pan-x | pan-left | pan-right] || [pan-y | pan-up | pan-down] || pinch-zoom`.
#[css(bitflags(
    single = "none,auto,manipulation",
    mixed = "pan-x,pan-left,pan-right,pan-y,pan-up,pan-down,pinch-zoom",
    validate_mixed = "Self::validate_mixed_flags",
))]
#[repr(C)]
pub struct TouchAction(u16);
bitflags! {
    impl TouchAction: u16 {
        /// `none` variant
        const NONE = 1 << 0;
        /// `auto` variant
        const AUTO = 1 << 1;
        /// `pan-x` variant
        const PAN_X = 1 << 2;
        /// `pan-y` variant
        const PAN_Y = 1 << 3;
        /// `manipulation` variant
        const MANIPULATION = 1 << 4;
        /// `pinch-zoom` variant
        const PINCH_ZOOM = 1 << 5;
        /// pyro: `pan-left` variant
        const PAN_LEFT = 1 << 6;
        /// pyro: `pan-right` variant
        const PAN_RIGHT = 1 << 7;
        /// pyro: `pan-up` variant
        const PAN_UP = 1 << 8;
        /// pyro: `pan-down` variant
        const PAN_DOWN = 1 << 9;
    }
}

impl TouchAction {
    /// pyro: one keyword of each axis at most.
    fn validate_mixed_flags(&self) -> bool {
        let x = self.intersection(Self::PAN_X | Self::PAN_LEFT | Self::PAN_RIGHT);
        let y = self.intersection(Self::PAN_Y | Self::PAN_UP | Self::PAN_DOWN);
        x.bits().count_ones() <= 1 && y.bits().count_ones() <= 1
    }

    #[inline]
    /// Get default `touch-action` as `auto`
    pub fn auto() -> TouchAction {
        TouchAction::AUTO
    }
}

#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    MallocSizeOf,
    Parse,
    PartialEq,
    SpecifiedValueInfo,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[css(bitflags(
    single = "none,strict,content",
    mixed = "size,inline-size,layout,style,paint",
    overlapping_bits
))]
#[repr(C)]
/// Constants for contain: https://drafts.csswg.org/css-contain/#contain-property
pub struct Contain(u8);
bitflags! {
    impl Contain: u8 {
        /// `none` variant, just for convenience.
        const NONE = 0;
        /// `inline-size` variant, turns on single-axis inline size containment
        const INLINE_SIZE = 1 << 0;
        /// `block-size` variant, turns on single-axis block size containment, internal only
        const BLOCK_SIZE = 1 << 1;
        /// `layout` variant, turns on layout containment
        const LAYOUT = 1 << 2;
        /// `style` variant, turns on style containment
        const STYLE = 1 << 3;
        /// `paint` variant, turns on paint containment
        const PAINT = 1 << 4;
        /// 'size' variant, turns on size containment
        const SIZE = 1 << 5 | Contain::INLINE_SIZE.bits() | Contain::BLOCK_SIZE.bits();
        /// `content` variant, turns on layout and paint containment
        const CONTENT = 1 << 6 | Contain::LAYOUT.bits() | Contain::STYLE.bits() | Contain::PAINT.bits();
        /// `strict` variant, turns on all types of containment
        const STRICT = 1 << 7 | Contain::LAYOUT.bits() | Contain::STYLE.bits() | Contain::PAINT.bits() | Contain::SIZE.bits();
    }
}

impl crate::values::computed::ToComputedValue for Contain {
    type ComputedValue = Self;

    fn to_computed_value(&self, _: &crate::values::computed::Context) -> Self {
        let content = Self::LAYOUT | Self::STYLE | Self::PAINT;
        if *self == content {
            Self::CONTENT
        } else if *self == content | Self::SIZE {
            Self::STRICT
        } else {
            *self
        }
    }

    fn from_computed_value(value: &Self) -> Self {
        *value
    }
}

impl Parse for ContainIntrinsicSize {
    /// none | <length> | auto <length>
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        if let Ok(l) = input.try_parse(|i| NonNegativeLength::parse(context, i)) {
            return Ok(Self::Length(l));
        }

        if input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
            if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
                return Ok(Self::AutoNone);
            }

            let l = NonNegativeLength::parse(context, input)?;
            return Ok(Self::AutoLength(l));
        }

        input.expect_ident_matching("none")?;
        Ok(Self::None)
    }
}

impl Parse for MaxLines<PositiveInteger> {
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        let mut lines = None;
        let mut auto = false;

        loop {
            if lines.is_none()
                && let Ok(value) = input.try_parse(|i| PositiveInteger::parse(context, i))
            {
                lines = Some(value);
                continue;
            }

            if !auto && input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
                auto = true;
                continue;
            }

            break;
        }

        match (lines, auto) {
            (Some(value), true) => Ok(MaxLines::lines(value, true)),
            (Some(value), false) => Ok(MaxLines::lines(value, false)),
            (None, true) => Ok(MaxLines::auto()),
            (None, false) => Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError)),
        }
    }
}

impl Parse for LineClamp {
    fn parse(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
            return Ok(Self::none());
        }

        let mut lines = None;
        let mut auto = false;
        let mut block_ellipsis = None;

        loop {
            if lines.is_none()
                && let Ok(value) = input.try_parse(|i| PositiveInteger::parse(context, i))
            {
                lines = Some(value);
                continue;
            }
            if !auto && input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
                auto = true;
                continue;
            }
            if block_ellipsis.is_none()
                && let Ok(value) = input.try_parse(|i| BlockEllipsis::parse(context, i))
            {
                block_ellipsis = Some(value);
                continue;
            }

            break;
        }

        if lines.is_none() && !auto && block_ellipsis.is_none() {
            return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
        }

        let webkit_legacy = input
            .try_parse(|i| i.expect_ident_matching("-webkit-legacy"))
            .is_ok();

        let block_ellipsis = block_ellipsis.unwrap_or(BlockEllipsis::Ellipsis);
        let max_lines = match lines {
            Some(value) => MaxLines::lines(value, auto),
            None => MaxLines::auto(),
        };

        Ok(Self {
            max_lines,
            block_ellipsis,
            webkit_legacy,
        })
    }
}

impl LineClamp {
    /// Parses the legacy `-webkit-line-clamp` syntax.
    pub fn parse_legacy(context: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        if let Ok(value) =
            input.try_parse(|i| crate::values::specified::PositiveInteger::parse(context, i))
        {
            return Ok(Self {
                max_lines: MaxLines::lines(value, false),
                block_ellipsis: BlockEllipsis::Ellipsis,
                webkit_legacy: true,
            });
        }
        input.expect_ident_matching("none")?;
        Ok(Self::none())
    }

    /// Serializes the legacy `-webkit-line-clamp` syntax.
    #[cfg_attr(feature = "servo", allow(unused))]
    pub(crate) fn to_css_legacy<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: fmt::Write,
    {
        if self.is_none() {
            return dest.write_str("none");
        }

        if !self.webkit_legacy || !self.block_ellipsis.is_ellipsis() {
            return Ok(());
        }

        let Some(lines) = self.max_lines.lines_value() else {
            return Ok(());
        };

        lines.to_css(dest)
    }
}

/// https://drafts.csswg.org/css-contain-2/#content-visibility
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToAnimatedValue,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum ContentVisibility {
    /// `auto` variant, the element turns on layout containment, style containment, and paint
    /// containment. In addition, if the element is not relevant to the user (such as by being
    /// offscreen) it also skips its content
    Auto,
    /// `hidden` variant, the element skips its content
    Hidden,
    /// 'visible' variant, no effect
    Visible,
}

#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    MallocSizeOf,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    Parse,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[css(bitflags(
    single = "normal",
    mixed = "size,inline-size,scroll-state,anchored",
    validate_mixed = "Self::validate_mixed_flags",
))]
#[repr(C)]
/// Specified keyword values for the container-type property.
/// Spec: normal | [ [ size | inline-size ] || scroll-state ]
///
/// Container Queries are moved from css-contain-3 to css-conditional-5 in August 2022:
/// https://drafts.csswg.org/css-contain-3/#container-type
/// https://drafts.csswg.org/css-conditional-5/#container-type
pub struct ContainerType(u8);
bitflags! {
    impl ContainerType: u8 {
        /// The `normal` variant.
        const NORMAL = 0;
        /// The `inline-size` variant.
        const INLINE_SIZE = 1 << 0;
        /// The `size` variant.
        const SIZE = 1 << 1;
        /// The `scroll-state` variant.
        const SCROLL_STATE = 1 << 2;
        #[allow(missing_docs)]
        const ANCHORED = 1 << 3;
    }
}

impl ContainerType {
    fn validate_mixed_flags(&self) -> bool {
        // size and inline-size can't be mixed together.
        if self.contains(Self::SIZE | Self::INLINE_SIZE) {
            return false;
        }
        if self.contains(Self::SCROLL_STATE) && !crate::pref!("layout.css.scroll-state.enabled") {
            return false;
        }
        true
    }

    /// Is this container-type: normal?
    pub fn is_normal(self) -> bool {
        self == Self::NORMAL
    }

    /// Is this type containing size in any way?
    pub fn is_size_container_type(self) -> bool {
        self.intersects(Self::SIZE | Self::INLINE_SIZE)
    }
}

/// https://drafts.csswg.org/css-contain-3/#container-name
#[repr(transparent)]
#[derive(
    Clone,
    Debug,
    MallocSizeOf,
    PartialEq,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
pub struct ContainerName(#[css(iterable, if_empty = "none")] pub crate::OwnedSlice<CustomIdent>);

impl ContainerName {
    /// Return the `none` value.
    pub fn none() -> Self {
        Self(Default::default())
    }

    /// Returns whether this is the `none` value.
    pub fn is_none(&self) -> bool {
        self.0.is_empty()
    }

    fn parse_internal(input: &mut Parser, for_query: bool) -> Result<Self, ParseError> {
        let mut idents = vec![];
        let first = input.expect_ident()?;
        if !for_query && first.eq_ignore_ascii_case("none") {
            return Ok(Self::none());
        }
        const DISALLOWED_CONTAINER_NAMES: &[&str] = &["none", "not", "or", "and"];
        idents.push(CustomIdent::from_ident(first, DISALLOWED_CONTAINER_NAMES)?);
        if !for_query {
            while let Ok(name) =
                input.try_parse(|input| CustomIdent::parse(input, DISALLOWED_CONTAINER_NAMES))
            {
                idents.push(name);
            }
        }
        Ok(ContainerName(idents.into()))
    }

    /// https://github.com/w3c/csswg-drafts/issues/7203
    /// Only a single name allowed in @container rule.
    /// Disallow none for container-name in @container rule.
    pub fn parse_for_query(_: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        Self::parse_internal(input, /* for_query = */ true)
    }
}

impl Parse for ContainerName {
    fn parse(_: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        Self::parse_internal(input, /* for_query = */ false)
    }
}

/// A specified value for the `perspective` property.
pub type Perspective = GenericPerspective<NonNegativeLength>;

impl Perspective {
    /// Parses a `-webkit-perspective` value.
    pub(crate) fn parse_legacy(
        context: &ParserContext,
        input: &mut Parser,
    ) -> Result<Self, ParseError> {
        use crate::values::generics::NonNegative;
        use crate::values::specified::{AllowQuirks, Length};
        if let Ok(l) = input.try_parse(|input| {
            Length::parse_non_negative_quirky(context, input, AllowQuirks::Always)
        }) {
            return Ok(Self::Length(NonNegative(l)));
        }
        Self::parse(context, input)
    }
}

/// https://drafts.csswg.org/css-box/#propdef-float
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum Float {
    Left,
    Right,
    None,
    // https://drafts.csswg.org/css-logical-props/#float-clear
    InlineStart,
    InlineEnd,
}

impl Float {
    /// Returns true if `self` is not `None`.
    pub fn is_floating(self) -> bool {
        self != Self::None
    }
}

/// https://drafts.csswg.org/css2/#propdef-clear
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum Clear {
    None,
    Left,
    Right,
    Both,
    // https://drafts.csswg.org/css-logical-props/#float-clear
    InlineStart,
    InlineEnd,
}

/// https://drafts.csswg.org/css-exclusions/#propdef-wrap-flow
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum WrapFlow {
    Auto,
    Both,
    Start,
    End,
    Minimum,
    Maximum,
    Clear,
}

/// https://drafts.csswg.org/css-exclusions/#propdef-wrap-through
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum WrapThrough {
    Wrap,
    None,
}

/// https://drafts.csswg.org/css-ui/#propdef-resize
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToCss,
    ToShmem,
    ToTyped,
)]
pub enum Resize {
    None,
    Both,
    Horizontal,
    Vertical,
    // https://drafts.csswg.org/css-logical-1/#resize
    Inline,
    Block,
}

/// The value for the `appearance` property.
///
/// https://developer.mozilla.org/en-US/docs/Web/CSS/-moz-appearance
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    SpecifiedValueInfo,
    ToCss,
    ToComputedValue,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum Appearance {
    /// No appearance at all.
    None,
    /// Default appearance for the element.
    ///
    /// This value doesn't make sense for -moz-default-appearance, but we don't bother to guard
    /// against parsing it.
    Auto,
    /// A searchfield.
    Searchfield,
    /// A multi-line text field, e.g. HTML <textarea>.
    Textarea,
    /// A checkbox element.
    Checkbox,
    /// A radio element within a radio group.
    Radio,
    /// A dropdown list.
    Menulist,
    /// List boxes.
    Listbox,
    /// A horizontal meter bar.
    Meter,
    /// A horizontal progress bar.
    ProgressBar,
    /// A typical dialog button.
    Button,
    /// A single-line text field, e.g. HTML <input type=text>.
    Textfield,
    /// The dropdown button(s) that open up a dropdown list.
    MenulistButton,
    /// https://drafts.csswg.org/css-forms/#appearance
    #[parse(condition = "appearance_base_enabled")]
    Base,
    /// Only relevant to the <select> element and ::picker(select) pseudo-element, allowing them to
    /// be styled.
    #[parse(condition = "appearance_base_select_enabled")]
    BaseSelect,
    /// Menu Popup background.
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    Menupopup,
    /// The "arrowed" part of the dropdown button that open up a dropdown list.
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    MozMenulistArrowButton,
    /// For HTML's <input type=number>
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    NumberInput,
    /// For HTML's <input type=password>
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    PasswordInput,
    /// nsRangeFrame and its subparts
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    Range,
    /// The scrollbar slider
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    ScrollbarHorizontal,
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    ScrollbarVertical,
    /// A scrollbar button (up/down/left/right).
    /// Keep these in order (some code casts these values to `int` in order to
    /// compare them against each other).
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    ScrollbarbuttonUp,
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    ScrollbarbuttonDown,
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    ScrollbarbuttonLeft,
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    ScrollbarbuttonRight,
    /// The scrollbar thumb.
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    ScrollbarthumbHorizontal,
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    ScrollbarthumbVertical,
    /// The scroll corner
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    Scrollcorner,
    /// The up button of a spin control.
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    SpinnerUpbutton,
    /// The down button of a spin control.
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    SpinnerDownbutton,
    /// A single toolbar button (with no associated dropdown).
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    Toolbarbutton,
    /// A tooltip.
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    Tooltip,

    /// Sidebar appearance.
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    MozSidebar,

    /// Mac help button.
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    MozMacHelpButton,

    /// An appearance value for the root, so that we can get tinting and unified toolbar looks
    /// (which require a transparent gecko background) without really using the whole transparency
    /// set-up which otherwise loses window borders, see bug 1870481.
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    MozMacWindow,

    /// Windows themed window frame elements.
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    MozWindowButtonBox,
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    MozWindowButtonClose,
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    MozWindowButtonMaximize,
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    MozWindowButtonMinimize,
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    MozWindowButtonRestore,
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    MozWindowTitlebar,
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    MozWindowTitlebarMaximized,
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    MozWindowDecorations,

    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    MozMacDisclosureButtonClosed,
    #[parse(condition = "ParserContext::chrome_rules_enabled")]
    MozMacDisclosureButtonOpen,

    /// A themed focus outline (for outline:auto).
    ///
    /// This isn't exposed to CSS at all, just here for convenience.
    #[css(skip)]
    FocusOutline,

    /// A dummy variant that should be last to let the GTK widget do hackery.
    #[css(skip)]
    Count,
}

impl Appearance {
    /// Parses a `-moz-appearance` value.
    #[cfg_attr(feature = "servo", allow(unused))]
    pub(crate) fn parse_legacy(
        context: &ParserContext,
        input: &mut Parser,
    ) -> Result<Self, ParseError> {
        // TODO: Restrict the values we parse in the prefixed version.
        Self::parse(context, input)
    }
}

/// A kind of break between two boxes.
///
/// https://drafts.csswg.org/css-break/#break-between
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    SpecifiedValueInfo,
    ToCss,
    ToComputedValue,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum BreakBetween {
    Always,
    Auto,
    Page,
    Avoid,
    AvoidPage,
    AvoidColumn,
    AvoidRegion,
    Left,
    Right,
    /// pyro: `column` (CSS Fragmentation 3), forces a column break.
    Column,
    /// CSS Fragmentation 3 `region`.
    Region,
    /// css-break-4 `recto`: a forced page break to a right page (the page side follows the root's
    /// direction and writing mode), forcing the page break like `page` does here.
    Recto,
    /// css-break-4 `verso`: a forced page break to a left page.
    Verso,
}

impl BreakBetween {
    /// Parse a legacy break-between value for `page-break-{before,after}`.
    ///
    /// See https://drafts.csswg.org/css-break/#page-break-properties.
    #[cfg_attr(feature = "servo", allow(unused))]
    #[inline]
    pub(crate) fn parse_legacy(_: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        let break_value = BreakBetween::parse(input)?;
        match break_value {
            BreakBetween::Always => Ok(BreakBetween::Page),
            BreakBetween::Auto | BreakBetween::Avoid | BreakBetween::Left | BreakBetween::Right => {
                Ok(break_value)
            },
            BreakBetween::Page
            | BreakBetween::AvoidPage
            | BreakBetween::AvoidColumn
            | BreakBetween::AvoidRegion
            | BreakBetween::Column
            | BreakBetween::Region
            | BreakBetween::Recto
            | BreakBetween::Verso => Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError)),
        }
    }

    /// Serialize a legacy break-between value for `page-break-*`.
    ///
    /// See https://drafts.csswg.org/css-break/#page-break-properties.
    #[cfg_attr(feature = "servo", allow(unused))]
    pub(crate) fn to_css_legacy<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: Write,
    {
        match *self {
            BreakBetween::Auto | BreakBetween::Avoid | BreakBetween::Left | BreakBetween::Right => {
                self.to_css(dest)
            },
            BreakBetween::Page => dest.write_str("always"),
            BreakBetween::Always
            | BreakBetween::AvoidPage
            | BreakBetween::AvoidColumn
            | BreakBetween::AvoidRegion
            | BreakBetween::Column
            | BreakBetween::Region
            | BreakBetween::Recto
            | BreakBetween::Verso => Ok(()),
        }
    }
}

/// A kind of break within a box.
///
/// https://drafts.csswg.org/css-break/#break-within
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    SpecifiedValueInfo,
    ToCss,
    ToComputedValue,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum BreakWithin {
    Auto,
    Avoid,
    AvoidPage,
    AvoidColumn,
    AvoidRegion,
}

impl BreakWithin {
    /// Parse a legacy break-between value for `page-break-inside`.
    ///
    /// See https://drafts.csswg.org/css-break/#page-break-properties.
    #[cfg_attr(feature = "servo", allow(unused))]
    #[inline]
    pub(crate) fn parse_legacy(_: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        let break_value = BreakWithin::parse(input)?;
        match break_value {
            BreakWithin::Auto | BreakWithin::Avoid => Ok(break_value),
            BreakWithin::AvoidPage | BreakWithin::AvoidColumn | BreakWithin::AvoidRegion => {
                Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError))
            },
        }
    }

    /// Serialize a legacy break-between value for `page-break-inside`.
    ///
    /// See https://drafts.csswg.org/css-break/#page-break-properties.
    #[cfg_attr(feature = "servo", allow(unused))]
    pub(crate) fn to_css_legacy<W>(&self, dest: &mut CssWriter<W>) -> fmt::Result
    where
        W: Write,
    {
        match *self {
            BreakWithin::Auto | BreakWithin::Avoid => self.to_css(dest),
            BreakWithin::AvoidPage | BreakWithin::AvoidColumn | BreakWithin::AvoidRegion => Ok(()),
        }
    }
}

/// Values for `block-step-insert`: `margin-box | padding-box | content-box`.
///
/// <https://drafts.csswg.org/css-rhythm/#block-step-insert>
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum BlockStepInsert {
    MarginBox,
    PaddingBox,
    ContentBox,
}

/// Values for `block-step-align`: `auto | center | start | end`.
///
/// <https://drafts.csswg.org/css-rhythm/#block-step-align>
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum BlockStepAlign {
    Auto,
    Center,
    Start,
    End,
}

/// Values for `block-step-round`: `up | down | nearest`.
///
/// <https://drafts.csswg.org/css-rhythm/#block-step-round>
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum BlockStepRound {
    Up,
    Down,
    Nearest,
}

/// The value for the `overflow-x` / `overflow-y` properties.
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    Hash,
    MallocSizeOf,
    PartialEq,
    SpecifiedValueInfo,
    ToCss,
    ToComputedValue,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum Overflow {
    Visible,
    Hidden,
    Scroll,
    Auto,
    Clip,
}

// This can be derived once we remove or keep `-moz-hidden-unscrollable`
// indefinitely.
impl Parse for Overflow {
    fn parse(_: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        Ok(try_match_ident_ignore_ascii_case! { input,
            "visible" => Self::Visible,
            "hidden" => Self::Hidden,
            "scroll" => Self::Scroll,
            "auto" | "overlay" => Self::Auto,
            "clip" => Self::Clip,
            "-moz-hidden-unscrollable" if crate::pref!("layout.css.overflow-moz-hidden-unscrollable.enabled") => {
                Overflow::Clip
            },
        })
    }
}

impl Overflow {
    /// Return true if the value will create a scrollable box.
    #[inline]
    pub fn is_scrollable(&self) -> bool {
        matches!(*self, Self::Hidden | Self::Scroll | Self::Auto)
    }
    /// Convert the value to a scrollable value if it's not already scrollable.
    /// This maps `visible` to `auto` and `clip` to `hidden`.
    #[inline]
    pub fn to_scrollable(&self) -> Self {
        match *self {
            Self::Hidden | Self::Scroll | Self::Auto => *self,
            Self::Visible => Self::Auto,
            Self::Clip => Self::Hidden,
        }
    }
}

#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    MallocSizeOf,
    Parse,
    PartialEq,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(C)]
#[css(bitflags(
    single = "auto",
    mixed = "stable,both-edges",
    validate_mixed = "Self::has_stable"
))]
/// Values for scrollbar-gutter:
/// <https://drafts.csswg.org/css-overflow-3/#scrollbar-gutter-property>
pub struct ScrollbarGutter(u8);
bitflags! {
    impl ScrollbarGutter: u8 {
        /// `auto` variant. Just for convenience if there is no flag set.
        const AUTO = 0;
        /// `stable` variant.
        const STABLE = 1 << 0;
        /// `both-edges` variant.
        const BOTH_EDGES = 1 << 1;
    }
}

impl ScrollbarGutter {
    #[inline]
    fn has_stable(&self) -> bool {
        self.intersects(Self::STABLE)
    }
}

/// A specified value for the zoom property.
#[derive(
    Clone, Debug, MallocSizeOf, PartialEq, Parse, SpecifiedValueInfo, ToCss, ToShmem, ToTyped,
)]
#[allow(missing_docs)]
#[typed(todo_derive_fields)]
pub enum Zoom {
    Normal,
    /// An internal value that resets the effective zoom to 1. Used for scrollbar parts, which
    /// disregard zoom. We use this name because WebKit has this value exposed to the web.
    #[parse(condition = "ParserContext::in_ua_sheet")]
    Document,
    Value(NonNegativeNumberOrPercentage),
}

impl Zoom {
    /// Return a particular number value of the zoom property.
    #[inline]
    pub fn new_number(n: f32) -> Self {
        Self::Value(NonNegativeNumberOrPercentage::new_number(n))
    }
}

pub use crate::values::generics::box_::PositionProperty;

/// Whether an element lives in the top layer. Set by UA sheets.
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToAnimatedValue,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum TopLayer {
    None,
    Auto,
}

/// https://drafts.csswg.org/cssom-view/#propdef-scroll-behavior
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum ScrollBehavior {
    Auto,
    Smooth,
}

#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Deserialize, Eq, FromPrimitive, Hash, MallocSizeOf, Parse, PartialEq,
         Serialize, SpecifiedValueInfo, ToComputedValue, ToCss, ToResolvedValue, ToShmem, ToTyped)]
#[repr(u8)]
pub enum ScrollAxisLock {
    Auto,
    None,
}

/// https://drafts.fxtf.org/compositing/#isolation
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum Isolation {
    Auto,
    Isolate,
}

/// Which view transition names are scoped to this element (`none | all`, initially `none`,
/// as in Chrome).
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Eq, Hash, MallocSizeOf, Parse, PartialEq, SpecifiedValueInfo, ToComputedValue, ToCss, ToResolvedValue, ToShmem, ToTyped)]
#[repr(u8)]
pub enum ViewTransitionScope {
    None,
    All,
}

/// pyro: CSS View Transitions 2 `view-transition-group`: `normal | contain | nearest | <custom-ident>`.
#[allow(missing_docs)]
#[derive(Clone, Debug, Default, Eq, Hash, MallocSizeOf, PartialEq, SpecifiedValueInfo, ToComputedValue, ToCss, ToResolvedValue, ToShmem, ToTyped)]
pub enum ViewTransitionGroup {
    #[default]
    Normal,
    Contain,
    Nearest,
    CustomIdent(crate::values::CustomIdent),
}

impl Parse for ViewTransitionGroup {
    fn parse(
        _: &ParserContext,
        input: &mut Parser,
    ) -> Result<Self, ParseError> {
        if input.try_parse(|i| i.expect_ident_matching("normal")).is_ok() {
            return Ok(Self::Normal);
        }
        if input.try_parse(|i| i.expect_ident_matching("contain")).is_ok() {
            return Ok(Self::Contain);
        }
        if input.try_parse(|i| i.expect_ident_matching("nearest")).is_ok() {
            return Ok(Self::Nearest);
        }
        Ok(Self::CustomIdent(crate::values::CustomIdent::parse(
            input,
            &["normal", "contain", "nearest"],
        )?))
    }
}

/// https://drafts.csswg.org/css-transforms/#backface-visibility-property
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum BackfaceVisibility {
    Visible,
    Hidden,
}

/// Nonstandard (https://developer.mozilla.org/en-US/docs/Web/CSS/-moz-orient)
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum Orient {
    Inline,
    Block,
    Horizontal,
    Vertical,
}

/// https://drafts.csswg.org/css-box/#propdef-visibility
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToAnimatedValue,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum Visibility {
    Visible,
    Hidden,
    Collapse,
}

/// Whether flexbox visibility: collapse items use legacy -moz-box behavior or not.
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum BoxCollapse {
    Flex,
    Legacy,
}

/// https://drafts.csswg.org/css-writing-modes/#propdef-text-orientation
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum TextOrientation {
    Mixed,
    Upright,
    #[parse(aliases = "sideways-right")]
    Sideways,
}

/// https://drafts.csswg.org/css-images/#propdef-image-orientation
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum ImageOrientation {
    FromImage,
    None,
}

/// CSS Display 4 reading-flow keyword selected on a container.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Eq, MallocSizeOf, Parse, PartialEq, SpecifiedValueInfo, ToComputedValue, ToCss, ToResolvedValue, ToShmem, ToTyped)]
#[repr(u8)]
pub enum ReadingFlow {
    Normal,
    SourceOrder,
    FlexVisual,
    FlexFlow,
    GridRows,
    GridColumns,
    GridOrder,
    GridLanesFlow,
    GridLanesTrack,
    GridLanesOrder,
}

/// Whether the element's text is rendered aurally (CSS Speech Level 1).
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Eq, MallocSizeOf, Parse, PartialEq, SpecifiedValueInfo, ToComputedValue, ToCss, ToResolvedValue, ToShmem, ToTyped)]
#[repr(u8)]
pub enum Speak {
    Auto,
    Never,
    Always,
}

/// Controls interpolation between intrinsic sizing keywords and numeric sizes.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Deserialize, Eq, FromPrimitive, Hash, MallocSizeOf, Parse, PartialEq, Serialize, SpecifiedValueInfo, ToComputedValue, ToCss, ToResolvedValue, ToShmem, ToTyped)]
#[repr(u8)]
pub enum InterpolateSize {
    NumericOnly,
    AllowKeywords,
}

/// Nonstandard (https://developer.mozilla.org/en-US/docs/Web/CSS/box-align)
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum BoxAlign {
    Stretch,
    Start,
    Center,
    Baseline,
    End,
}

/// Nonstandard (https://developer.mozilla.org/en-US/docs/Web/CSS/box-direction)
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum BoxDirection {
    Normal,
    Reverse,
}

/// Nonstandard (https://developer.mozilla.org/en-US/docs/Web/CSS/box-orient)
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum BoxOrient {
    #[cfg_attr(feature = "gecko", parse(aliases = "inline-axis"))]
    Horizontal,
    #[cfg_attr(feature = "gecko", parse(aliases = "block-axis"))]
    Vertical,
}

/// Nonstandard (https://developer.mozilla.org/en-US/docs/Web/CSS/box-pack)
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum BoxPack {
    Start,
    Center,
    End,
    Justify,
}

/// https://drafts.csswg.org/css-writing-modes/#propdef-direction
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum DirectionProperty {
    Ltr,
    Rtl,
}

/// pyro: the `scroll-marker-group` property (CSS Overflow 5): whether a scroll container
/// generates a `::scroll-marker-group` box, and on which side of its own box it goes.
/// `none | [ [ before | after ] || [ links | tabs ] ]` (the mode after the side: `links after` is
/// invalid, as Chrome; the computed value always names the mode, `links` by default).
/// https://drafts.csswg.org/css-overflow-5/#scroll-marker-group-property
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    Hash,
    MallocSizeOf,
    PartialEq,
    SpecifiedValueInfo,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[css(bitflags(
    single = "none",
    mixed = "before,after,links,tabs",
    validate_mixed = "Self::validate_mixed_flags",
))]
#[repr(C)]
pub struct ScrollMarkerGroup(u8);
bitflags! {
    impl ScrollMarkerGroup: u8 {
        /// No group.
        const NONE = 0;
        /// The group box goes before the scroll container's box.
        const BEFORE = 1 << 0;
        /// The group box goes after the scroll container's box.
        const AFTER = 1 << 1;
        /// The markers are links (the focus model).
        const LINKS = 1 << 2;
        /// The markers are tabs (the focus model).
        const TABS = 1 << 3;
    }
}

impl Parse for ScrollMarkerGroup {
    fn parse(_: &ParserContext, input: &mut Parser) -> Result<Self, ParseError> {
        if input.try_parse(|i| i.expect_ident_matching("none")).is_ok() {
            return Ok(Self::NONE);
        }
        let mut result = Self::NONE;
        // The side first, then the mode (either alone is valid).
        if input.try_parse(|i| i.expect_ident_matching("before")).is_ok() {
            result |= Self::BEFORE;
        } else if input.try_parse(|i| i.expect_ident_matching("after")).is_ok() {
            result |= Self::AFTER;
        }
        if input.try_parse(|i| i.expect_ident_matching("links")).is_ok() {
            result |= Self::LINKS;
        } else if input.try_parse(|i| i.expect_ident_matching("tabs")).is_ok() {
            result |= Self::TABS;
        }
        if result == Self::NONE {
            return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
        }
        Ok(result)
    }
}

impl crate::values::computed::ToComputedValue for ScrollMarkerGroup {
    type ComputedValue = Self;

    /// The computed value names the mode: `before` is `before links`.
    fn to_computed_value(&self, _: &crate::values::computed::Context) -> Self {
        if self.generates_group() && !self.intersects(Self::LINKS | Self::TABS) {
            *self | Self::LINKS
        } else {
            *self
        }
    }

    fn from_computed_value(value: &Self) -> Self {
        *value
    }
}

impl ScrollMarkerGroup {
    #[allow(dead_code)]
    fn validate_mixed_flags(&self) -> bool {
        !self.contains(Self::BEFORE | Self::AFTER) && !self.contains(Self::LINKS | Self::TABS)
    }

    /// Whether the scroll container generates a group box (a side given).
    pub fn generates_group(self) -> bool {
        self.intersects(Self::BEFORE | Self::AFTER)
    }

    /// Whether the group box goes before the scroll container's box.
    pub fn is_before(self) -> bool {
        self.contains(Self::BEFORE)
    }
}

/// pyro: the `scroll-target-group` property (CSS Overflow 5): `none | auto`. With `auto`, the
/// element's links to elements of the document are scroll markers.
/// https://drafts.csswg.org/css-overflow-5/#scroll-target-group
#[allow(missing_docs)]
#[derive(
    Clone,
    Copy,
    Debug,
    Deserialize,
    Eq,
    FromPrimitive,
    Hash,
    MallocSizeOf,
    Parse,
    PartialEq,
    Serialize,
    SpecifiedValueInfo,
    ToComputedValue,
    ToCss,
    ToResolvedValue,
    ToShmem,
    ToTyped,
)]
#[repr(u8)]
pub enum ScrollTargetGroup {
    None,
    Auto,
}
