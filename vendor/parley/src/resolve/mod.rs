// Copyright 2021 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Resolution of dynamic properties within a context.

pub(crate) mod range;
pub(crate) mod tree;

pub(crate) use range::RangedStyleBuilder;

use alloc::{vec, vec::Vec};

use super::style::{
    Brush, FontFamily, FontFamilyName, FontFeature, FontFeatures, FontStyle, FontVariation,
    FontVariations, FontWeight, FontWidth, StyleProperty,
};
use crate::font::FontContext;
use crate::style::{AnnotationSpace, TextBoxTrim, TextStyle};
use crate::util::nearly_eq;
use crate::{LineBreak, LineHeight, OverflowWrap, VerticalAlign, layout};
use crate::{TextWrapMode, WhiteSpaceCollapse, WordBreak};
use core::borrow::Borrow;
use core::ops::Range;
use fontique::FamilyId;
use fontique::Language;

/// Style with an associated range.
#[derive(Debug, Clone)]
pub(crate) struct RangedStyle<B: Brush> {
    pub(crate) style: ResolvedStyle<B>,
    pub(crate) range: Range<usize>,
}

/// Run that references a style in a shared style table.
#[derive(Debug, Clone)]
pub(crate) struct StyleRun {
    pub(crate) style_index: u16,
    pub(crate) range: Range<usize>,
}

#[derive(Clone)]
struct RangedProperty<B: Brush> {
    property: ResolvedProperty<B>,
    range: Range<usize>,
}

/// Handle for a managed property.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) struct Resolved<T> {
    index: usize,
    _phantom: core::marker::PhantomData<T>,
}

impl<T> Default for Resolved<T> {
    fn default() -> Self {
        Self {
            index: !0,
            _phantom: core::marker::PhantomData,
        }
    }
}

impl<T> Resolved<T> {
    pub(crate) fn id(&self) -> usize {
        self.index
    }
}

#[derive(Clone)]
struct Cache<T> {
    /// Items in the cache. May contain sequences.
    items: Vec<T>,
    /// Each entry represents a range of items in `data`.
    entries: Vec<(usize, usize)>,
}

impl<T> Default for Cache<T> {
    fn default() -> Self {
        Self {
            items: vec![],
            entries: vec![],
        }
    }
}

impl<T: Clone + PartialEq> Cache<T> {
    pub(crate) fn clear(&mut self) {
        self.items.clear();
        self.entries.clear();
    }

    pub(crate) fn insert(&mut self, items: &[T]) -> Resolved<T> {
        for (i, entry) in self.entries.iter().enumerate() {
            let range = entry.0..entry.1;
            if range.len() != items.len() {
                continue;
            }
            if let Some(existing) = self.items.get(range)
                && existing == items
            {
                return Resolved {
                    index: i,
                    _phantom: core::marker::PhantomData,
                };
            }
        }
        let index = self.entries.len();
        let start = self.items.len();
        self.items.extend(items.iter().cloned());
        let end = self.items.len();
        self.entries.push((start, end));
        Resolved {
            index,
            _phantom: core::marker::PhantomData,
        }
    }

    pub(crate) fn get(&self, handle: Resolved<T>) -> Option<&[T]> {
        let (start, end) = *self.entries.get(handle.index)?;
        self.items.get(start..end)
    }
}

/// Context for managing dynamic properties during layout.
#[derive(Clone, Default)]
pub(crate) struct ResolveContext {
    families: Cache<FamilyId>,
    variations: Cache<FontVariation>,
    features: Cache<FontFeature>,
    tmp_families: Vec<FamilyId>,
    tmp_variations: Vec<FontVariation>,
    tmp_features: Vec<FontFeature>,
}

impl ResolveContext {
    pub(crate) fn resolve_property<B: Brush>(
        &mut self,
        fcx: &mut FontContext,
        property: &StyleProperty<'_, B>,
        scale: f32,
    ) -> ResolvedProperty<B> {
        use ResolvedProperty::*;
        match property {
            StyleProperty::FontFamily(value) => FontFamily(self.resolve_font_family(fcx, value)),
            StyleProperty::FontSize(value) => FontSize(*value * scale),
            StyleProperty::FontWidth(value) => FontWidth(*value),
            StyleProperty::FontStyle(value) => FontStyle(*value),
            StyleProperty::FontWeight(value) => FontWeight(*value),
            StyleProperty::FontVariations(value) => FontVariations(self.resolve_variations(value)),
            StyleProperty::FontFeatures(value) => FontFeatures(self.resolve_features(value)),
            StyleProperty::Locale(value) => Locale(*value),
            StyleProperty::Brush(value) => Brush(value.clone()),
            StyleProperty::Underline(value) => Underline(*value),
            StyleProperty::UnderlineOffset(value) => UnderlineOffset(value.map(|x| x * scale)),
            StyleProperty::UnderlineSize(value) => UnderlineSize(value.map(|x| x * scale)),
            StyleProperty::UnderlineBrush(value) => UnderlineBrush(value.clone()),
            StyleProperty::Strikethrough(value) => Strikethrough(*value),
            StyleProperty::StrikethroughOffset(value) => {
                StrikethroughOffset(value.map(|x| x * scale))
            }
            StyleProperty::StrikethroughSize(value) => StrikethroughSize(value.map(|x| x * scale)),
            StyleProperty::StrikethroughBrush(value) => StrikethroughBrush(value.clone()),
            StyleProperty::LineHeight(value) => LineHeight(value.scale(scale)),
            StyleProperty::VerticalAlign(value) => VerticalAlign(value.scale(scale)),
            StyleProperty::WordSpacing(value) => WordSpacing(*value * scale),
            StyleProperty::LetterSpacing(value) => LetterSpacing(*value * scale),
            StyleProperty::WordBreak(value) => WordBreak(*value),
            StyleProperty::LineBreak(value) => LineBreak(*value),
            StyleProperty::OverflowWrap(value) => OverflowWrap(*value),
            StyleProperty::TextWrapMode(value) => TextWrapMode(*value),
            StyleProperty::WhiteSpaceCollapse(value) => WhiteSpaceCollapse(*value),
            StyleProperty::TabSize(value) => TabSize(scale_tab_size(*value, scale)),
            StyleProperty::SoftHyphen(value) => SoftHyphen(value.clone()),
            StyleProperty::DictionaryBreaks(value) => DictionaryBreaks(*value),
            StyleProperty::WrapAvoidDepth(value) => WrapAvoidDepth(*value),
            StyleProperty::HangingPunctuation(value) => HangingPunctuation(*value),
            StyleProperty::FullWidthSpace(value) => FullWidthSpace(*value),
            StyleProperty::Isolates(value) => Isolates(*value),
            StyleProperty::PhraseBreaks(value) => PhraseBreaks(*value),
            StyleProperty::FontSizeAdjust(value) => FontSizeAdjust(*value),
            StyleProperty::FontVariantPosition(value) => FontVariantPosition(*value),
            StyleProperty::AutoOpticalSize(value) => AutoOpticalSize(*value),
            StyleProperty::LanguageOverride(value) => LanguageOverride(*value),
            StyleProperty::TextSpacingTrim(value) => TextSpacingTrim(*value),
            StyleProperty::TextAutospace(value) => TextAutospace(*value),
            StyleProperty::TextAutospaceSize(value) => TextAutospaceSize(*value),
            StyleProperty::HyphenateLimitLines(value) => HyphenateLimitLines(*value),
            StyleProperty::Upright(value) => Upright(*value),
            StyleProperty::Vertical(value) => Vertical(*value),
            StyleProperty::FontVariantEmoji(value) => FontVariantEmoji(*value),
            StyleProperty::TextJustify(value) => TextJustify(*value),
            StyleProperty::SpacingScales(value) => SpacingScales(*value),
            StyleProperty::AnnotationSpace(value) => AnnotationSpace(*value),
        }
    }

    pub(crate) fn resolve_entire_style_set<B: Brush>(
        &mut self,
        fcx: &mut FontContext,
        raw_style: &TextStyle<'_, '_, B>,
        scale: f32,
    ) -> ResolvedStyle<B> {
        ResolvedStyle {
            parent: 0,
            font_family: self.resolve_font_family(fcx, &raw_style.font_family),
            font_size: raw_style.font_size * scale,
            font_width: raw_style.font_width,
            font_style: raw_style.font_style,
            font_weight: raw_style.font_weight,
            font_variations: self.resolve_variations(&raw_style.font_variations),
            font_features: self.resolve_features(&raw_style.font_features),
            locale: raw_style.locale,
            brush: raw_style.brush.clone(),
            underline: ResolvedDecoration {
                enabled: raw_style.has_underline,
                offset: raw_style.underline_offset.map(|x| x * scale),
                size: raw_style.underline_size.map(|x| x * scale),
                brush: raw_style.underline_brush.clone(),
            },
            strikethrough: ResolvedDecoration {
                enabled: raw_style.has_strikethrough,
                offset: raw_style.strikethrough_offset.map(|x| x * scale),
                size: raw_style.strikethrough_size.map(|x| x * scale),
                brush: raw_style.strikethrough_brush.clone(),
            },
            line_height: raw_style.line_height.scale(scale),
            vertical_align: raw_style.vertical_align.scale(scale),
            word_spacing: raw_style.word_spacing * scale,
            letter_spacing: raw_style.letter_spacing * scale,
            word_break: raw_style.word_break,
            line_break: raw_style.line_break,
            overflow_wrap: raw_style.overflow_wrap,
            text_wrap_mode: raw_style.text_wrap_mode,
            white_space_collapse: raw_style.white_space_collapse,
            tab_size: scale_tab_size(raw_style.tab_size, scale),
            soft_hyphen: raw_style.soft_hyphen.clone(),
            dictionary_breaks: raw_style.dictionary_breaks,
            wrap_avoid_depth: raw_style.wrap_avoid_depth,
            hanging_punctuation: raw_style.hanging_punctuation,
            full_width_space: raw_style.full_width_space,
            isolates: raw_style.isolates,
            phrase_breaks: raw_style.phrase_breaks,
            font_size_adjust: raw_style.font_size_adjust,
            font_variant_position: raw_style.font_variant_position,
            auto_optical_size: raw_style.auto_optical_size,
            language_override: raw_style.language_override,
            text_spacing_trim: raw_style.text_spacing_trim,
            text_autospace: raw_style.text_autospace,
            text_autospace_size: raw_style.text_autospace_size,
            hyphenate_limit_lines: raw_style.hyphenate_limit_lines,
            upright: raw_style.upright,
            vertical: raw_style.vertical,
            font_variant_emoji: raw_style.font_variant_emoji,
            text_justify: raw_style.text_justify,
            spacing_scales: raw_style.spacing_scales,
            annotation_space: raw_style.annotation_space.scale(scale),
            text_box_trim: raw_style.text_box_trim,
            separate_snap: raw_style.separate_snap,
            is_contents: raw_style.is_contents,
        }
    }

    /// Resolves a `font-family` value.
    pub(crate) fn resolve_font_family(
        &mut self,
        fcx: &mut FontContext,
        value: &FontFamily<'_>,
    ) -> Resolved<FamilyId> {
        self.tmp_families.clear();
        match value {
            FontFamily::Source(source) => {
                for family in FontFamilyName::parse_css_list(source).map_while(Result::ok) {
                    match family {
                        FontFamilyName::Named(name) => {
                            if let Some(family) = fcx.collection.family_by_name(&name) {
                                self.tmp_families.push(family.id());
                            }
                        }
                        FontFamilyName::Generic(family) => {
                            self.tmp_families
                                .extend(fcx.collection.generic_families(family));
                        }
                    }
                }
            }
            FontFamily::Single(family) => match family {
                FontFamilyName::Named(name) => {
                    if let Some(family) = fcx.collection.family_by_name(name) {
                        self.tmp_families.push(family.id());
                    }
                }
                FontFamilyName::Generic(family) => {
                    self.tmp_families
                        .extend(fcx.collection.generic_families(*family));
                }
            },
            FontFamily::List(families) => {
                let families: &[FontFamilyName<'_>] = families.borrow();
                for family in families {
                    match family {
                        FontFamilyName::Named(name) => {
                            if let Some(family) = fcx.collection.family_by_name(name) {
                                self.tmp_families.push(family.id());
                            }
                        }
                        FontFamilyName::Generic(family) => {
                            self.tmp_families
                                .extend(fcx.collection.generic_families(*family));
                        }
                    }
                }
            }
        }
        let resolved = self.families.insert(&self.tmp_families);
        self.tmp_families.clear();
        resolved
    }

    /// Resolves font variation settings.
    pub(crate) fn resolve_variations(
        &mut self,
        variations: &FontVariations<'_>,
    ) -> Resolved<FontVariation> {
        match variations {
            FontVariations::Source(source) => {
                self.tmp_variations.clear();
                self.tmp_variations
                    .extend(FontVariation::parse_css_list(source).map_while(Result::ok));
            }
            FontVariations::List(settings) => {
                self.tmp_variations.clear();
                self.tmp_variations.extend_from_slice(settings);
            }
        }
        if self.tmp_variations.is_empty() {
            return Resolved::default();
        }
        self.tmp_variations.sort_by_key(|a| a.tag);
        let resolved = self.variations.insert(&self.tmp_variations);
        self.tmp_variations.clear();
        resolved
    }

    /// Resolves font feature settings.
    pub(crate) fn resolve_features(
        &mut self,
        features: &FontFeatures<'_>,
    ) -> Resolved<FontFeature> {
        match features {
            FontFeatures::Source(source) => {
                self.tmp_features.clear();
                self.tmp_features
                    .extend(FontFeature::parse_css_list(source).map_while(Result::ok));
            }
            FontFeatures::List(settings) => {
                self.tmp_features.clear();
                self.tmp_features.extend_from_slice(settings);
            }
        }
        if self.tmp_features.is_empty() {
            return Resolved::default();
        }
        self.tmp_features.sort_by_key(|a| a.tag);
        let resolved = self.features.insert(&self.tmp_features);
        self.tmp_features.clear();
        resolved
    }

    /// Returns the list of font families for the specified handle.
    pub(crate) fn stack(&self, stack: Resolved<FamilyId>) -> Option<&[FamilyId]> {
        self.families.get(stack)
    }

    /// Returns the list of font variations for the specified handle.
    pub(crate) fn variations(
        &self,
        variations: Resolved<FontVariation>,
    ) -> Option<&[FontVariation]> {
        self.variations.get(variations)
    }

    /// Returns the list of font features for the specified handle.
    pub(crate) fn features(&self, features: Resolved<FontFeature>) -> Option<&[FontFeature]> {
        self.features.get(features)
    }

    /// Clears the resources in the context.
    pub(crate) fn clear(&mut self) {
        self.families.clear();
        self.variations.clear();
        self.features.clear();
    }
}

/// Style property with resolved resources.
#[derive(Clone, PartialEq)]
pub(crate) enum ResolvedProperty<B: Brush> {
    /// `font-family`.
    FontFamily(Resolved<FamilyId>),
    /// Font size.
    FontSize(f32),
    /// Font width.
    FontWidth(FontWidth),
    /// Font style.
    FontStyle(FontStyle),
    /// Font weight.
    FontWeight(FontWeight),
    /// Font variation settings.
    FontVariations(Resolved<FontVariation>),
    /// Font feature settings.
    FontFeatures(Resolved<FontFeature>),
    /// Locale.
    Locale(Option<Language>),
    /// Brush for rendering text.
    Brush(B),
    /// Underline decoration.
    Underline(bool),
    /// Offset of the underline decoration.
    UnderlineOffset(Option<f32>),
    /// Size of the underline decoration.
    UnderlineSize(Option<f32>),
    /// Brush for rendering the underline decoration.
    UnderlineBrush(Option<B>),
    /// Strikethrough decoration.
    Strikethrough(bool),
    /// Offset of the strikethrough decoration.
    StrikethroughOffset(Option<f32>),
    /// Size of the strikethrough decoration.
    StrikethroughSize(Option<f32>),
    /// Brush for rendering the strikethrough decoration.
    StrikethroughBrush(Option<B>),
    /// Line height.
    LineHeight(LineHeight),
    /// Vertical alignment within the line.
    VerticalAlign(VerticalAlign),
    /// Extra spacing between words.
    WordSpacing(f32),
    /// Extra spacing between letters.
    LetterSpacing(f32),
    /// Control over where words can wrap.
    WordBreak(WordBreak),
    /// Strictness of line-breaking rules.
    LineBreak(LineBreak),
    /// Control over "emergency" line-breaking.
    OverflowWrap(OverflowWrap),
    /// Control over non-"emergency" line-breaking.
    TextWrapMode(TextWrapMode),
    /// Whitespace collapsing and hanging behavior.
    WhiteSpaceCollapse(WhiteSpaceCollapse),
    /// pyro: the distance between tab stops, a length scaled.
    TabSize(crate::style::TabSize),
    /// pyro: what a soft hyphen does at the end of a line.
    SoftHyphen(crate::style::SoftHyphen),
    /// pyro: whether lines may break where dictionaries find word boundaries.
    DictionaryBreaks(bool),
    WrapAvoidDepth(u8),
    HangingPunctuation(u8),
    FullWidthSpace(bool),
    Isolates(bool),
    /// pyro: whether lines break between phrases (CSS `word-break: auto-phrase`).
    PhraseBreaks(bool),
    /// pyro: CSS `font-size-adjust`.
    FontSizeAdjust(Option<crate::style::FontSizeAdjust>),
    /// pyro: CSS `font-variant-position`.
    FontVariantPosition(Option<crate::style::FontVariantPosition>),
    /// pyro: whether the first font variation is the automatic `opsz`.
    AutoOpticalSize(bool),
    /// pyro: the OpenType language system to shape with.
    LanguageOverride(Option<[u8; 4]>),
    /// pyro: which fullwidth punctuation is set half-width.
    TextSpacingTrim(crate::style::TextSpacingTrim),
    /// pyro: where space is added between ideographs and other characters.
    TextAutospace(crate::style::TextAutospace),
    /// pyro: fraction of `font_size` added by `text-autospace`.
    TextAutospaceSize(f32),
    /// pyro: maximum consecutive hyphenated lines (`hyphenate-limit-lines`).
    HyphenateLimitLines(Option<u32>),
    /// pyro: upright glyphs in a vertical line.
    Upright(bool),
    /// pyro: text in a vertical line.
    Vertical(bool),
    /// pyro: emoji or text presentation.
    FontVariantEmoji(crate::style::FontVariantEmoji),
    /// pyro: where justification adds space.
    TextJustify(crate::style::TextJustify),
    /// pyro: which of the letter and word spacing scale with the font size.
    SpacingScales(crate::style::SpacingScales),
    AnnotationSpace(crate::style::AnnotationSpace),
}

/// pyro: `tab_size` with a length in layout units.
fn scale_tab_size(tab_size: crate::style::TabSize, scale: f32) -> crate::style::TabSize {
    match tab_size {
        crate::style::TabSize::Length(length) => crate::style::TabSize::Length(length * scale),
        spaces => spaces,
    }
}

/// Flattened group of style properties.
#[derive(Clone, PartialEq, Debug, Default)]
pub(crate) struct ResolvedStyle<B: Brush> {
    /// Index in the style table of the style of the enclosing span (the root style refers to
    /// itself).
    pub(crate) parent: u16,
    /// `font-family`.
    pub(crate) font_family: Resolved<FamilyId>,
    /// Font size.
    pub(crate) font_size: f32,
    /// Font width.
    pub(crate) font_width: FontWidth,
    /// Font style.
    pub(crate) font_style: FontStyle,
    /// Font weight.
    pub(crate) font_weight: FontWeight,
    /// Font variation settings.
    pub(crate) font_variations: Resolved<FontVariation>,
    /// Font feature settings.
    pub(crate) font_features: Resolved<FontFeature>,
    /// Locale.
    pub(crate) locale: Option<Language>,
    /// Brush for rendering text.
    pub(crate) brush: B,
    /// Underline decoration.
    pub(crate) underline: ResolvedDecoration<B>,
    /// Strikethrough decoration.
    pub(crate) strikethrough: ResolvedDecoration<B>,
    /// Line height.
    pub(crate) line_height: LineHeight,
    /// Vertical alignment within the line.
    pub(crate) vertical_align: VerticalAlign,
    /// Extra spacing between words.
    pub(crate) word_spacing: f32,
    /// Extra spacing between letters.
    pub(crate) letter_spacing: f32,
    /// Control over where words can wrap.
    pub(crate) word_break: WordBreak,
    /// Strictness of line-breaking rules.
    pub(crate) line_break: LineBreak,
    /// Control over "emergency" line-breaking.
    pub(crate) overflow_wrap: OverflowWrap,
    /// Control over non-"emergency" line-breaking.
    pub(crate) text_wrap_mode: TextWrapMode,
    /// Whitespace collapsing and hanging behavior.
    pub(crate) white_space_collapse: WhiteSpaceCollapse,
    /// pyro: the distance between tab stops, a length scaled.
    pub(crate) tab_size: crate::style::TabSize,
    /// pyro: what a soft hyphen does at the end of a line.
    pub(crate) soft_hyphen: crate::style::SoftHyphen,
    /// pyro: whether lines may break where dictionaries find word boundaries.
    pub(crate) dictionary_breaks: bool,
    /// pyro: see [`crate::TextStyle::wrap_avoid_depth`].
    pub(crate) wrap_avoid_depth: u8,
    /// pyro: see [`crate::TextStyle::hanging_punctuation`].
    pub(crate) hanging_punctuation: u8,
    /// pyro: see [`crate::TextStyle::full_width_space`].
    pub(crate) full_width_space: bool,
    /// pyro: the span is a bidi isolate (see [`crate::TextStyle::isolates`]).
    pub(crate) isolates: bool,
    /// pyro: whether lines break between phrases ([`TextStyle::phrase_breaks`]).
    pub(crate) phrase_breaks: bool,
    /// pyro: CSS `font-size-adjust` ([`TextStyle::font_size_adjust`]).
    pub(crate) font_size_adjust: Option<crate::style::FontSizeAdjust>,
    /// pyro: CSS `font-variant-position` ([`TextStyle::font_variant_position`]).
    pub(crate) font_variant_position: Option<crate::style::FontVariantPosition>,
    /// pyro: whether the first font variation is the automatic `opsz`
    /// ([`TextStyle::auto_optical_size`]).
    pub(crate) auto_optical_size: bool,
    /// pyro: the OpenType language system to shape with ([`TextStyle::language_override`]).
    pub(crate) language_override: Option<[u8; 4]>,
    /// pyro: which fullwidth punctuation is set half-width.
    pub(crate) text_spacing_trim: crate::style::TextSpacingTrim,
    /// pyro: where space is added between ideographs and other characters.
    pub(crate) text_autospace: crate::style::TextAutospace,
    /// pyro: fraction of `font_size` added by `text-autospace`.
    pub(crate) text_autospace_size: f32,
    /// pyro: maximum consecutive hyphenated lines (`hyphenate-limit-lines`).
    pub(crate) hyphenate_limit_lines: Option<u32>,
    /// pyro: upright glyphs in a vertical line.
    pub(crate) upright: bool,
    /// pyro: text in a vertical line (`TextStyle::vertical`).
    pub(crate) vertical: bool,
    /// pyro: `TextStyle::font_variant_emoji`.
    pub(crate) font_variant_emoji: crate::style::FontVariantEmoji,
    /// pyro: where justification adds space.
    pub(crate) text_justify: crate::style::TextJustify,
    /// pyro: which of the letter and word spacing scale with the font size.
    pub(crate) spacing_scales: crate::style::SpacingScales,
    /// pyro: room beyond the content area ([`TextStyle::annotation_space`]), scaled.
    pub(crate) annotation_space: AnnotationSpace,
    /// pyro: the edges the content area is trimmed to ([`TextStyle::text_box_trim`]).
    pub(crate) text_box_trim: TextBoxTrim,
    /// pyro: whether aligned line snapping keeps this span separate (`TextStyle::separate_snap`).
    pub(crate) separate_snap: bool,
    /// pyro: whether this style belongs to a `display: contents` element (`TextStyle::is_contents`).
    pub(crate) is_contents: bool,
}

impl<B: Brush> ResolvedStyle<B> {
    /// Applies the specified property to this style.
    pub(crate) fn apply(&mut self, property: ResolvedProperty<B>) {
        use ResolvedProperty::*;
        match property {
            FontFamily(value) => self.font_family = value,
            FontSize(value) => self.font_size = value,
            FontWidth(value) => self.font_width = value,
            FontStyle(value) => self.font_style = value,
            FontWeight(value) => self.font_weight = value,
            FontVariations(value) => self.font_variations = value,
            FontFeatures(value) => self.font_features = value,
            Locale(value) => self.locale = value,
            Brush(value) => self.brush = value,
            Underline(value) => self.underline.enabled = value,
            UnderlineOffset(value) => self.underline.offset = value,
            UnderlineSize(value) => self.underline.size = value,
            UnderlineBrush(value) => self.underline.brush = value,
            Strikethrough(value) => self.strikethrough.enabled = value,
            StrikethroughOffset(value) => self.strikethrough.offset = value,
            StrikethroughSize(value) => self.strikethrough.size = value,
            StrikethroughBrush(value) => self.strikethrough.brush = value,
            LineHeight(value) => self.line_height = value,
            VerticalAlign(value) => self.vertical_align = value,
            WordSpacing(value) => self.word_spacing = value,
            LetterSpacing(value) => self.letter_spacing = value,
            WordBreak(value) => self.word_break = value,
            LineBreak(value) => self.line_break = value,
            OverflowWrap(value) => self.overflow_wrap = value,
            TextWrapMode(value) => self.text_wrap_mode = value,
            WhiteSpaceCollapse(value) => self.white_space_collapse = value,
            TabSize(value) => self.tab_size = value,
            SoftHyphen(value) => self.soft_hyphen = value,
            DictionaryBreaks(value) => self.dictionary_breaks = value,
            WrapAvoidDepth(value) => self.wrap_avoid_depth = value,
            HangingPunctuation(value) => self.hanging_punctuation = value,
            FullWidthSpace(value) => self.full_width_space = value,
            Isolates(value) => self.isolates = value,
            PhraseBreaks(value) => self.phrase_breaks = value,
            FontSizeAdjust(value) => self.font_size_adjust = value,
            FontVariantPosition(value) => self.font_variant_position = value,
            AutoOpticalSize(value) => self.auto_optical_size = value,
            LanguageOverride(value) => self.language_override = value,
            TextSpacingTrim(value) => self.text_spacing_trim = value,
            TextAutospace(value) => self.text_autospace = value,
            TextAutospaceSize(value) => self.text_autospace_size = value,
            HyphenateLimitLines(value) => self.hyphenate_limit_lines = value,
            Upright(value) => self.upright = value,
            Vertical(value) => self.vertical = value,
            FontVariantEmoji(value) => self.font_variant_emoji = value,
            TextJustify(value) => self.text_justify = value,
            SpacingScales(value) => self.spacing_scales = value,
            AnnotationSpace(value) => self.annotation_space = value,
        }
    }

    pub(crate) fn check(&self, property: &ResolvedProperty<B>) -> bool {
        use ResolvedProperty::*;
        match property {
            FontFamily(value) => self.font_family == *value,
            FontSize(value) => nearly_eq(self.font_size, *value),
            FontWidth(value) => self.font_width == *value,
            FontStyle(value) => self.font_style == *value,
            FontWeight(value) => self.font_weight == *value,
            FontVariations(value) => self.font_variations == *value,
            FontFeatures(value) => self.font_features == *value,
            Locale(value) => self.locale == *value,
            Brush(value) => self.brush == *value,
            Underline(value) => self.underline.enabled == *value,
            UnderlineOffset(value) => self.underline.offset == *value,
            UnderlineSize(value) => self.underline.size == *value,
            UnderlineBrush(value) => self.underline.brush == *value,
            Strikethrough(value) => self.strikethrough.enabled == *value,
            StrikethroughOffset(value) => self.strikethrough.offset == *value,
            StrikethroughSize(value) => self.strikethrough.size == *value,
            StrikethroughBrush(value) => self.strikethrough.brush == *value,
            LineHeight(value) => self.line_height.nearly_eq(*value),
            VerticalAlign(value) => self.vertical_align.nearly_eq(*value),
            WordSpacing(value) => nearly_eq(self.word_spacing, *value),
            LetterSpacing(value) => nearly_eq(self.letter_spacing, *value),
            WordBreak(value) => self.word_break == *value,
            LineBreak(value) => self.line_break == *value,
            OverflowWrap(value) => self.overflow_wrap == *value,
            TextWrapMode(value) => self.text_wrap_mode == *value,
            WhiteSpaceCollapse(value) => self.white_space_collapse == *value,
            TabSize(value) => self.tab_size == *value,
            SoftHyphen(value) => self.soft_hyphen == *value,
            DictionaryBreaks(value) => self.dictionary_breaks == *value,
            WrapAvoidDepth(value) => self.wrap_avoid_depth == *value,
            HangingPunctuation(value) => self.hanging_punctuation == *value,
            FullWidthSpace(value) => self.full_width_space == *value,
            Isolates(value) => self.isolates == *value,
            PhraseBreaks(value) => self.phrase_breaks == *value,
            FontSizeAdjust(value) => self.font_size_adjust == *value,
            FontVariantPosition(value) => self.font_variant_position == *value,
            AutoOpticalSize(value) => self.auto_optical_size == *value,
            LanguageOverride(value) => self.language_override == *value,
            TextSpacingTrim(value) => self.text_spacing_trim == *value,
            TextAutospace(value) => self.text_autospace == *value,
            TextAutospaceSize(value) => nearly_eq(self.text_autospace_size, *value),
            HyphenateLimitLines(value) => self.hyphenate_limit_lines == *value,
            Upright(value) => self.upright == *value,
            Vertical(value) => self.vertical == *value,
            FontVariantEmoji(value) => self.font_variant_emoji == *value,
            TextJustify(value) => self.text_justify == *value,
            SpacingScales(value) => self.spacing_scales == *value,
            AnnotationSpace(value) => self.annotation_space == *value,
        }
    }

    pub(crate) fn as_layout_style(&self) -> layout::Style<B> {
        layout::Style {
            parent: self.parent,
            brush: self.brush.clone(),
            underline: self.underline.as_layout_decoration(&self.brush),
            strikethrough: self.strikethrough.as_layout_decoration(&self.brush),
            line_height: self.line_height,
            vertical_align: self.vertical_align,
            overflow_wrap: self.overflow_wrap,
            text_wrap_mode: self.text_wrap_mode,
            white_space_collapse: self.white_space_collapse,
            tab_size: self.tab_size,
            wrap_avoid_depth: self.wrap_avoid_depth,
            hanging_punctuation: self.hanging_punctuation,
            soft_hyphen: self.soft_hyphen.clone(),
            hyphenate_limit_lines: self.hyphenate_limit_lines,
            text_spacing_trim: self.text_spacing_trim,
            upright: self.upright,
            letter_spacing: self.letter_spacing,
            locale: self.locale,
            separate_snap: self.separate_snap,
        }
    }
}

/// Underline or strikethrough decoration.
#[derive(Clone, PartialEq, Default, Debug)]
pub(crate) struct ResolvedDecoration<B: Brush> {
    /// True if the decoration is enabled.
    pub(crate) enabled: bool,
    /// Offset of the decoration from the baseline.
    pub(crate) offset: Option<f32>,
    /// Thickness of the decoration stroke.
    pub(crate) size: Option<f32>,
    /// Brush for the decoration.
    pub(crate) brush: Option<B>,
}

impl<B: Brush> ResolvedDecoration<B> {
    /// Convert into a layout Decoration (filtering out disabled decorations)
    pub(crate) fn as_layout_decoration(&self, default_brush: &B) -> Option<layout::Decoration<B>> {
        if self.enabled {
            Some(layout::Decoration {
                brush: self.brush.clone().unwrap_or_else(|| default_brush.clone()),
                offset: self.offset,
                size: self.size,
            })
        } else {
            None
        }
    }
}
