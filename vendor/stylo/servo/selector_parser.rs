/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#![deny(missing_docs)]

//! Servo's selector parser.

use crate::FxHashMap;
use crate::attr::{AttrIdentifier, AttrValue};
use crate::computed_value_flags::ComputedValueFlags;
use crate::derives::*;
use crate::dom::{OpaqueNode, TElement, TNode};
use crate::invalidation::element::document_state::InvalidationMatchingData;
use crate::invalidation::element::element_wrapper::ElementSnapshot;
use crate::properties::longhands::display::computed_value::T as Display;
use crate::properties::{ComputedValues, PropertyFlags};
use crate::selector_parser::AttrValue as SelectorAttrValue;
use crate::selector_parser::{PseudoElementCascadeType, SelectorParser};
use crate::values::{AtomIdent, AtomString};
use crate::{Atom, CaseSensitivityExt, LocalName, Namespace, Prefix};
use cssparser::{Parser as CssParser, ToCss, match_ignore_ascii_case, serialize_identifier};
use dom::{DocumentState, ElementState};
use selectors::attr::{AttrSelectorOperation, CaseSensitivity, NamespaceConstraint};
use selectors::parser::SelectorParseErrorKind;
use std::fmt;
use std::ops::{Deref, DerefMut};
use style_traits::{ParseError, StyleParseErrorKind};

/// A pseudo-element, both public and private.
///
/// NB: If you add to this list, be sure to update `each_simple_pseudo_element` too.
#[derive(
    Clone, Debug, Deserialize, Eq, Hash, MallocSizeOf, PartialEq, Serialize, ToShmem,
)]
#[allow(missing_docs)]
#[repr(u8)]
pub enum PseudoElement {
    // Eager pseudos. Keep these first so that eager_index() works.
    After = 0,
    Before,
    Selection,
    // Make sure the UA sheet has the !important rules some of the
    // APPLIES_TO_PLACEHOLDER properties expect!
    FirstLetter,
    FirstLine,
    WebkitScrollbar,
    WebkitScrollbarVertical,
    WebkitScrollbarHorizontal,

    // Non-eager pseudos.
    Backdrop,
    DetailsContent,
    Marker,
    // pyro: CSS Overflow 5's scroll markers and scroll buttons, and Multi-column 2's `::column`
    // (whose only use is `::column::scroll-marker`). Every `::scroll-button()` rule is filed under
    // `ScrollButtonAll` (`rule_map_key`); a button's node matches the argument (`scroll_button_matches`).
    ScrollMarkerGroup,
    ScrollMarker,
    Column,
    ScrollButtonAll,
    ScrollButtonBlockStart,
    ScrollButtonInlineStart,
    ScrollButtonInlineEnd,
    ScrollButtonBlockEnd,
    ScrollButtonUp,
    ScrollButtonDown,
    ScrollButtonLeft,
    ScrollButtonRight,
    // pyro: CSS Pseudo-Elements 4's `::target-text`, and the Custom Highlight API's
    // `::highlight(<name>)`, its name by `highlight_name_id` (every rule is filed under
    // `Highlight(ANY_HIGHLIGHT)`, `rule_map_key`; a lazy style for one name matches it with a
    // `matching_fn`). Both are styled lazily, when highlights are painted.
    TargetText,
    SpellingError,
    GrammarError,
    SearchText,
    Checkmark,
    Highlight(u16),
    ViewTransition,
    ViewTransitionGroup(#[ignore_malloc_size_of = "Arc"] crate::ArcSlice<Atom>),
    ViewTransitionGroupChildren(#[ignore_malloc_size_of = "Arc"] crate::ArcSlice<Atom>),
    ViewTransitionPair(#[ignore_malloc_size_of = "Arc"] crate::ArcSlice<Atom>),
    ViewTransitionOld(#[ignore_malloc_size_of = "Arc"] crate::ArcSlice<Atom>),
    ViewTransitionNew(#[ignore_malloc_size_of = "Arc"] crate::ArcSlice<Atom>),
    // pyro: CSS Form Control Styling's `::picker(select)` and `::picker-icon`, and Chrome's
    // `::-webkit-slider-thumb`: parsed (so `@supports selector()` knows them) but styled by nothing.
    PickerSelect,
    PickerIcon,
    InterestButton,
    // pyro: a permission element's icon (WICG PEPC, tentative): `getComputedStyle(el, "::permission-icon")`
    // reads the style it would have (its `fill` is the element's text color unless set).
    PermissionIcon,
    WebkitSliderThumb,
    WebkitScrollbarThumb,
    WebkitScrollbarTrack,
    WebkitScrollbarTrackPiece,
    WebkitScrollbarButton,
    WebkitScrollbarCorner,
    WebkitResizer,
    /// pyro: a `::-webkit-<name>` Chrome does not implement, in its lowercase name (the
    /// identifier, unescaped). Valid so a rule that names one keeps its other selectors
    /// (Selectors 4 § 3.3 compat; WPT css/selectors/webkit-pseudo-element); it styles nothing.
    UnknownWebkit(#[ignore_malloc_size_of = "Atom"] Atom),
    /// pyro: WebVTT's `::cue` without an argument, valid wherever a pseudo-element is (it follows
    /// `::part()`, WPT css-shadow part/pseudo-elements-after-part); no cue is rendered, so it styles
    /// nothing. (`::cue(<selector>)` is the DOM's own selector parser's, `select.rs`.)
    Cue,

    // Implemented pseudos. These pseudo elements are representing the
    // elements within an UA shadow DOM, and matching the elements with
    // their appropriate styles.
    ColorSwatch,
    FileSelectorButton,
    Placeholder,
    SliderFill,
    SliderThumb,
    SliderTrack,
    MozProgressBar,

    // Private, Servo-specific implemented pseudos. Only matchable in UA sheet.
    ServoTextControlInnerContainer,
    ServoTextControlInnerEditor,

    // Other Servo-specific pseudos.
    ServoAnonymousBox,
    ServoAnonymousTable,
    ServoAnonymousTableCell,
    ServoAnonymousTableRow,
    ServoTableGrid,
    ServoTableWrapper,
}

/// The count of all pseudo-elements.
pub const PSEUDO_COUNT: usize = PseudoElement::ServoTableWrapper.discriminant() as usize + 1;

/// pyro: the `Highlight` argument rules for any `::highlight()` are filed under; names get ids
/// from 1 (`highlight_name_id`).
pub const ANY_HIGHLIGHT: u16 = 0;

static HIGHLIGHT_NAMES: std::sync::RwLock<Vec<Atom>> = std::sync::RwLock::new(Vec::new());

/// Parses a highlight name selector shared by stylesheet and CSSOM queries.
pub fn highlight_selector(input: &mut CssParser) -> Result<PseudoElement, ParseError> {
    let id = if input.try_parse(|input| input.expect_delim('*')).is_ok() {
        ANY_HIGHLIGHT
    } else {
        highlight_name_id(&crate::values::CustomIdent::parse(input, &[])?.0)
    };
    input.expect_exhausted()?;
    Ok(PseudoElement::Highlight(id))
}

/// Parses the named transition selector argument, preserving escaped wildcard identifiers.
pub fn transition_selector(kind: &str, input: &mut CssParser) -> Result<PseudoElement, ParseError> {
    use crate::values::CustomIdent;
    let bad = || ParseError::custom(StyleParseErrorKind::UnspecifiedError);
    let ctor: fn(crate::ArcSlice<Atom>) -> PseudoElement = match kind {
        "view-transition-group" => PseudoElement::ViewTransitionGroup,
        "view-transition-group-children" => PseudoElement::ViewTransitionGroupChildren,
        "view-transition-image-pair" => PseudoElement::ViewTransitionPair,
        "view-transition-old" => PseudoElement::ViewTransitionOld,
        "view-transition-new" => PseudoElement::ViewTransitionNew,
        _ => return Err(bad()),
    };
    input.skip_whitespace();
    let name = if input.try_parse(|p| p.expect_delim('*')).is_ok() { Some(Atom::from("")) }
        else { input.try_parse(|p| CustomIdent::parse(p, &[])).ok().map(|id| id.0) };
    let required_class = name.is_none();
    let mut parts = vec![name.unwrap_or_else(|| Atom::from(""))];
    while !input.is_exhausted() {
        if parts.len() > 32 || !matches!(input.next_including_whitespace()?, cssparser::Token::Delim('.')) { return Err(bad()); }
        let cssparser::Token::Ident(name) = input.next_including_whitespace()? else { return Err(bad()); };
        parts.push(CustomIdent::from_ident(name, &[])?.0);
    }
    if (required_class && parts.len() == 1) || parts.iter().map(|atom| atom.len()).sum::<usize>() > 1024 { return Err(bad()); }
    if parts.len() == 1 && parts[0].is_empty() { parts.clear(); }
    Ok(ctor(crate::ArcSlice::from_iter(parts.into_iter())))
}

/// pyro: the id of a `::highlight()` name (ids live as long as the process; names are few).
pub fn highlight_name_id(name: &Atom) -> u16 {
    if let Some(index) = HIGHLIGHT_NAMES.read().unwrap().iter().position(|n| n == name) {
        return index as u16 + 1;
    }
    let mut names = HIGHLIGHT_NAMES.write().unwrap();
    if let Some(index) = names.iter().position(|n| n == name) {
        return index as u16 + 1;
    }
    if names.len() >= u16::MAX as usize - 1 {
        return u16::MAX;
    }
    names.push(name.clone());
    names.len() as u16
}

/// pyro: the name of a `::highlight()` id (`None` for `ANY_HIGHLIGHT` or an unknown id).
pub fn highlight_name(id: u16) -> Option<Atom> {
    let index = (id as usize).checked_sub(1)?;
    HIGHLIGHT_NAMES.read().unwrap().get(index).cloned()
}

impl ToCss for PseudoElement {
    fn to_css<W>(&self, dest: &mut W) -> fmt::Result
    where
        W: fmt::Write,
    {
        use self::PseudoElement::*;
        dest.write_str(match *self {
            After => "::after",
            Before => "::before",
            Selection => "::selection",
            FirstLetter => "::first-letter",
            FirstLine => "::first-line",
            Backdrop => "::backdrop",
            DetailsContent => "::details-content",
            Marker => "::marker",
            ScrollMarkerGroup => "::scroll-marker-group",
            ScrollMarker => "::scroll-marker",
            Column => "::column",
            ScrollButtonAll => "::scroll-button(*)",
            ScrollButtonBlockStart => "::scroll-button(block-start)",
            ScrollButtonInlineStart => "::scroll-button(inline-start)",
            ScrollButtonInlineEnd => "::scroll-button(inline-end)",
            ScrollButtonBlockEnd => "::scroll-button(block-end)",
            ScrollButtonUp => "::scroll-button(up)",
            ScrollButtonDown => "::scroll-button(down)",
            ScrollButtonLeft => "::scroll-button(left)",
            ScrollButtonRight => "::scroll-button(right)",
            TargetText => "::target-text",
            SpellingError => "::spelling-error",
            GrammarError => "::grammar-error",
            SearchText => "::search-text",
            Checkmark => "::checkmark",
            ViewTransition => "::view-transition",
            ViewTransitionGroup(ref parts) | ViewTransitionGroupChildren(ref parts) | ViewTransitionPair(ref parts) | ViewTransitionOld(ref parts) | ViewTransitionNew(ref parts) => {
                dest.write_str(match self {
                    ViewTransitionGroup(_) => "::view-transition-group(",
                    ViewTransitionGroupChildren(_) => "::view-transition-group-children(",
                    ViewTransitionPair(_) => "::view-transition-image-pair(",
                    ViewTransitionOld(_) => "::view-transition-old(",
                    _ => "::view-transition-new(",
                })?;
                if parts.is_empty() { dest.write_char('*')?; } else {
                    for (index, part) in parts.iter().enumerate() {
                        if index > 0 { dest.write_char('.')?; }
                        if part.is_empty() { dest.write_char('*')?; } else { serialize_identifier(part, dest)?; }
                    }
                }
                return dest.write_char(')');
            },
            Highlight(id) => {
                dest.write_str("::highlight(")?;
                if id == ANY_HIGHLIGHT {
                    dest.write_char('*')?;
                } else if let Some(name) = highlight_name(id) {
                    serialize_identifier(&name.to_string(), dest)?;
                }
                return dest.write_char(')');
            },
            PickerSelect => "::picker(select)",
            PickerIcon => "::picker-icon",
            InterestButton => "::interest-button",
            PermissionIcon => "::permission-icon",
            WebkitSliderThumb => "::-webkit-slider-thumb",
            WebkitScrollbar | WebkitScrollbarVertical | WebkitScrollbarHorizontal => "::-webkit-scrollbar",
            WebkitScrollbarThumb => "::-webkit-scrollbar-thumb",
            WebkitScrollbarTrack => "::-webkit-scrollbar-track",
            WebkitScrollbarTrackPiece => "::-webkit-scrollbar-track-piece",
            WebkitScrollbarButton => "::-webkit-scrollbar-button",
            WebkitScrollbarCorner => "::-webkit-scrollbar-corner",
            WebkitResizer => "::-webkit-resizer",
            Cue => "::cue",
            UnknownWebkit(ref name) => {
                dest.write_str("::")?;
                return serialize_identifier(name, dest);
            },
            ColorSwatch => "::color-swatch",
            FileSelectorButton => "::file-selector-button",
            Placeholder => "::placeholder",
            SliderFill => "::slider-fill",
            SliderTrack => "::slider-track",
            SliderThumb => "::slider-thumb",
            MozProgressBar => "::-moz-progress-bar",
            ServoTextControlInnerContainer => "::-servo-text-control-inner-container",
            ServoTextControlInnerEditor => "::-servo-text-control-inner-editor",
            ServoAnonymousBox => "::-servo-anonymous-box",
            ServoAnonymousTable => "::-servo-anonymous-table",
            ServoAnonymousTableCell => "::-servo-anonymous-table-cell",
            ServoAnonymousTableRow => "::-servo-anonymous-table-row",
            ServoTableGrid => "::-servo-table-grid",
            ServoTableWrapper => "::-servo-table-wrapper",
        })
    }
}

impl ::selectors::parser::PseudoElement for PseudoElement {
    fn is_in_pseudo_element_tree(&self) -> bool { self.transition_argument().is_some() }
    fn specificity_count(&self) -> u32 {
        u32::from(!matches!(self, Self::Highlight(ANY_HIGHLIGHT)) && !self.transition_argument().is_some_and(|parts| parts.is_empty()))
    }
    fn parses_as_element_backed(&self) -> bool {
        matches!(self, Self::DetailsContent)
    }

    // pyro: `::picker(select)` is followed by the pseudo-elements of its own boxes and by another
    // `::picker(select)` (`::picker(select)::before`, WPT css-forms parsing/picker-select-pseudo-element)
    // but is not styled as an element-backed pseudo-element (`is_element_backed`).
    fn allows_pseudo_element_after(&self) -> bool {
        matches!(self, Self::PickerSelect)
    }

    // pyro: `::search-text:current` (the match find-in-page is on, CSS Pseudo-Elements 4 § 3.6) is
    // the one state pseudo-class a highlight pseudo-element takes; it never matches here.
    fn accepts_highlight_state(&self) -> bool {
        matches!(self, Self::SearchText)
    }

    // pyro: `::before::marker` and `::after::marker` (CSS Pseudo-Elements 4 § 4.1): the marker
    // of a `::before` or `::after` box that is a list item.
    fn valid_after_before_or_after(&self) -> bool {
        matches!(self, Self::Marker | Self::ScrollMarker | Self::Column)
    }

    // pyro: `::column` lets `::scroll-marker` follow it as `::before` and `::after` let
    // `::marker` (`::column::scroll-marker`, Multi-column 2 § 4.8).
    fn is_before_or_after(&self) -> bool {
        matches!(self, Self::Before | Self::After | Self::Column)
    }

    // pyro: `::scroll-marker:target-current`, `::scroll-button(*):disabled`, and the user action
    // states, match the pseudo-element's own state (its box node's, `blitz-dom`). `::column`
    // does not (`::column:hover` is invalid, Multi-column 2 § 4.8): `::column::scroll-marker:target-current`
    // stays valid because the selector parser lets a stateful pseudo-element clear the flag.
    fn accepts_state_pseudo_classes(&self) -> bool {
        self.is_in_pseudo_element_tree()
            || self.is_scroll_marker()
            || *self == Self::ScrollMarkerGroup
            || self.is_scroll_button()
            || matches!(self, Self::Before | Self::After | Self::Marker | Self::InterestButton | Self::DetailsContent | Self::UnknownWebkit(_) | Self::FileSelectorButton | Self::WebkitScrollbar | Self::WebkitScrollbarThumb | Self::WebkitScrollbarTrack | Self::WebkitScrollbarTrackPiece | Self::WebkitScrollbarButton | Self::WebkitScrollbarCorner | Self::WebkitResizer)
    }

    // pyro: `::slotted()` can be followed by a tree-abiding pseudo-element (CSS Scoping 1 § 3.2.2),
    // and, as in Blink, by the pseudo-elements of form controls and `<details>`
    // (`::slotted(span)::before`, `::slotted(*)::placeholder`). Upstream (the trait's default)
    // dropped such rules. `::backdrop` is tree-abiding too (CSS Position 4 § 4.3; WPT css-position
    // `backdrop-tree-abiding-slotted`).
    //
    // pyro: and the pseudo-elements CSS Forms 1 and CSS Overflow 5 add (`::slotted(*)::checkmark`,
    // `::picker-icon`, `::picker(select)`, `::scroll-marker-group`, `::scroll-marker`,
    // `::scroll-button()`; WPT css-shadow slotted-parsing).
    fn valid_after_slotted(&self) -> bool {
        self.is_scroll_button()
            || matches!(
                self,
                Self::Before
                    | Self::After
                    | Self::Marker
                    | Self::Backdrop
                    | Self::Placeholder
                    | Self::FileSelectorButton
                    | Self::DetailsContent
                    | Self::Checkmark
                    | Self::PickerIcon
                    | Self::PickerSelect
                    | Self::PermissionIcon
                    | Self::InterestButton
                    | Self::ScrollMarkerGroup
                    | Self::ScrollMarker
            )
    }
}

/// The number of eager pseudo-elements. Keep this in sync with cascade_type.
pub const EAGER_PSEUDO_COUNT: usize = 8;

impl PseudoElement {
    /// Builds the name and classes owned by a generated view-transition box.
    pub fn transition_box_argument(name: &str, classes: &[Atom]) -> Option<crate::ArcSlice<Atom>> {
        if classes.len() > 32 || name.len() + classes.iter().map(|class| class.len()).sum::<usize>() > 1024 { return None; }
        let mut parts = vec![Atom::from(name)];
        parts.extend_from_slice(classes);
        Some(crate::ArcSlice::from_iter(parts.into_iter()))
    }
    /// Name and classes for a named transition pseudo; empty for the universal selector.
    pub fn transition_argument(&self) -> Option<&crate::ArcSlice<Atom>> {
        use PseudoElement::*;
        match self { ViewTransitionGroup(parts) | ViewTransitionGroupChildren(parts) | ViewTransitionPair(parts) | ViewTransitionOld(parts) | ViewTransitionNew(parts) => Some(parts), _ => None }
    }

    /// Matches a transition pseudo box against a rule within its kind's rule map.
    pub fn matches_transition_selector(&self, selector: &Self) -> bool {
        if self.discriminant() != selector.discriminant() { return false; }
        let (Some(actual), Some(pattern)) = (self.transition_argument(), selector.transition_argument()) else { return self == selector; };
        if pattern.is_empty() { return true; }
        if actual.is_empty() { return false; }
        (pattern[0].is_empty() || pattern[0] == actual[0]) && pattern[1..].iter().all(|class| actual[1..].contains(class))
    }
    /// Gets the canonical index of this eagerly-cascaded pseudo-element.
    #[inline]
    pub fn eager_index(&self) -> usize {
        debug_assert!(self.is_eager());
        self.discriminant() as usize
    }

    /// pyro: the variant's tag (`Highlight` carries a name id, so no `as` cast).
    #[inline]
    pub const fn discriminant(&self) -> u8 {
        // SAFETY: a `#[repr(u8)]` enum starts with its `u8` tag.
        unsafe { *(self as *const Self as *const u8) }
    }

    /// An index for this pseudo-element to be indexed in an enumerated array.
    #[inline]
    pub fn index(&self) -> usize {
        self.discriminant() as usize
    }

    /// An array of `None`, one per pseudo-element.
    pub fn pseudo_none_array<T>() -> [Option<T>; PSEUDO_COUNT] {
        // pyro: more than 32 pseudo-elements, past `Default` for arrays.
        std::array::from_fn(|_| None)
    }

    /// Creates a pseudo-element from an eager index.
    #[inline]
    pub fn from_eager_index(i: usize) -> Self {
        const _: () = assert!(EAGER_PSEUDO_COUNT <= (u8::MAX as usize));
        assert!(i < EAGER_PSEUDO_COUNT);
        let result = match i {
            0 => PseudoElement::After,
            1 => PseudoElement::Before,
            2 => PseudoElement::Selection,
            3 => PseudoElement::FirstLetter,
            4 => PseudoElement::FirstLine,
            5 => PseudoElement::WebkitScrollbar,
            6 => PseudoElement::WebkitScrollbarVertical,
            _ => PseudoElement::WebkitScrollbarHorizontal,
        };
        debug_assert!(result.is_eager());
        debug_assert_eq!(result.eager_index(), i);
        result
    }

    /// Whether the current pseudo element is ::before or ::after.
    #[inline]
    pub fn is_before_or_after(&self) -> bool {
        self.is_before() || self.is_after()
    }

    /// Whether this is an unknown ::-webkit- pseudo-element.
    #[inline]
    pub fn is_unknown_webkit_pseudo_element(&self) -> bool {
        matches!(self, PseudoElement::UnknownWebkit(_))
    }

    /// Whether this pseudo-element is the ::marker pseudo.
    #[inline]
    pub fn is_marker(&self) -> bool {
        *self == PseudoElement::Marker
    }

    /// pyro: whether this pseudo-element is `::scroll-marker`.
    #[inline]
    pub fn is_scroll_marker(&self) -> bool {
        *self == PseudoElement::ScrollMarker
    }

    /// pyro: whether this pseudo-element is a `::scroll-button()`, whatever its argument.
    #[inline]
    pub fn is_scroll_button(&self) -> bool {
        matches!(
            *self,
            PseudoElement::ScrollButtonAll
                | PseudoElement::ScrollButtonBlockStart
                | PseudoElement::ScrollButtonInlineStart
                | PseudoElement::ScrollButtonInlineEnd
                | PseudoElement::ScrollButtonBlockEnd
                | PseudoElement::ScrollButtonUp
                | PseudoElement::ScrollButtonDown
                | PseudoElement::ScrollButtonLeft
                | PseudoElement::ScrollButtonRight
        )
    }

    /// pyro: the key a rule for this pseudo-element is filed under in the stylist's maps: every
    /// `::scroll-button()` rule under `::scroll-button(*)`, as which a button's box is styled (its
    /// node then matches each rule's argument against its direction).
    #[inline]
    pub fn rule_map_key(&self) -> PseudoElement {
        use PseudoElement::*;
        match self {
            ViewTransitionGroup(_) => return ViewTransitionGroup(Default::default()),
            ViewTransitionGroupChildren(_) => return ViewTransitionGroupChildren(Default::default()),
            ViewTransitionPair(_) => return ViewTransitionPair(Default::default()),
            ViewTransitionOld(_) => return ViewTransitionOld(Default::default()),
            ViewTransitionNew(_) => return ViewTransitionNew(Default::default()),
            _ => (),
        }
        if self.scrollbar_orientation().is_some() {
            PseudoElement::WebkitScrollbar
        } else if self.is_scroll_button() {
            PseudoElement::ScrollButtonAll
        } else if self.is_highlight() {
            PseudoElement::Highlight(ANY_HIGHLIGHT)
        } else {
            self.clone()
        }
    }

    /// State used when cascading a custom scrollbar for a physical axis.
    pub fn scrollbar_orientation(&self) -> Option<NonTSPseudoClass> {
        match self {
            Self::WebkitScrollbarVertical => Some(NonTSPseudoClass::ScrollbarVertical),
            Self::WebkitScrollbarHorizontal => Some(NonTSPseudoClass::ScrollbarHorizontal),
            _ => None,
        }
    }

    /// Whether this pseudo-element is the ::selection pseudo.
    #[inline]
    pub fn is_selection(&self) -> bool {
        *self == PseudoElement::Selection
    }

    /// Whether this pseudo-element is the ::before pseudo.
    #[inline]
    pub fn is_before(&self) -> bool {
        *self == PseudoElement::Before
    }

    /// Whether this pseudo-element is the ::after pseudo.
    #[inline]
    pub fn is_after(&self) -> bool {
        *self == PseudoElement::After
    }

    /// Whether the current pseudo element is :first-letter
    #[inline]
    pub fn is_first_letter(&self) -> bool {
        *self == PseudoElement::FirstLetter
    }

    /// Whether the current pseudo element is :first-line
    #[inline]
    pub fn is_first_line(&self) -> bool {
        *self == PseudoElement::FirstLine
    }

    /// Whether this pseudo-element is representing the color swatch
    /// inside an `<input>` element.
    #[inline]
    pub fn is_color_swatch(&self) -> bool {
        *self == PseudoElement::ColorSwatch
    }

    /// Whether this pseudo-element is eagerly-cascaded.
    #[inline]
    pub fn is_eager(&self) -> bool {
        self.cascade_type() == PseudoElementCascadeType::Eager
    }

    /// Whether this pseudo-element is lazily-cascaded.
    #[inline]
    pub fn is_lazy(&self) -> bool {
        self.cascade_type() == PseudoElementCascadeType::Lazy
    }

    /// Whether this pseudo-element is for an anonymous box.
    pub fn is_anon_box(&self) -> bool {
        self.is_precomputed()
    }

    /// Whether this pseudo-element skips flex/grid container display-based
    /// fixup.
    #[inline]
    pub fn skip_item_display_fixup(&self) -> bool {
        !self.is_before_or_after()
    }

    /// Whether this pseudo-element is precomputed.
    #[inline]
    pub fn is_precomputed(&self) -> bool {
        self.cascade_type() == PseudoElementCascadeType::Precomputed
    }

    /// Returns which kind of cascade type has this pseudo.
    ///
    /// See the documentation for `PseudoElementCascadeType` for how we choose
    /// which cascade type to use.
    ///
    /// Note: Keep eager pseudos in sync with `EAGER_PSEUDO_COUNT` and
    /// `EMPTY_PSEUDO_ARRAY` in `style/data.rs`
    #[inline]
    pub fn cascade_type(&self) -> PseudoElementCascadeType {
        match *self {
            PseudoElement::After
            | PseudoElement::Before
            | PseudoElement::FirstLetter
            | PseudoElement::FirstLine
            | PseudoElement::WebkitScrollbar
            | PseudoElement::WebkitScrollbarVertical
            | PseudoElement::WebkitScrollbarHorizontal
            | PseudoElement::Selection => PseudoElementCascadeType::Eager,
            PseudoElement::Backdrop
            | PseudoElement::ColorSwatch
            | PseudoElement::FileSelectorButton
            | PseudoElement::Marker
            | PseudoElement::Placeholder
            | PseudoElement::DetailsContent
            | PseudoElement::SliderFill
            | PseudoElement::SliderThumb
            | PseudoElement::SliderTrack
            | PseudoElement::MozProgressBar
            | PseudoElement::ServoTextControlInnerContainer
            | PseudoElement::ServoTextControlInnerEditor
            | PseudoElement::ScrollMarkerGroup
            | PseudoElement::ScrollMarker
            | PseudoElement::Column
            | PseudoElement::ScrollButtonAll
            | PseudoElement::ScrollButtonBlockStart
            | PseudoElement::ScrollButtonInlineStart
            | PseudoElement::ScrollButtonInlineEnd
            | PseudoElement::ScrollButtonBlockEnd
            | PseudoElement::ScrollButtonUp
            | PseudoElement::ScrollButtonDown
            | PseudoElement::ScrollButtonLeft
            | PseudoElement::ScrollButtonRight
            | PseudoElement::TargetText
            | PseudoElement::SpellingError | PseudoElement::GrammarError
            | PseudoElement::SearchText | PseudoElement::Checkmark
            | PseudoElement::ViewTransition | PseudoElement::ViewTransitionGroup(_) | PseudoElement::ViewTransitionGroupChildren(_) | PseudoElement::ViewTransitionPair(_) | PseudoElement::ViewTransitionOld(_) | PseudoElement::ViewTransitionNew(_)
            | PseudoElement::PickerSelect
            | PseudoElement::PickerIcon
            | PseudoElement::InterestButton
            | PseudoElement::PermissionIcon
            | PseudoElement::WebkitSliderThumb
            | PseudoElement::WebkitScrollbarThumb
            | PseudoElement::WebkitScrollbarTrack
            | PseudoElement::WebkitScrollbarTrackPiece
            | PseudoElement::WebkitScrollbarButton
            | PseudoElement::WebkitScrollbarCorner
            | PseudoElement::WebkitResizer
            | PseudoElement::UnknownWebkit(_)
            | PseudoElement::Cue
            | PseudoElement::Highlight(_) => PseudoElementCascadeType::Lazy,
            PseudoElement::ServoAnonymousBox
            | PseudoElement::ServoAnonymousTable
            | PseudoElement::ServoAnonymousTableCell
            | PseudoElement::ServoAnonymousTableRow
            | PseudoElement::ServoTableGrid
            | PseudoElement::ServoTableWrapper => PseudoElementCascadeType::Precomputed,
        }
    }

    /// Covert non-canonical pseudo-element to canonical one, and keep a
    /// canonical one as it is.
    pub fn canonical(&self) -> PseudoElement {
        self.clone()
    }

    /// Stub, only Gecko needs this
    pub fn pseudo_info(&self) {
        ()
    }

    /// Property flag that properties must have to apply to this pseudo-element.
    #[inline]
    pub fn property_restriction(&self) -> PropertyFlags {
        match self {
            PseudoElement::FirstLetter => PropertyFlags::APPLIES_TO_FIRST_LETTER,
            PseudoElement::FirstLine => PropertyFlags::APPLIES_TO_FIRST_LINE,
            PseudoElement::Marker if crate::pref!("layout.css.marker.restricted") => {
                PropertyFlags::APPLIES_TO_MARKER
            },
            PseudoElement::Placeholder => PropertyFlags::APPLIES_TO_PLACEHOLDER,
            PseudoElement::Selection | PseudoElement::TargetText | PseudoElement::Highlight(_)
            | PseudoElement::SpellingError | PseudoElement::GrammarError | PseudoElement::SearchText => {
                PropertyFlags::APPLIES_TO_HIGHLIGHT
            },
            _ => PropertyFlags::empty(),
        }
    }

    /// Whether this pseudo-element should actually exist if it has
    /// the given styles.
    pub fn should_exist(&self, style: &ComputedValues) -> bool {
        let display = *style.get_box().get_display();
        if display == Display::None {
            return false;
        }
        if self.is_before_or_after() && style.ineffective_content_property() {
            return false;
        }

        true
    }

    /// Whether this pseudo-element is the ::highlight pseudo.
    pub fn is_highlight(&self) -> bool {
        matches!(self, PseudoElement::Highlight(_))
    }

    /// Whether this pseudo-element takes an argument.
    ///
    /// pyro: a `::scroll-button()` does; its rules share one map (`rule_map_key`), so a bucket
    /// does not decide whether one matches.
    #[inline]
    pub fn has_argument(&self) -> bool {
        self.is_scroll_button() || self.is_highlight() || self.transition_argument().is_some()
    }

    /// Whether this pseudo-element is the ::target-text pseudo.
    #[inline]
    pub fn is_target_text(&self) -> bool {
        *self == PseudoElement::TargetText
    }

    /// Whether this is a highlight pseudo-element that is styled lazily during
    /// painting rather than during the restyle traversal. These pseudos need
    /// explicit repaint triggering when their styles change.
    #[inline]
    pub fn is_lazy_painted_highlight_pseudo(&self) -> bool {
        self.is_selection() || self.is_highlight() || self.is_target_text()
    }

    /// Whether this pseudo-element is "element-backed", which means that it inherits from its regular
    /// flat tree parent, which might not be the originating element.
    #[inline]
    pub fn is_element_backed(&self) -> bool {
        use selectors::parser::PseudoElement;
        // pyro: a `::scroll-button()` is styled as the `button` element its box is (CSS Overflow
        // 5 § 3.2): the UA rules for `button` apply to it (`RuleCollector`).
        self.parses_as_element_backed()
            || self.is_scroll_button()
            || matches!(
                self,
                Self::Placeholder
                    | Self::ColorSwatch
                    | Self::FileSelectorButton
                    | Self::SliderFill
                    | Self::SliderThumb
                    | Self::SliderTrack
                    | Self::MozProgressBar
                    | Self::ServoTextControlInnerContainer
                    | Self::ServoTextControlInnerEditor,
            )
    }
}

/// pyro: the element state `:target-current` matches. Servo has no state of its own for it; this
/// Gecko devtools bit is never set by Servo.
pub const TARGET_CURRENT: ElementState = ElementState::STYLEEDITOR_TRANSITIONING;
/// pyro: the element state `:target-before` matches (a Gecko-only bit Servo never sets otherwise).
pub const TARGET_BEFORE: ElementState = ElementState::DEVTOOLS_HIGHLIGHTED;
/// pyro: the element state `:target-after` matches (a Gecko-only bit Servo never sets otherwise).
pub const TARGET_AFTER: ElementState = ElementState::REVEALED;

// pyro: interest invokers (html/semantics/interestfor), permissions, XR overlay. Use Servo-unused
// non-media bits so media state bits remain dedicated to media pseudo-classes.
/// pyro: the element state `:interest-source` matches (an invoker that has interest).
pub const INTEREST_SOURCE: ElementState = ElementState::BROKEN;
/// pyro: the element state `:interest-target` matches (the target of an invoker that has interest).
pub const INTEREST_TARGET: ElementState = ElementState::SUPPRESS_FOR_PRINT_SELECTION;

// pyro: permission elements (WICG PEPC, tentative; html/semantics/permission-element), a block of
// its own: `:granted` matches an element whose permission is granted.
/// pyro: the element state `:navigation-source` matches (originating link/form/submitter).
pub const NAVIGATION_SOURCE: ElementState = ElementState::from_bits_retain(1u64 << 61);
/// pyro: the element state `:granted` matches.
pub const GRANTED: ElementState = ElementState::from_bits_retain(1u64 << 62);

/// pyro: the element state `:xr-overlay` matches (WebXR DOM Overlays Module).
pub const XR_OVERLAY: ElementState = ElementState::from_bits_retain(1u64 << 63);

/// pyro: the element state `:animated-image` matches (CSS Image Animation 1).
pub const ANIMATED_IMAGE: ElementState = ElementState::FULLSCREEN_KEYBOARD_LOCK;

// pyro: `:active-view-transition` and `:active-view-transition-type()` (css-view-transitions-2): the
// scope root (the document element, or the element of an element-scoped transition) while its view
// transition is active. A Gecko-only bit Servo never sets stands for the state; the types the
// transition has travel in a token of the render `state` attribute (`vt-types=`).
/// pyro: the element state `:active-view-transition` matches.
pub const ACTIVE_VIEW_TRANSITION_ROOT: ElementState = ElementState::DRAGOVER;

/// pyro: `:tool-form-active` and `:tool-submit-active` (WebMCP). Two Gecko-only bits Servo never
/// sets stand for the states.
/// pyro: the element state `:tool-form-active` matches.
pub const TOOL_FORM_ACTIVE: ElementState = ElementState::AUTOFILL_PREVIEW;
/// pyro: the element state `:tool-submit-active` matches.
pub const TOOL_SUBMIT_ACTIVE: ElementState = ElementState::VALUE_EMPTY;
/// pyro: the element state `:filtered` matches (combobox / filterable select).
pub const FILTERED: ElementState = ElementState::HAS_DIR_ATTR_LTR;
/// pyro: the element state `:active-option` matches (combobox / filterable select).
pub const ACTIVE_OPTION: ElementState = ElementState::HAS_DIR_ATTR_RTL;

/// The type used for storing `:lang` arguments.
pub type Lang = Box<str>;

/// The type used to store the state argument to the `:state` pseudo-class.
#[derive(Clone, Debug, Eq, Hash, MallocSizeOf, PartialEq, ToCss, ToShmem)]
pub struct CustomState(pub AtomIdent);

/// pyro: the argument of the functional `:has-slotted()` pseudo-class: the selectors (no
/// pseudo-elements) one of a slot's flattened assigned elements must match.
#[derive(Clone, Debug, PartialEq, ToShmem)]
pub struct HasSlottedArgument(pub selectors::parser::SelectorList<SelectorImpl>);

impl Eq for HasSlottedArgument {}

impl std::hash::Hash for HasSlottedArgument {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.to_css_string().hash(state)
    }
}

impl malloc_size_of::MallocSizeOf for HasSlottedArgument {
    fn size_of(&self, _: &mut malloc_size_of::MallocSizeOfOps) -> usize {
        0
    }
}

/// Argument to `:link-to(...)`.
#[derive(Clone, Debug, Eq, Hash, MallocSizeOf, PartialEq, ToShmem)]
pub enum LinkToArgument {
    /// `--location-name`
    Name(AtomIdent),
    /// `url-pattern("...")`
    UrlPattern(Box<str>),
    /// `url(...)`
    Url(Box<str>),
}

/// A non tree-structural pseudo-class.
/// See https://drafts.csswg.org/selectors-4/#structural-pseudos
#[derive(Clone, Debug, Eq, Hash, MallocSizeOf, PartialEq, ToShmem)]
#[allow(missing_docs)]
pub enum NonTSPseudoClass {
    Active,
    AnyLink,
    Autofill,
    Checked,
    /// pyro: `:current` (Selectors 4 § 12.2), on its own or as the state of `::search-text` (the
    /// match find-in-page is on). Pyro has no find-in-page and no timeline whose current element
    /// there could be: nothing is ever current, so it evaluates to false.
    Current,
    /// The :state` pseudo-class.
    CustomState(CustomState),
    Default,
    /// pyro: `:dir()`, its argument ASCII-lowercased (`ltr` and `rtl` match, any other
    /// identifier matches nothing).
    Dir(Box<str>),
    Defined,
    Disabled,
    Enabled,
    Focus,
    FocusWithin,
    FocusVisible,
    Fullscreen,
    Hover,
    InRange,
    Indeterminate,
    Invalid,
    Lang(Lang),
    /// `:link-to(...)`
    LinkTo(LinkToArgument),
    Link,
    Modal,
    MozInert,
    MozMeterOptimum,
    MozMeterSubOptimum,
    MozMeterSubSubOptimum,
    MozTopmostModal,
    /// pyro: `:-pyro-active-view-transition-scope` (UA sheets only): an element whose
    /// element-scoped view transition is active (css-view-transitions-2).
    PyroActiveViewTransitionScope,
    /// pyro: `:active-view-transition` (css-view-transitions-2): the root of a document (or the
    /// scope of an element-scoped transition) whose view transition is active.
    ActiveViewTransition,
    /// pyro: `:active-view-transition-type(<custom-ident>#)`: the same, when one of the identifiers
    /// is a type of the transition (case-sensitive).
    ActiveViewTransitionType(Box<[AtomIdent]>),
    /// pyro: `:interest-source`, the invoker of an interest invoker pair that has interest.
    InterestSource,
    /// pyro: `:interest-target`, the target of an invoker that has interest.
    InterestTarget,
    /// pyro: `:granted`, a permission element whose permission is granted.
    Granted,
    /// pyro: `:xr-overlay`, the active WebXR DOM overlay element.
    XrOverlay,
    /// pyro: `:tool-form-active` (WebMCP).
    ToolFormActive,
    /// pyro: `:tool-submit-active` (WebMCP).
    ToolSubmitActive,
    /// pyro: `:filtered` (customizable combobox / filterable select).
    Filtered,
    /// pyro: `:active-option` (customizable combobox / filterable select).
    ActiveOption,
    /// pyro: `:navigation-source` (CSS Navigation 1).
    NavigationSource,
    Open,
    Optional,
    OutOfRange,
    PictureInPicture,
    PlaceholderShown,
    PopoverOpen,
    ReadOnly,
    ReadWrite,
    Required,
    ServoNonZeroBorder,
    Target,
    /// pyro: `:target-current` (CSS Overflow 5): the active scroll marker of its group.
    TargetCurrent,
    ScrollbarVertical,
    ScrollbarHorizontal,
    /// pyro: `:target-before` and `:target-after` (CSS Overflow 5): the scroll markers of a group
    /// before and after its active one, in tree order.
    TargetBefore,
    TargetAfter,
    /// pyro: `:has-slotted` and `:has-slotted(<selector-list>)` (CSS Scoping 1 § 3.2.5): a slot
    /// whose flattened assigned nodes are not empty (of which an element matches the argument).
    HasSlotted(Option<HasSlottedArgument>),
    /// pyro: `:heading` and `:heading(<integer>#)` (Selectors 5).
    Heading(Option<Box<[i32]>>),
    UserInvalid,
    UserValid,
    Valid,
    Visited,
    AnimatedImage,
    /// `:paused` (HTMLMediaElement paused playback state).
    Paused,
    /// `:playing` (HTMLMediaElement non-paused playback state).
    Playing,
    /// `:seeking` (HTMLMediaElement seeking state).
    Seeking,
    /// `:buffering` (HTMLMediaElement buffering state).
    Buffering,
    /// `:stalled` (HTMLMediaElement stalled loading state).
    Stalled,
    /// `:muted` (HTMLMediaElement muted sound state).
    Muted,
    /// `:volume-locked` (HTMLMediaElement volume-locked state).
    VolumeLocked,
    /// `:future` (WebVTT time-dimensional pseudo-class).
    Future,
    /// `:past` (WebVTT time-dimensional pseudo-class).
    Past,
}

impl ::selectors::parser::NonTSPseudoClass for NonTSPseudoClass {
    #[inline]
    fn is_active_or_hover(&self) -> bool {
        matches!(*self, NonTSPseudoClass::Active | NonTSPseudoClass::Hover)
    }

    // pyro: also the states a pseudo-element that accepts state pseudo-classes can have
    // (`::scroll-marker:target-current`, `::scroll-button():disabled`), which the selector
    // parser lets follow it only when they are user action states.
    #[inline]
    fn is_user_action_state(&self) -> bool {
        matches!(
            *self,
            NonTSPseudoClass::Active
                | NonTSPseudoClass::Hover
                | NonTSPseudoClass::Focus
                | NonTSPseudoClass::FocusVisible
                | NonTSPseudoClass::FocusWithin
                | NonTSPseudoClass::TargetCurrent
                | NonTSPseudoClass::ScrollbarVertical
                | NonTSPseudoClass::ScrollbarHorizontal
                | NonTSPseudoClass::TargetBefore
                | NonTSPseudoClass::TargetAfter
                | NonTSPseudoClass::Enabled
                | NonTSPseudoClass::Disabled
        )
    }

    #[inline]
    fn is_highlight_state(&self) -> bool {
        matches!(*self, NonTSPseudoClass::Current)
    }

    fn visit<V>(&self, _: &mut V) -> bool {
        true
    }
}

impl ToCss for NonTSPseudoClass {
    fn to_css<W>(&self, dest: &mut W) -> fmt::Result
    where
        W: fmt::Write,
    {
        use self::NonTSPseudoClass::*;
        if let Lang(ref lang) = *self {
            dest.write_str(":lang(")?;
            for (i, range) in lang.split(',').enumerate() {
                if i != 0 {
                    dest.write_str(", ")?;
                }
                serialize_identifier(range, dest)?;
            }
            return dest.write_char(')');
        }
        if let Dir(ref dir) = *self {
            dest.write_str(":dir(")?;
            serialize_identifier(dir, dest)?;
            return dest.write_char(')');
        }
        if let ActiveViewTransitionType(ref types) = *self {
            dest.write_str(":active-view-transition-type(")?;
            for (i, ty) in types.iter().enumerate() {
                if i != 0 {
                    dest.write_str(", ")?;
                }
                ty.to_css(dest)?;
            }
            return dest.write_char(')');
        }
        if let LinkTo(ref arg) = *self {
            dest.write_str(":link-to(")?;
            match arg {
                LinkToArgument::Name(ident) => ident.to_css(dest)?,
                LinkToArgument::UrlPattern(pat) => {
                    dest.write_str("url-pattern(")?;
                    cssparser::serialize_string(pat, dest)?;
                    dest.write_char(')')?;
                },
                LinkToArgument::Url(u) => {
                    dest.write_str("url(")?;
                    cssparser::serialize_string(u, dest)?;
                    dest.write_char(')')?;
                },
            }
            return dest.write_char(')');
        }
        if let HasSlotted(ref argument) = *self {
            dest.write_str(":has-slotted")?;
            if let Some(argument) = argument {
                dest.write_char('(')?;
                argument.0.to_css(dest)?;
                dest.write_char(')')?;
            }
            return Ok(());
        }
        if let Heading(ref levels) = *self {
            dest.write_str(":heading")?;
            if let Some(levels) = levels {
                dest.write_char('(')?;
                for (i, level) in levels.iter().enumerate() {
                    if i != 0 {
                        dest.write_str(", ")?;
                    }
                    write!(dest, "{level}")?;
                }
                dest.write_char(')')?;
            }
            return Ok(());
        }

        dest.write_str(match *self {
            Self::Active => ":active",
            Self::AnyLink => ":any-link",
            Self::Autofill => ":autofill",
            Self::Checked => ":checked",
            Self::Current => ":current",
            Self::CustomState(ref state) => {
                dest.write_str(":state(")?;
                state.0.to_css(dest)?;
                return dest.write_char(')');
            },
            Self::Default => ":default",
            Self::Defined => ":defined",
            Self::Disabled => ":disabled",
            Self::Enabled => ":enabled",
            Self::Focus => ":focus",
            Self::FocusVisible => ":focus-visible",
            Self::FocusWithin => ":focus-within",
            Self::Fullscreen => ":fullscreen",
            Self::Hover => ":hover",
            Self::InRange => ":in-range",
            Self::Indeterminate => ":indeterminate",
            Self::Invalid => ":invalid",
            Self::Link => ":link",
            Self::Modal => ":modal",
            Self::MozInert => ":-moz-inert",
            Self::MozMeterOptimum => ":-moz-meter-optimum",
            Self::MozMeterSubOptimum => ":-moz-meter-sub-optimum",
            Self::MozMeterSubSubOptimum => ":-moz-meter-sub-sub-optimum",
            Self::MozTopmostModal => ":-moz-topmost-modal",
            Self::PyroActiveViewTransitionScope => ":-pyro-active-view-transition-scope",
            Self::ActiveViewTransition => ":active-view-transition",
            Self::Open => ":open",
            Self::Optional => ":optional",
            Self::OutOfRange => ":out-of-range",
            Self::PictureInPicture => ":picture-in-picture",
            Self::PlaceholderShown => ":placeholder-shown",
            Self::InterestSource => ":interest-source",
            Self::InterestTarget => ":interest-target",
            Self::Granted => ":granted",
            Self::XrOverlay => ":xr-overlay",
            Self::ToolFormActive => ":tool-form-active",
            Self::ToolSubmitActive => ":tool-submit-active",
            Self::Filtered => ":filtered",
            Self::ActiveOption => ":active-option",
            Self::NavigationSource => ":navigation-source",
            Self::PopoverOpen => ":popover-open",
            Self::ReadOnly => ":read-only",
            Self::ReadWrite => ":read-write",
            Self::Required => ":required",
            Self::ServoNonZeroBorder => ":-servo-nonzero-border",
            Self::Target => ":target",
            Self::TargetCurrent => ":target-current",
            Self::ScrollbarVertical => ":vertical",
            Self::ScrollbarHorizontal => ":horizontal",
            Self::TargetBefore => ":target-before",
            Self::TargetAfter => ":target-after",
            Self::UserInvalid => ":user-invalid",
            Self::UserValid => ":user-valid",
            Self::Valid => ":valid",
            Self::Visited => ":visited",
            Self::AnimatedImage => ":animated-image",
            Self::Paused => ":paused",
            Self::Playing => ":playing",
            Self::Seeking => ":seeking",
            Self::Buffering => ":buffering",
            Self::Stalled => ":stalled",
            Self::Muted => ":muted",
            Self::VolumeLocked => ":volume-locked",
            Self::Future => ":future",
            Self::Past => ":past",
            Self::Lang(_) | Self::LinkTo(_) | Self::Dir(_) | Self::HasSlotted(_) | Self::Heading(_) | Self::ActiveViewTransitionType(_) => unreachable!(),
        })
    }
}

impl NonTSPseudoClass {
    /// Gets a given state flag for this pseudo-class. This is used to do
    /// selector matching, and it's set from the DOM.
    pub fn state_flag(&self) -> ElementState {
        match *self {
            Self::Active => ElementState::ACTIVE,
            Self::AnyLink => ElementState::VISITED_OR_UNVISITED,
            Self::Autofill => ElementState::AUTOFILL,
            Self::Checked => ElementState::CHECKED,
            Self::Default => ElementState::DEFAULT,
            Self::Defined => ElementState::DEFINED,
            Self::Disabled => ElementState::DISABLED,
            Self::Enabled => ElementState::ENABLED,
            Self::Focus => ElementState::FOCUS,
            Self::FocusVisible => ElementState::FOCUSRING,
            Self::FocusWithin => ElementState::FOCUS_WITHIN,
            Self::Fullscreen => ElementState::FULLSCREEN,
            Self::Hover => ElementState::HOVER,
            Self::InRange => ElementState::INRANGE,
            Self::Indeterminate => ElementState::INDETERMINATE,
            Self::Invalid => ElementState::INVALID,
            Self::Link => ElementState::UNVISITED,
            Self::Modal => ElementState::MODAL,
            Self::MozInert => ElementState::INERT,
            Self::MozMeterOptimum => ElementState::OPTIMUM,
            Self::MozMeterSubOptimum => ElementState::SUB_OPTIMUM,
            Self::MozMeterSubSubOptimum => ElementState::SUB_SUB_OPTIMUM,
            Self::MozTopmostModal => ElementState::TOPMOST_MODAL,
            Self::PyroActiveViewTransitionScope => ElementState::ACTIVE_VIEW_TRANSITION,
            Self::ActiveViewTransition | Self::ActiveViewTransitionType(_) => ACTIVE_VIEW_TRANSITION_ROOT,
            Self::Open => ElementState::OPEN,
            Self::Optional => ElementState::OPTIONAL_,
            Self::OutOfRange => ElementState::OUTOFRANGE,
            Self::PictureInPicture => ElementState::PICTURE_IN_PICTURE,
            Self::PlaceholderShown => ElementState::PLACEHOLDER_SHOWN,
            Self::InterestSource => INTEREST_SOURCE,
            Self::InterestTarget => INTEREST_TARGET,
            Self::Granted => GRANTED,
            Self::XrOverlay => XR_OVERLAY,
            Self::AnimatedImage => ANIMATED_IMAGE,
            Self::ToolFormActive => TOOL_FORM_ACTIVE,
            Self::ToolSubmitActive => TOOL_SUBMIT_ACTIVE,
            Self::Filtered => FILTERED,
            Self::ActiveOption => ACTIVE_OPTION,
            Self::NavigationSource => NAVIGATION_SOURCE,
            Self::PopoverOpen => ElementState::POPOVER_OPEN,
            Self::ReadOnly => ElementState::READONLY,
            Self::ReadWrite => ElementState::READWRITE,
            Self::Required => ElementState::REQUIRED,
            Self::Target => ElementState::URLTARGET,
            Self::TargetCurrent => TARGET_CURRENT,
            Self::TargetBefore => TARGET_BEFORE,
            Self::TargetAfter => TARGET_AFTER,
            Self::UserInvalid => ElementState::USER_INVALID,
            Self::UserValid => ElementState::USER_VALID,
            Self::Valid => ElementState::VALID,
            Self::Visited => ElementState::VISITED,
            Self::Paused | Self::Playing => ElementState::PAUSED,
            Self::Seeking => ElementState::SEEKING,
            Self::Buffering => ElementState::BUFFERING,
            Self::Stalled => ElementState::STALLED,
            Self::Muted => ElementState::MUTED,
            Self::Current
            | Self::CustomState(_)
            | Self::ScrollbarVertical
            | Self::ScrollbarHorizontal
            | Self::Lang(_)
            | Self::LinkTo(_)
            | Self::Dir(_)
            | Self::HasSlotted(_)
            | Self::Heading(_)
            | Self::VolumeLocked
            | Self::Future
            | Self::Past
            | Self::ServoNonZeroBorder => {
                ElementState::empty()
            },
        }
    }

    /// Get the document state flag associated with a pseudo-class, if any.
    pub fn document_state_flag(&self) -> DocumentState {
        DocumentState::empty()
    }

    /// Returns true if the given pseudoclass should trigger style sharing cache revalidation.
    pub fn needs_cache_revalidation(&self) -> bool {
        self.state_flag().is_empty()
    }
}

/// The abstract struct we implement the selector parser implementation on top
/// of.
#[derive(Clone, Debug, MallocSizeOf, PartialEq)]
pub struct SelectorImpl;

/// A set of extra data to carry along with the matching context, either for
/// selector-matching or invalidation.
#[derive(Debug, Default)]
pub struct ExtraMatchingData<'a> {
    /// The invalidation data to invalidate doc-state pseudo-classes correctly.
    pub invalidation_data: InvalidationMatchingData,

    /// The invalidation bits from matching container queries. These are here
    /// just for convenience mostly.
    pub cascade_input_flags: ComputedValueFlags,

    /// The style of the originating element in order to evaluate @container
    /// size queries affecting pseudo-elements.
    pub originating_element_style: Option<&'a ComputedValues>,

    /// pyro: set when matching a `::scroll-marker-group` or `::scroll-button()`:
    /// size container queries skip the originating element (CSS Conditional 5 § 3.3) and look at
    /// its ancestors (the root element has none and is its own container).
    pub skip_originating_container: bool,

    /// `@location` cascade data for matching `:link-to(--name)`.
    pub cascade_data: Option<&'a crate::stylist::DocumentCascadeData>,
}

impl ::selectors::SelectorImpl for SelectorImpl {
    type PseudoElement = PseudoElement;
    type NonTSPseudoClass = NonTSPseudoClass;

    type ExtraMatchingData<'a> = ExtraMatchingData<'a>;
    type AttrValue = AtomString;
    type Identifier = AtomIdent;
    type LocalName = LocalName;
    type NamespacePrefix = Prefix;
    type NamespaceUrl = Namespace;
    type BorrowedLocalName = web_atoms::LocalName;
    type BorrowedNamespaceUrl = web_atoms::Namespace;
}

impl<'a, 'i> ::selectors::Parser<'i> for SelectorParser<'a> {
    type Impl = SelectorImpl;
    type Error = StyleParseErrorKind;

    #[inline]
    fn parse_nth_child_of(&self) -> bool {
        crate::pref!("layout.css.nth-child-of.enabled")
    }

    #[inline]
    fn parse_is_and_where(&self) -> bool {
        true
    }

    #[inline]
    fn parse_has(&self) -> bool {
        crate::pref!("layout.css.has-selector.enabled")
    }

    #[inline]
    fn parse_parent_selector(&self) -> bool {
        true
    }

    #[inline]
    fn parse_part(&self) -> bool {
        true
    }

    #[inline]
    fn allow_forgiving_selectors(&self) -> bool {
        !self.for_supports_rule
    }

    fn parse_non_ts_pseudo_class(&self, name: &str) -> Result<NonTSPseudoClass, ParseError> {
        let pseudo_class = match_ignore_ascii_case! { &name,
            "active" => NonTSPseudoClass::Active,
            "active-view-transition" => NonTSPseudoClass::ActiveViewTransition,
            "any-link" => NonTSPseudoClass::AnyLink,
            // pyro: the legacy alias Chromium and WebKit keep (WPT html/semantics/selectors
            // pseudo-classes/autofill.html); it serializes as `:autofill`.
            "autofill" | "-webkit-autofill" => NonTSPseudoClass::Autofill,
            "checked" => NonTSPseudoClass::Checked,
            "current" => NonTSPseudoClass::Current,
            "default" => NonTSPseudoClass::Default,
            "defined" => NonTSPseudoClass::Defined,
            "disabled" => NonTSPseudoClass::Disabled,
            "enabled" => NonTSPseudoClass::Enabled,
            "focus" => NonTSPseudoClass::Focus,
            "focus-visible" => NonTSPseudoClass::FocusVisible,
            "focus-within" => NonTSPseudoClass::FocusWithin,
            "fullscreen" => NonTSPseudoClass::Fullscreen,
            "hover" => NonTSPseudoClass::Hover,
            "in-range" => NonTSPseudoClass::InRange,
            "indeterminate" => NonTSPseudoClass::Indeterminate,
            "invalid" => NonTSPseudoClass::Invalid,
            "link" => NonTSPseudoClass::Link,
            "modal" => NonTSPseudoClass::Modal,
            "open" => NonTSPseudoClass::Open,
            "optional" => NonTSPseudoClass::Optional,
            "out-of-range" => NonTSPseudoClass::OutOfRange,
            "picture-in-picture" => NonTSPseudoClass::PictureInPicture,
            "placeholder-shown" => NonTSPseudoClass::PlaceholderShown,
            "popover-open" => NonTSPseudoClass::PopoverOpen,
            "interest-source" => NonTSPseudoClass::InterestSource,
            "interest-target" => NonTSPseudoClass::InterestTarget,
            "granted" => NonTSPseudoClass::Granted,
            "xr-overlay" => NonTSPseudoClass::XrOverlay,
            "animated-image" => NonTSPseudoClass::AnimatedImage,
            "tool-form-active" => NonTSPseudoClass::ToolFormActive,
            "tool-submit-active" => NonTSPseudoClass::ToolSubmitActive,
            "filtered" => NonTSPseudoClass::Filtered,
            "active-option" => NonTSPseudoClass::ActiveOption,
            "navigation-source" => NonTSPseudoClass::NavigationSource,
            "read-only" => NonTSPseudoClass::ReadOnly,
            "read-write" => NonTSPseudoClass::ReadWrite,
            "required" => NonTSPseudoClass::Required,
            "target" => NonTSPseudoClass::Target,
            "target-current" => NonTSPseudoClass::TargetCurrent,
            "vertical" => NonTSPseudoClass::ScrollbarVertical,
            "horizontal" => NonTSPseudoClass::ScrollbarHorizontal,
            "target-before" => NonTSPseudoClass::TargetBefore,
            "target-after" => NonTSPseudoClass::TargetAfter,
            "has-slotted" => NonTSPseudoClass::HasSlotted(None),
            "heading" => NonTSPseudoClass::Heading(None),
            "user-invalid" => NonTSPseudoClass::UserInvalid,
            "user-valid" => NonTSPseudoClass::UserValid,
            "valid" => NonTSPseudoClass::Valid,
            "visited" => NonTSPseudoClass::Visited,
            "paused" => NonTSPseudoClass::Paused,
            "playing" => NonTSPseudoClass::Playing,
            "seeking" => NonTSPseudoClass::Seeking,
            "buffering" => NonTSPseudoClass::Buffering,
            "stalled" => NonTSPseudoClass::Stalled,
            "muted" => NonTSPseudoClass::Muted,
            "volume-locked" => NonTSPseudoClass::VolumeLocked,
            "future" => NonTSPseudoClass::Future,
            "past" => NonTSPseudoClass::Past,
            "-moz-inert" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(
                        SelectorParseErrorKind::UnexpectedIdent
                    ))
                }
                NonTSPseudoClass::MozInert
            },
            "-moz-meter-optimum" | "optimum" => NonTSPseudoClass::MozMeterOptimum,
            "-moz-meter-sub-optimum" | "suboptimum" => NonTSPseudoClass::MozMeterSubOptimum,
            "-moz-meter-sub-sub-optimum" | "even-less-good" => NonTSPseudoClass::MozMeterSubSubOptimum,
            "-moz-topmost-modal" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(
                        SelectorParseErrorKind::UnexpectedIdent
                    ))
                }
                NonTSPseudoClass::MozTopmostModal
            },
            "-pyro-active-view-transition-scope" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(
                        SelectorParseErrorKind::UnexpectedIdent
                    ))
                }
                NonTSPseudoClass::PyroActiveViewTransitionScope
            },
            "-servo-nonzero-border" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(
                        SelectorParseErrorKind::UnexpectedIdent
                    ))
                }
                NonTSPseudoClass::ServoNonZeroBorder
            },
            _ => return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent)),
        };

        Ok(pseudo_class)
    }

    fn parse_non_ts_functional_pseudo_class(
        &self,
        name: &str,
        parser: &mut CssParser<'i>,
        _after_part: bool,
    ) -> Result<NonTSPseudoClass, ParseError> {
        let pseudo_class = match_ignore_ascii_case! { &name,
            // pyro: `:lang()` and `:dir()` are not tree-structural, so they may follow `::part()`
            // as Chrome allows (WPT css/selectors/parsing `parse-part`, invalidation `part-lang`).
            // Selectors 4 takes a comma-separated list of language ranges (`:lang(de, nl, fr)`,
            // `:lang("fr", "nl", "de")`), stored comma-joined (WPT selectors-4 `lang-011`/`lang-012`).
            "lang" => {
                let ranges = parser.parse_comma_separated(|p| -> Result<String, ParseError> {
                    Ok(p.expect_ident_or_string()?.as_ref().to_owned())
                })?;
                NonTSPseudoClass::Lang(ranges.join(",").into())
            },
            "link-to" => {
                let arg = if let Ok(id) = parser.try_parse(|p| -> Result<AtomIdent, ParseError> {
                    let ident = p.expect_ident()?;
                    if !ident.starts_with("--") {
                        return Err(ParseError::custom(
                            SelectorParseErrorKind::UnexpectedIdent,
                        ));
                    }
                    Ok(AtomIdent::from(&**ident))
                }) {
                    LinkToArgument::Name(id)
                } else if parser
                    .try_parse(|p| p.expect_function_matching("url-pattern"))
                    .is_ok()
                {
                    let pat = parser.parse_nested_block(|p| Ok(p.expect_string()?.as_ref().to_owned()))?;
                    LinkToArgument::UrlPattern(pat.into_boxed_str())
                } else {
                    let u = parser.expect_url()?;
                    LinkToArgument::Url(u.as_ref().to_owned().into_boxed_str())
                };
                NonTSPseudoClass::LinkTo(arg)
            },
            "state" => {
                let result = AtomIdent::from(parser.expect_ident()?.as_ref());
                NonTSPseudoClass::CustomState(CustomState(result))
            },
            "dir" => {
                NonTSPseudoClass::Dir(parser.expect_ident()?.to_ascii_lowercase().into())
            },
            // pyro: css-view-transitions-2 `:active-view-transition-type(<custom-ident>#)`. Reserved
            // identifiers (`none`, `-ua-*`) and CSS-wide keywords parse (as in Chrome); the
            // transition's types never include a reserved one, so they never match.
            "active-view-transition-type" => {
                let types = parser.parse_comma_separated(|p| -> Result<AtomIdent, ParseError> {
                    Ok(AtomIdent::from(p.expect_ident()?.as_ref()))
                })?;
                NonTSPseudoClass::ActiveViewTransitionType(types.into_boxed_slice())
            },
            "has-slotted" => {
                let list = selectors::parser::SelectorList::parse_disallow_pseudo(
                    self,
                    parser,
                    selectors::parser::ParseRelative::No,
                )?;
                // Compound selectors, joined by sibling combinators only (WPT
                // css/selectors/parsing `parse-has-slotted`: `div + div` but not `div > span`).
                let ancestor = list.slice().iter().any(|selector| {
                    selector.iter_raw_match_order().any(|component| {
                        matches!(component, selectors::parser::Component::Combinator(c) if !c.is_sibling())
                    })
                });
                if ancestor {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent));
                }
                NonTSPseudoClass::HasSlotted(Some(HasSlottedArgument(list)))
            },
            "heading" => {
                let levels = parser.parse_comma_separated(|p| -> Result<i32, ParseError> {
                    Ok(p.expect_integer()?)
                })?;
                NonTSPseudoClass::Heading(Some(levels.into_boxed_slice()))
            },
            _ => return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent)),
        };

        Ok(pseudo_class)
    }

    fn parse_pseudo_element(&self, name: &str) -> Result<PseudoElement, ParseError> {
        use self::PseudoElement::*;
        let pseudo_element = match_ignore_ascii_case! { &name,
            "before" => Before,
            "after" => After,
            "backdrop" => Backdrop,
            "selection" => Selection,
            "file-selector-button" => FileSelectorButton,
            "first-letter" => FirstLetter,
            "first-line" if crate::pref!("layout.css.first-line.enabled") => FirstLine,
            "marker" => Marker,
            "scroll-marker-group" => ScrollMarkerGroup,
            "scroll-marker" => ScrollMarker,
            "column" => Column,
            "target-text" => TargetText,
            "spelling-error" => SpellingError,
            "grammar-error" => GrammarError,
            "search-text" => SearchText,
            "checkmark" => Checkmark,
            "cue" => Cue,
            "view-transition" => ViewTransition,
            "details-content" => DetailsContent,
            "color-swatch" => ColorSwatch,
            "picker-icon" => PickerIcon,
            "interest-button" => InterestButton,
            "permission-icon" => PermissionIcon,
            "-webkit-slider-thumb" => WebkitSliderThumb,
            "-webkit-scrollbar" => WebkitScrollbar,
            "-webkit-scrollbar-thumb" => WebkitScrollbarThumb,
            "-webkit-scrollbar-track" => WebkitScrollbarTrack,
            "-webkit-scrollbar-track-piece" => WebkitScrollbarTrackPiece,
            "-webkit-scrollbar-button" => WebkitScrollbarButton,
            "-webkit-scrollbar-corner" => WebkitScrollbarCorner,
            "-webkit-resizer" => WebkitResizer,
            "placeholder" | "-webkit-input-placeholder" => Placeholder,
            "-servo-text-control-inner-container" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
                }
                ServoTextControlInnerContainer
            },
            "-servo-text-control-inner-editor" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
                }
                ServoTextControlInnerEditor
            },
            "slider-fill" => SliderFill,
            "slider-thumb" => SliderThumb,
            "slider-track" => SliderTrack,
            "-moz-progress-bar" => MozProgressBar,
            "-servo-anonymous-box" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
                }
                ServoAnonymousBox
            },
            "-servo-anonymous-table" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
                }
                ServoAnonymousTable
            },
            "-servo-anonymous-table-row" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
                }
                ServoAnonymousTableRow
            },
            "-servo-anonymous-table-cell" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
                }
                ServoAnonymousTableCell
            },
            "-servo-table-grid" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
                }
                ServoTableGrid
            },
            "-servo-table-wrapper" => {
                if !self.in_user_agent_stylesheet() {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
                }
                ServoTableWrapper
            },
            // pyro: Blink and Gecko take any `::-webkit-<ident>` and match nothing with it (Blink
            // not in `@supports selector()`).
            _ => {
                if !self.for_supports_rule
                    && name.len() > 8
                    && name.get(..8).is_some_and(|prefix| prefix.eq_ignore_ascii_case("-webkit-"))
                {
                    UnknownWebkit(Atom::from(name.to_ascii_lowercase().as_str()))
                } else {
                    return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent))
                }
            }

        };

        Ok(pseudo_element)
    }

    // pyro: `::scroll-button(<direction> | *)` (CSS Overflow 5 § 3.2).
    fn parse_functional_pseudo_element(
        &self,
        name: &str,
        arguments: &mut CssParser<'i>,
    ) -> Result<PseudoElement, ParseError> {
        use self::PseudoElement::*;
        if name.eq_ignore_ascii_case("highlight") {
            return highlight_selector(arguments);
        }
        if name.get(..16).is_some_and(|prefix| prefix.eq_ignore_ascii_case("view-transition-")) {
            return transition_selector(&name.to_ascii_lowercase(), arguments);
        }
        if name.eq_ignore_ascii_case("picker") {
            arguments.expect_ident_matching("select")?;
            return Ok(PickerSelect);
        }
        if !name.eq_ignore_ascii_case("scroll-button") {
            return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent));
        }
        if arguments.try_parse(|input| input.expect_delim('*')).is_ok() {
            return Ok(ScrollButtonAll);
        }
        let ident = arguments.expect_ident()?;
        Ok(match_ignore_ascii_case! { &ident,
            "block-start" => ScrollButtonBlockStart,
            "inline-start" => ScrollButtonInlineStart,
            "inline-end" => ScrollButtonInlineEnd,
            "block-end" => ScrollButtonBlockEnd,
            "up" => ScrollButtonUp,
            "down" => ScrollButtonDown,
            "left" => ScrollButtonLeft,
            "right" => ScrollButtonRight,
            _ => return Err(ParseError::custom(SelectorParseErrorKind::UnexpectedIdent)),
        })
    }

    fn default_namespace(&self) -> Option<Namespace> {
        self.namespaces.default.as_ref().map(|ns| ns.clone())
    }

    fn namespace_for_prefix(&self, prefix: &Prefix) -> Option<Namespace> {
        self.namespaces.prefixes.get(prefix).cloned()
    }

    fn parse_host(&self) -> bool {
        true
    }

    fn parse_slotted(&self) -> bool {
        true
    }
}

impl SelectorImpl {
    /// A helper to traverse each eagerly cascaded pseudo-element, executing
    /// `fun` on it.
    #[inline]
    pub fn each_eagerly_cascaded_pseudo_element<F>(mut fun: F)
    where
        F: FnMut(PseudoElement),
    {
        for i in 0..EAGER_PSEUDO_COUNT {
            fun(PseudoElement::from_eager_index(i));
        }
    }
}

/// A map from elements to snapshots for the Servo style back-end.
#[derive(Debug)]
pub struct SnapshotMap(FxHashMap<OpaqueNode, ServoElementSnapshot>);

impl SnapshotMap {
    /// Create a new empty `SnapshotMap`.
    pub fn new() -> Self {
        SnapshotMap(FxHashMap::default())
    }

    /// Get a snapshot given an element.
    pub fn get<T: TElement>(&self, el: &T) -> Option<&ServoElementSnapshot> {
        self.0.get(&el.as_node().opaque())
    }
}

impl Deref for SnapshotMap {
    type Target = FxHashMap<OpaqueNode, ServoElementSnapshot>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for SnapshotMap {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

/// Servo's version of an element snapshot.
#[derive(Debug, Default, MallocSizeOf)]
pub struct ServoElementSnapshot {
    /// The stored state of the element.
    pub state: Option<ElementState>,
    /// The set of stored attributes and its values.
    pub attrs: Option<Vec<(AttrIdentifier, AttrValue)>>,
    /// The set of changed attributes and its values.
    pub changed_attrs: Vec<LocalName>,
    /// Whether the class attribute changed or not.
    pub class_changed: bool,
    /// Whether the id attribute changed or not.
    pub id_changed: bool,
    /// Whether other attributes other than id or class changed or not.
    pub other_attributes_changed: bool,
}

impl ServoElementSnapshot {
    /// Create an empty element snapshot.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns whether the id attribute changed or not.
    pub fn id_changed(&self) -> bool {
        self.id_changed
    }

    /// Returns whether the class attribute changed or not.
    pub fn class_changed(&self) -> bool {
        self.class_changed
    }

    /// Returns whether other attributes other than id or class changed or not.
    pub fn other_attr_changed(&self) -> bool {
        self.other_attributes_changed
    }

    fn get_attr(&self, namespace: &Namespace, name: &LocalName) -> Option<&AttrValue> {
        self.attrs
            .as_ref()?
            .iter()
            .find(|&&(ref ident, _)| ident.local_name == *name && ident.namespace == *namespace)
            .map(|&(_, ref v)| v)
    }

    /// Executes the callback once for each attribute that changed.
    #[inline]
    pub fn each_attr_changed<F>(&self, mut callback: F)
    where
        F: FnMut(&LocalName),
    {
        for name in &self.changed_attrs {
            callback(name)
        }
    }

    fn any_attr_ignore_ns<F>(&self, name: &LocalName, mut f: F) -> bool
    where
        F: FnMut(&AttrValue) -> bool,
    {
        self.attrs.as_ref().is_some_and(|attrs| {
            attrs
                .iter()
                .any(|&(ref ident, ref v)| ident.local_name == *name && f(v))
        })
    }
}

impl ElementSnapshot for ServoElementSnapshot {
    fn state(&self) -> Option<ElementState> {
        self.state.clone()
    }

    fn has_attrs(&self) -> bool {
        self.attrs.is_some()
    }

    fn id_attr(&self) -> Option<&Atom> {
        self.get_attr(&ns!(), &local_name!("id"))
            .map(|v| v.as_atom())
    }

    fn is_part(&self, part_name: &AtomIdent) -> bool {
        self.get_attr(&ns!(), &local_name!("part"))
            .is_some_and(|v| {
                v.as_tokens()
                    .iter()
                    .any(|atom| CaseSensitivity::CaseSensitive.eq_atom(atom, part_name))
            })
    }

    fn imported_part(&self, _: &AtomIdent) -> Option<AtomIdent> {
        None
    }

    fn has_class(&self, name: &AtomIdent, case_sensitivity: CaseSensitivity) -> bool {
        self.get_attr(&ns!(), &local_name!("class"))
            .map_or(false, |v| {
                v.as_tokens()
                    .iter()
                    .any(|atom| case_sensitivity.eq_atom(atom, name))
            })
    }

    fn each_class<F>(&self, mut callback: F)
    where
        F: FnMut(&AtomIdent),
    {
        if let Some(v) = self.get_attr(&ns!(), &local_name!("class")) {
            for class in v.as_tokens() {
                callback(AtomIdent::cast(class));
            }
        }
    }

    fn lang_attr(&self) -> Option<SelectorAttrValue> {
        self.get_attr(&ns!(xml), &local_name!("lang"))
            .or_else(|| self.get_attr(&ns!(), &local_name!("lang")))
            .map(|v| SelectorAttrValue::from(v as &str))
    }

    fn href_attr(&self) -> Option<SelectorAttrValue> {
        self.get_attr(&ns!(), &local_name!("href"))
            .map(|v| SelectorAttrValue::from(v as &str))
    }

    /// Returns true if the snapshot has stored state for custom states
    #[inline]
    fn has_custom_states(&self) -> bool {
        false
    }

    /// Returns true if the snapshot has a given CustomState
    #[inline]
    fn has_custom_state(&self, _state: &AtomIdent) -> bool {
        false
    }

    #[inline]
    fn each_custom_state<F>(&self, mut _callback: F)
    where
        F: FnMut(&AtomIdent),
    {
    }
}

impl ServoElementSnapshot {
    /// selectors::Element::attr_matches
    pub fn attr_matches(
        &self,
        ns: &NamespaceConstraint<&Namespace>,
        local_name: &LocalName,
        operation: &AttrSelectorOperation<&AtomString>,
    ) -> bool {
        match *ns {
            NamespaceConstraint::Specific(ref ns) => self
                .get_attr(ns, local_name)
                .map_or(false, |value| value.eval_selector(operation)),
            NamespaceConstraint::Any => {
                self.any_attr_ignore_ns(local_name, |value| value.eval_selector(operation))
            },
        }
    }
}

/// Returns whether the language is matched, as defined by
/// [RFC 4647](https://tools.ietf.org/html/rfc4647#section-3.3.2).
pub fn extended_filtering(tag: &str, range: &str) -> bool {
    range.split(',').any(|lang_range| {
        // step 1
        let mut range_subtags = lang_range.split('\x2d');
        let mut tag_subtags = tag.split('\x2d');

        // step 2
        // Note: [Level-4 spec](https://drafts.csswg.org/selectors/#lang-pseudo) check for wild card
        if let (Some(range_subtag), Some(tag_subtag)) = (range_subtags.next(), tag_subtags.next()) {
            if !(range_subtag.eq_ignore_ascii_case(tag_subtag)
                || range_subtag.eq_ignore_ascii_case("*"))
            {
                return false;
            }
        }

        let mut current_tag_subtag = tag_subtags.next();

        // step 3
        for range_subtag in range_subtags {
            // step 3a
            if range_subtag == "*" {
                continue;
            }
            match current_tag_subtag.clone() {
                Some(tag_subtag) => {
                    // step 3c
                    if range_subtag.eq_ignore_ascii_case(tag_subtag) {
                        current_tag_subtag = tag_subtags.next();
                        continue;
                    }
                    // step 3d
                    if tag_subtag.len() == 1 {
                        return false;
                    }
                    // else step 3e - continue with loop
                    current_tag_subtag = tag_subtags.next();
                    if current_tag_subtag.is_none() {
                        return false;
                    }
                },
                // step 3b
                None => {
                    return false;
                },
            }
        }
        // step 4
        true
    })
}
