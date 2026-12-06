// Copyright 2026 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Shaping of text.

use alloc::vec::Vec;
use core::mem;
use harfrust::ShapeOptions as HarfShapeOptions;
use linebender_resource_handle::{Blob, FontData};
use parlance::{FontFeature, FontVariation, Language};

use crate::{
    Analysis, CharInfo, ShapedText,
    itemize::{Item, Segment, TextRange},
    lru_cache::LruCache,
    shape::{CharCluster, SpacingTrim, cache, han_kerning},
};

/// Runs `$f` with the glyph cache. With `std` it is one per thread, shared
/// by every `Shaper` (every document): its keys hold the font's blob id and
/// the run's exact shaping inputs, so a document reusing a font blob (the
/// system fonts; web fonts its embedder interns) reuses its glyphs, as
/// Chromium's shape caches serve every document.
#[cfg(feature = "std")]
macro_rules! with_glyph_cache {
    ($scx:expr, $f:expr) => {
        GLYPH_CACHE.with(|cache| ($f)(&mut *cache.borrow_mut()))
    };
}
#[cfg(not(feature = "std"))]
macro_rules! with_glyph_cache {
    ($scx:expr, $f:expr) => {
        ($f)(&mut $scx.glyph_cache)
    };
}

#[cfg(feature = "std")]
std::thread_local! {
    static GLYPH_CACHE: core::cell::RefCell<cache::GlyphCache> = Default::default();
}

/// Shaping options for one item.
///
/// These are styling options relevant for shaping. They're styling, in that they're not derived
/// from the underlying text. When you [shape the text][`Shaper::shape_text`], you should split the
/// text into [`Item`]s at the points where these options change.
#[derive(Debug)]
pub struct ShapeOptions<'a> {
    /// The font size to shape the item with.
    pub font_size: f32,
    /// pyro: the font size in points, for size-specific tracking (the AAT `trak` table, which
    /// harfrust applies; San Francisco has one). The same as `font_size` unless the layout is
    /// scaled: parley shapes a scaled layout at `font_size` times its scale, while tracking
    /// depends on the size the text is set in (CSS pixels), as in Core Text and Chromium.
    pub point_size: f32,
    /// The language to shape the item with.
    pub language: Option<Language>,
    /// The font features to shape the item with.
    ///
    /// If there are font features with duplicate [tags][`FontFeature::tag`], later values override
    /// earlier values.
    pub features: &'a [FontFeature],
    /// The font variations that are constant over an item.
    pub variations: &'a [FontVariation],
    /// pyro: whether a font is used at its `size-adjust` (`fontique::Synthesis::size_adjust`):
    /// not when CSS `font-size-adjust` sets the size, which fixes a metric of every font.
    pub face_size_adjust: bool,
    /// pyro: CSS `font-size-adjust`: scales each font used in a run so that its named metric
    /// matches `value` times `font_size`.
    pub font_size_adjust: Option<FontSizeAdjust>,
    /// pyro: CSS `font-variant-position`: when `subs`/`sups` is not supported for every glyph in
    /// the run, synthesize subscript/superscript by scaling and shifting the run.
    pub variant_position: Option<FontVariantPosition>,
    /// pyro: whether the first of `variations` is the automatic `opsz` (CSS
    /// `font-optical-sizing: auto`): it follows a face's `size-adjust`, and a face's
    /// `font-variation-settings` descriptor overrides it.
    pub auto_opsz: bool,
    /// pyro: the OpenType language system tag to shape with instead of `language`'s (CSS
    /// `font-language-override`).
    pub language_override: Option<[u8; 4]>,
    /// pyro: how the item's fullwidth punctuation is trimmed (CSS `text-spacing-trim`).
    pub spacing_trim: SpacingTrim,
    /// pyro: whether an atomic inline (or an inline box edge with width) sits right before the
    /// item: its first character has no punctuation before it to be trimmed against, and no text
    /// before it to join with.
    pub isolated_before: bool,
    /// pyro: whether an atomic inline sits right after the item.
    pub isolated_after: bool,
    /// pyro: the item stands upright in a vertical line: in a font with vertical metrics its
    /// advances and offsets along the line are the ones shaping it top to bottom gives
    /// (`vmtx`, with `vhal`/`vchw`/`vpal`/`vkrn` for `halt`/`chws`/`palt`/`kern`).
    pub vertical_upright: bool,
    /// pyro: the item's `white-space` preserves segment breaks: a line or paragraph separator
    /// (U+2028, U+2029) breaks the line there, where elsewhere it is shown as a space.
    pub preserved_breaks: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
/// CSS `font-variant-position`: subscript or superscript.
pub enum FontVariantPosition {
    /// `sub`
    Sub,
    /// `super`
    Super,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
/// The font metric matched by CSS `font-size-adjust`.
pub enum FontSizeAdjustMetric {
    /// `ex-height`
    ExHeight,
    /// `cap-height`
    CapHeight,
    /// `ch-width`
    ChWidth,
    /// `ic-width`
    IcWidth,
    /// `ic-height`
    IcHeight,
}

#[derive(Copy, Clone, Debug, PartialEq)]
/// CSS `font-size-adjust`: target aspect ratio for a font metric.
pub struct FontSizeAdjust {
    /// Which metric is matched.
    pub metric: FontSizeAdjustMetric,
    /// Target ratio of the metric to the font size.
    pub value: f32,
}

/// Computes the scale factor `font-size-adjust` applies to `font` at `font_size`.
pub fn font_size_adjust_scale(
    font: &FontInstance,
    font_size: f32,
    variations: &[FontVariation],
    adjust: FontSizeAdjust,
) -> f32 {
    use skrifa::MetadataProvider as _;
    if !(font_size > 0.0) || !adjust.value.is_finite() {
        return 1.0;
    }
    let Ok(font_ref) = skrifa::FontRef::from_index(font.font.data.as_ref(), font.font.index) else {
        return 1.0;
    };
    let location = font_ref.axes().location(
        font.synthesis
            .variation_settings()
            .iter()
            .map(|(tag, value)| (skrifa::Tag::new(&tag.to_be_bytes()), *value))
            .chain(
                variations
                    .iter()
                    .map(|v| (skrifa::Tag::new(&v.tag.to_bytes()), v.value)),
            ),
    );
    let metrics = skrifa::metrics::Metrics::new(
        &font_ref,
        skrifa::prelude::Size::new(font_size),
        &location,
    );
    let advance_of = |ch: char| -> Option<f32> {
        let upem = metrics.units_per_em;
        if upem == 0 {
            return None;
        }
        let gid = font_ref.charmap().map(ch)?;
        let gm = skrifa::metrics::GlyphMetrics::new(
            &font_ref,
            skrifa::prelude::Size::unscaled(),
            &location,
        );
        let adv = gm.advance_width(gid)?;
        Some(adv * (font_size / f32::from(upem)))
    };
    let metric = match adjust.metric {
        FontSizeAdjustMetric::ExHeight => metrics.x_height.unwrap_or(font_size * 0.5),
        FontSizeAdjustMetric::CapHeight => metrics.cap_height.unwrap_or(metrics.ascent),
        FontSizeAdjustMetric::ChWidth => advance_of('0').unwrap_or(font_size * 0.5),
        FontSizeAdjustMetric::IcWidth | FontSizeAdjustMetric::IcHeight => {
            advance_of('\u{6C34}').unwrap_or(font_size)
        }
    };
    let ratio = metric / font_size;
    if ratio > 0.0 && ratio.is_finite() {
        adjust.value / ratio
    } else {
        1.0
    }
}

/// The font instance to shape an item with.
#[derive(Clone, Debug, PartialEq)]
pub struct FontInstance {
    /// The font.
    pub font: FontData,
    /// Font synthesis suggestions.
    // TODO: Synthesis carries more than we need, and ties us to `fontique`. We can likely change
    // this to opaque user data.
    pub synthesis: fontique::Synthesis,
}

impl FontInstance {
    /// Horizontal advance of the face's space at the specified CSS size and variations.
    pub fn space_advance(&self, size: f32, variations: &[FontVariation]) -> Option<f32> {
        use skrifa::MetadataProvider as _;
        let face = skrifa::FontRef::from_index(self.font.data.as_ref(), self.font.index).ok()?;
        let location = face.axes().location(variations_iter(&self.synthesis, variations).map(|setting| (setting.tag, setting.value)));
        let glyph = face.charmap().map(' ')?;
        face.glyph_metrics(skrifa::instance::Size::new(size * self.synthesis.size_adjust()), &location)
            .advance_width(glyph)
    }

    /// Borrow this font instance.
    #[inline]
    pub fn as_ref(&self) -> FontInstanceRef<'_> {
        FontInstanceRef {
            data: &self.font.data,
            index: self.font.index,
            synthesis: &self.synthesis,
        }
    }
}

/// A borrowed [`FontInstance`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontInstanceRef<'a> {
    /// Blob containing the content of the font file.
    pub data: &'a Blob<u8>,
    /// Index of the font in a collection, or 0 for a single font.
    pub index: u32,
    /// Font synthesis suggestions.
    pub synthesis: &'a fontique::Synthesis,
}

impl From<FontInstanceRef<'_>> for FontInstance {
    #[inline]
    fn from(font: FontInstanceRef<'_>) -> Self {
        Self {
            font: FontData {
                data: font.data.clone(),
                index: font.index,
            },
            synthesis: *font.synthesis,
        }
    }
}

/// Reusable scratch to shape text using [`Self::shape_text`].
pub struct Shaper {
    /// Shaped runs by their shaping inputs (see [`with_glyph_cache`]); only
    /// without `std`, which keeps one per thread.
    #[cfg(not(feature = "std"))]
    glyph_cache: cache::GlyphCache,
    shape_data_cache: LruCache<cache::ShapeDataKey, harfrust::ShaperData>,
    shape_instance_cache: LruCache<cache::ShapeInstanceId, harfrust::ShaperInstance>,
    shape_plan_cache: LruCache<cache::ShapePlanId, harfrust::ShapePlan>,
    unicode_buffer: Option<harfrust::UnicodeBuffer>,
    features: Vec<harfrust::Feature>,
    char_cluster: CharCluster,
    /// pyro: what fullwidth punctuation trimming knows about fonts (`han_kerning::FontData`), by
    /// font blob, index and language.
    han_fonts: Vec<(u64, u32, Option<harfrust::Language>, han_kerning::FontData)>,
    /// Reusable scratch for `shape_segment` (`shapes_word_by_word` cache).
    word_fonts: Vec<(u64, u32, bool)>,
}

impl Default for Shaper {
    fn default() -> Self {
        const MAX_ENTRIES: usize = 16;
        Self {
            #[cfg(not(feature = "std"))]
            glyph_cache: cache::GlyphCache::default(),
            shape_data_cache: LruCache::new(MAX_ENTRIES),
            shape_instance_cache: LruCache::new(MAX_ENTRIES),
            shape_plan_cache: LruCache::new(MAX_ENTRIES),
            unicode_buffer: Some(harfrust::UnicodeBuffer::new()),
            features: Vec::new(),
            char_cluster: CharCluster::default(),
            han_fonts: Vec::new(),
            word_fonts: Vec::new(),
        }
    }
}

impl core::fmt::Debug for Shaper {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Shaper").finish_non_exhaustive()
    }
}

impl Shaper {
    /// Shape text into glyphs, overwriting `shaped_text`.
    ///
    /// The `text` passed in must be the same as used for producing `analysis`.
    ///
    /// This uses the items returned by `items`, and further itemizes the text into
    /// individually-shapeable segments of constant bidi level and script. `items` should be used to
    /// split on properties like shaping-relevant style changes (e.g., font size) or properties like
    /// language.
    ///
    /// `char_style_indices` holds per-character style indices; these are copied onto
    /// [`Character`][super::Character`] and [`ShapedCluster`][super::ShapedCluster]. A shaped
    /// cluster's style index is that of its logically first constituent character.
    ///
    /// Characters that don't have a particular script have their script resolved based on
    /// surrounding context (see [`Segment::script`]).
    ///
    /// Each segment is then broken into runs of maximal sequences of character clusters for which
    /// `select_font` returns the same font.
    ///
    /// # Panics
    ///
    /// Panics if `items` does not cover the entire source text, or the font returned by
    /// `select_font` is malformed.
    pub fn shape_text<'options>(
        &mut self,
        text: &str,
        analysis: &Analysis,
        // TODO: rename to something like `user_data` (s.t. we don't assume it's a style per se).
        char_style_indices: &[u16],
        items: impl IntoIterator<Item = Item<'options>>,
        mut select_font: impl FontSelector,
        shaped_text: &mut ShapedText,
    ) {
        shaped_text.clear();
        shaped_text.reserve(text.len());

        let char_count = analysis.char_info().len();
        debug_assert_eq!(
            char_style_indices.len(),
            char_count,
            "The number of character style indices must be equal to the character count"
        );

        let mut previous_item_end = 0;
        let mut itemizer = analysis.itemize(text);

        for item in items {
            assert!(
                item.char_end > previous_item_end,
                "item ends must be strictly increasing"
            );
            assert!(
                item.char_end as usize <= char_count,
                "items must not span past the text"
            );

            let mut first_segment = true;
            loop {
                let segment = itemizer
                    .next(
                        #[inline(always)]
                        |text_range| text_range.char_range.end == item.char_end as usize,
                    )
                    .expect("A segment must be yielded, given items tile the full text exactly");

                let item_edges = (
                    mem::take(&mut first_segment),
                    segment.range.char_range.end == item.char_end as usize,
                );
                if shape_segment(
                    self,
                    text,
                    &segment,
                    item_edges,
                    &item.options,
                    &mut select_font,
                    analysis.char_info(),
                    char_style_indices,
                    shaped_text,
                )
                .is_err()
                {
                    // Abort on error. This happens iff `FontSelector::select_font` failed to return a
                    // font. By aborting we ensure `ShapedText` covers the source text contiguously (as
                    // we need a font to construct `ShapedRun`).
                    return;
                };

                debug_assert!(
                    segment.range.char_range.end <= item.char_end as usize,
                    "Segments must not span past the item."
                );
                if segment.range.char_range.end == item.char_end as usize {
                    break;
                }
            }

            previous_item_end = item.char_end;
        }

        assert_eq!(
            previous_item_end as usize, char_count,
            "`items` does not cover the entire source text"
        );
        debug_assert_eq!(
            shaped_text.characters().len(),
            char_count,
            "All characters must have been processed"
        );
    }
}

/// Shape one segment.
///
/// Returns `Err(())` if shaping should be aborted, which happens iff [`FontSelector::select_font`]
/// returned `None`.
fn shape_segment(
    scx: &mut Shaper,
    text: &str,
    segment: &Segment,
    (at_item_start, at_item_end): (bool, bool),
    options: &ShapeOptions<'_>,
    select_font: &mut impl FontSelector,
    char_info: &[CharInfo],
    char_style_indices: &[u16],
    shaped_text: &mut ShapedText,
) -> Result<(), ()> {
    select_font.begin_segment(segment, options);

    let text_range = &segment.range.byte_range;
    let char_range = &segment.range.char_range;

    let segment_text = &text[text_range.clone()];

    // Only process current segment
    let segment_char_info = &char_info[char_range.start..char_range.end];
    let segment_char_style_indices = &char_style_indices[char_range.start..char_range.end];

    if segment_text.is_empty() {
        return Ok(()); // No clusters
    }

    let char_cluster = &mut scx.char_cluster;

    // Shaping inputs that are constant over the segment.
    let direction = if segment.bidi_level.is_rtl() {
        harfrust::Direction::RightToLeft
    } else {
        harfrust::Direction::LeftToRight
    };
    let hb_script = script_to_harfrust(segment.script);
    // pyro: `font-language-override` names the OpenType language system itself (harfrust takes
    // it as the private-use subtag `x-hbot<tag>`, upper-cased). Registered tags are upper case: one
    // with a lower-case letter (`"trk"`) matches none, which is the script's default system.
    let language = match options.language_override {
        Some(tag) if tag.iter().any(u8::is_ascii_lowercase) => None,
        Some(tag) => core::str::from_utf8(&tag).ok().and_then(|tag| {
            alloc::format!("x-hbot{}", tag.trim_end().to_ascii_lowercase())
                .parse::<harfrust::Language>()
                .ok()
        }),
        None => options
            .language
            .as_ref()
            .and_then(|lang| lang.as_str().parse::<harfrust::Language>().ok()),
    };
    scx.features.clear();
    scx.features.extend(options.features.iter().map(|feature| {
        harfrust::Feature::new(
            harfrust::Tag::new(&feature.tag.to_bytes()),
            feature.value as u32,
            ..,
        )
    }));

    // Shape a run of the segment with a single font, appending it to `shaped_text`.
    // pyro: `before`/`after`: the fonts of the runs around this one in the segment (whose
    // characters fullwidth punctuation trimming classes by their own font).
    let mut shape_run = |font: &FontInstance,
                         range: TextRange,
                         before_font: Option<&FontInstance>,
                         after_font: Option<&FontInstance>| {
        // pyro: a font its `@font-face` rule sizes (`size-adjust`) is shaped, measured and drawn
        // at the item's size times that factor.
        // pyro: and a face's `@font-face` features and variation settings
        // (`font-feature-settings`, `font-variation-settings` descriptors) apply under those of
        // the properties, over the automatic `opsz` (CSS Fonts 4 §7.2), which follows the
        // face's size.
        let face = font.synthesis.face_settings();
        let adjust = if let Some(fsa) = options.font_size_adjust {
            font_size_adjust_scale(font, options.font_size, options.variations, fsa)
        } else if options.face_size_adjust {
            font.synthesis.size_adjust()
        } else {
            1.0
        };
        let face_variations = face.as_ref().is_some_and(|face| !face.variations.is_empty());
        let auto_opsz_scaled = adjust != 1.0 && options.auto_opsz && !options.variations.is_empty();
        let variations: Vec<FontVariation>;
        let adjusted;
        let options = if adjust != 1.0 || face_variations {
            let (auto, rest) = if options.auto_opsz && !options.variations.is_empty() {
                (&options.variations[..1], &options.variations[1..])
            } else {
                (&[][..], options.variations)
            };
            variations = if face_variations || auto_opsz_scaled {
                auto.iter()
                    .map(|v| FontVariation { tag: v.tag, value: v.value * adjust })
                    .chain(face.iter().flat_map(|face| {
                        face.variations.iter().map(|(tag, value)| FontVariation {
                            tag: parlance::Tag::from_bytes(*tag),
                            value: *value,
                        })
                    }))
                    .chain(rest.iter().copied())
                    .collect()
            } else {
                options.variations.to_vec()
            };
            adjusted = ShapeOptions {
                font_size: options.font_size * adjust,
                point_size: options.point_size * adjust,
                language: options.language.clone(),
                features: options.features,
                variations: &variations,
                face_size_adjust: options.face_size_adjust,
                font_size_adjust: None,
                variant_position: options.variant_position,
                auto_opsz: false,
                language_override: options.language_override,
                spacing_trim: options.spacing_trim,
                isolated_before: options.isolated_before,
                isolated_after: options.isolated_after,
                vertical_upright: options.vertical_upright,
                preserved_breaks: options.preserved_breaks,
            };
            &adjusted
        } else {
            options
        };
        let face_features: Vec<harfrust::Feature>;
        let features: &[harfrust::Feature] = match &face {
            Some(face) if !face.features.is_empty() => {
                face_features = face
                    .features
                    .iter()
                    .map(|(tag, value)| harfrust::Feature::new(harfrust::Tag::new(tag), u32::from(*value), ..))
                    .chain(scx.features.iter().cloned())
                    .collect();
                &face_features
            }
            _ => &scx.features,
        };
        // pyro: the font is parsed only when something has to be built from it (shaper
        // data, instance, or the shaper of a run the glyph cache does not hold); a cached run needs
        // none of them, and its variation coords are the instance's.
        // TODO: How do we want to handle errors like this?
        let font_ref =
            || harfrust::FontRef::from_index(font.font.data.as_ref(), font.font.index).unwrap();

        // Create harfrust shaper
        let shaper_data = scx.shape_data_cache.entry(
            cache::ShapeDataKey::new(font.font.data.id(), font.font.index),
            || harfrust::ShaperData::new(&font_ref()),
        );
        let instance = scx.shape_instance_cache.entry(
            cache::ShapeInstanceKey::new(
                font.font.data.id(),
                font.font.index,
                &font.synthesis,
                Some(options.variations),
            ),
            || {
                harfrust::ShaperInstance::from_variations(
                    &font_ref(),
                    variations_iter(&font.synthesis, options.variations),
                )
            },
        );

        // Use the entire run text including newlines.
        let run_text = &text[range.byte_range.clone()];
        let pre = if range.byte_range.start == text_range.start && at_item_start && options.isolated_before {
            ""
        } else {
            &text[..range.byte_range.start]
        };
        let post = if range.byte_range.end == text_range.end && at_item_end && options.isolated_after {
            ""
        } else {
            &text[range.byte_range.end..]
        };

        // pyro: fullwidth punctuation next to punctuation is shaped with the font's `halt`
        // (CSS `text-spacing-trim`); the plan takes the feature without its ranges.
        let trim = (options.spacing_trim != SpacingTrim::None
            && !segment.bidi_level.is_rtl()
            && run_text.chars().any(han_kerning::is_candidate))
        .then(|| {
            let data = han_data(&mut scx.han_fonts, font, language.as_ref(), options).clone();
            // The characters around the run, classed by the font that draws them (Blink classes
            // them by the run's own font, which leaves fallback fonts' punctuation alone).
            let before = (!(range.byte_range.start == text_range.start && at_item_start && options.isolated_before))
                .then(|| text[..range.byte_range.start].chars().next_back())
                .flatten()
                .map(|ch| match before_font {
                    Some(other) if other != font => {
                        han_data(&mut scx.han_fonts, other, language.as_ref(), options).char_type(ch)
                    }
                    _ => data.char_type(ch),
                });
            let after = (!(range.byte_range.end == text_range.end && at_item_end && options.isolated_after))
                .then(|| text[range.byte_range.end..].chars().next())
                .flatten()
                .map(|ch| match after_font {
                    Some(other) if other != font => {
                        han_data(&mut scx.han_fonts, other, language.as_ref(), options).char_type(ch)
                    }
                    _ => data.char_type(ch),
                });
            han_kerning::RunTrim::new(options.spacing_trim, &data, run_text, before, after)
        })
        .flatten();
        let mut synth_features_buf: alloc::vec::Vec<harfrust::Feature>;
        let mut synth_options_buf;
        let mut y_shift = 0.0_f32;
        let (features, options) = if let Some(pos) = options.variant_position
            && !run_text.chars().any(|c| ('\u{E000}'..='\u{F8FF}').contains(&c))
        {
            let tag = harfrust::Tag::new(match pos {
                FontVariantPosition::Sub => b"subs",
                FontVariantPosition::Super => b"sups",
            });
            let enabled = features.iter().rfind(|f| f.tag == tag).is_some_and(|f| f.value != 0);
            if enabled {
                let font_ref = font_ref();
                let data = harfrust::ShaperData::new(&font_ref);
                let harf_shaper = data.shaper(&font_ref).instance(Some(instance)).build();
                if !supports_all_variant_positions(
                    &harf_shaper,
                    run_text,
                    pre,
                    post,
                    direction,
                    hb_script,
                    language.as_ref(),
                    features,
                    tag,
                    options.point_size,
                ) {
                    synth_features_buf = features.to_vec();
                    synth_features_buf.push(harfrust::Feature::new(tag, 0, ..));
                    y_shift = match pos {
                        FontVariantPosition::Sub => options.font_size * 0.2,
                        FontVariantPosition::Super => -options.font_size * 0.35,
                    };
                    synth_options_buf = ShapeOptions {
                        font_size: options.font_size * 0.6,
                        point_size: options.point_size * 0.6,
                        language: options.language.clone(),
                        features: options.features,
                        variations: options.variations,
                        face_size_adjust: options.face_size_adjust,
                        font_size_adjust: None,
                        variant_position: None,
                        auto_opsz: false,
                        language_override: options.language_override,
                        spacing_trim: options.spacing_trim,
                        isolated_before: options.isolated_before,
                        isolated_after: options.isolated_after,
                        vertical_upright: options.vertical_upright,
                        preserved_breaks: options.preserved_breaks,
                    };
                    (&synth_features_buf[..], &synth_options_buf)
                } else {
                    (features, options)
                }
            } else {
                (features, options)
            }
        } else {
            (features, options)
        };

        let mut run_features;
        let mut plan_features;
        let (mut run_features_slice, mut plan_features_slice) = match &trim {
            Some(trim) if trim.trimmed().next().is_some() => {
                let halt = harfrust::Tag::new(b"halt");
                run_features = features.to_vec();
                plan_features = features.to_vec();
                // The fields directly: `Feature::new` stores an exclusive end minus one, which
                // `set_masks` then reads as exclusive (`i..i + 1` would select nothing).
                run_features.extend(trim.trimmed().map(|i| harfrust::Feature {
                    tag: halt,
                    value: 1,
                    start: i as u32,
                    end: i as u32 + 1,
                }));
                plan_features.push(harfrust::Feature { tag: halt, value: 1, start: 0, end: 1 });
                (&run_features[..], &plan_features[..])
            }
            _ => (features, features),
        };
        let mut vkrn_run_features;
        let mut vkrn_plan_features;
        if options.vertical_upright && !segment.bidi_level.is_rtl() {
            let kern = harfrust::Tag::new(b"kern");
            let vkrn = harfrust::Tag::new(b"vkrn");
            let has_vkrn = run_features_slice.iter().any(|f| f.tag == vkrn);
            let kern_val = run_features_slice.iter().rev().find(|f| f.tag == kern).map(|f| f.value);
            vkrn_run_features = run_features_slice.to_vec();
            vkrn_plan_features = plan_features_slice.to_vec();
            if !has_vkrn {
                let vkrn_feat = harfrust::Feature::new(vkrn, kern_val.unwrap_or(1), ..);
                vkrn_run_features.push(vkrn_feat);
                vkrn_plan_features.push(vkrn_feat);
            }
            let kern_off = harfrust::Feature::new(kern, 0, ..);
            vkrn_run_features.push(kern_off);
            vkrn_plan_features.push(kern_off);
            run_features_slice = &vkrn_run_features[..];
            plan_features_slice = &vkrn_plan_features[..];
        }
        let (run_features, plan_features) = (run_features_slice, plan_features_slice);

        // pyro: an upright item in a font with vertical metrics, shaped top to bottom too.
        let vertical = (options.vertical_upright && !segment.bidi_level.is_rtl())
            .then(|| {
                use skrifa::raw::TableProvider as _;
                let font_ref = font_ref();
                font_ref.vmtx().ok()?;
                let data = harfrust::ShaperData::new(&font_ref);
                let shaper = data.shaper(&font_ref).instance(Some(instance)).build();
                vertical_positions(&shaper, run_text, pre, post, hb_script, language.as_ref(), run_features, options.point_size)
            })
            .flatten();

        let glyph_key = cache::GlyphKey {
            font_blob_id: font.font.data.id(),
            font_index: font.font.index,
            synthesis: &font.synthesis,
            variations: options.variations,
            features: run_features,
            direction,
            script: hb_script,
            language: language.as_ref(),
            font_size: options.font_size,
            point_size: options.point_size,
            text: run_text,
            pre_context: context_before(pre),
            post_context: context_after(post),
        };
        let cached = with_glyph_cache!(scx, |cache: &mut cache::GlyphCache| {
            let (glyphs, metrics) = cache.get(&glyph_key)?;
            shaped_text.push_run(
                text,
                range.clone(),
                segment,
                options,
                char_info,
                char_style_indices,
                font,
                glyphs,
                instance.coords(),
                Some(metrics),
                trim.as_ref(),
                vertical.as_deref(),
                y_shift,
            );
            Some(())
        });
        if cached.is_some() {
            return;
        }
        let font_ref = font_ref();
        let harf_shaper = shaper_data
            .shaper(&font_ref)
            .instance(Some(instance))
            .build();
        let shaper_plan = scx.shape_plan_cache.entry(
            cache::ShapePlanKey::new(
                font.font.data.id(),
                font.font.index,
                &font.synthesis,
                direction,
                hb_script,
                language.clone(),
                plan_features,
                Some(options.variations),
            ),
            || {
                harfrust::ShapePlan::new(
                    &harf_shaper,
                    direction,
                    Some(hb_script),
                    language.as_ref(),
                    plan_features,
                )
            },
        );

        // Prepare harfrust buffer
        let mut buffer = mem::take(&mut scx.unicode_buffer).unwrap();
        buffer.clear();
        buffer.set_cluster_level(harfrust::BufferClusterLevel::MonotoneCharacters);

        buffer.reserve(run_text.len());
        #[expect(clippy::cast_possible_truncation, reason = "Deferred")]
        for (i, ch) in run_text.chars().enumerate() {
            if ch == '\u{ad}' && i != 0 && segment.bidi_level.is_rtl()
                && font_ref.table_data(skrifa::Tag::new(b"morx")).is_some() {
                continue;
            }
            // Ensure that each cluster's index matches the index into `infos`. This is required
            // for efficient cluster lookup within `data.rs`.
            //
            // In other words, instead of using `buffer.push_str`, which iterates `run_text`
            // with `char_indices`, push each char individually via `.chars` with a cluster index
            // that matches its `infos` counterpart. This allows us to lookup `infos` via cluster
            // index in `data.rs`.
            // pyro: a tab is shaped as a space, as in browsers: it draws nothing, and its advance
            // is the line breaker's to set (the tab stop it reaches).
            // pyro: a control character other than a tab or a line break is visible, as in
            // browsers (CSS Text 3 § 4.1.1): it is shaped as a code point no font maps, so it
            // draws the font's missing-glyph box even where the font maps it to an empty glyph
            // (TrueType fonts map U+0008 and U+001D to `.null`).
            // pyro: a no-break space is shaped as a space, as Blink normalizes it before shaping:
            // it kerns as the space does (macOS Times kerns space-T, not no-break-space-T).
            let ch = match ch {
                // pyro: and so are the line and paragraph separators, which CSS displays as a
                // space (WPT css-fonts `separators`): in the space's font, not a fallback's.
                '\t' | '\r' | '\u{a0}' | '\u{2028}' | '\u{2029}' => ' ',
                '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{7f}'..='\u{84}' | '\u{86}'..='\u{9f}' => '\u{FFFF}',
                ch => ch,
            };
            buffer.add(ch, i as u32);
        }

        buffer.set_pre_context(pre);
        buffer.set_post_context(post);
        buffer.set_direction(direction);
        buffer.set_script(hb_script);

        if let Some(lang) = &language {
            buffer.set_language(lang.clone());
        }

        let glyph_buffer = harf_shaper.shape(
            buffer,
            HarfShapeOptions::new()
                .plan(Some(shaper_plan))
                .features(run_features)
                .point_size(Some(options.point_size)),
        );

        let metrics = shaped_text.push_run(
            text,
            range,
            segment,
            options,
            char_info,
            char_style_indices,
            font,
            &glyph_buffer,
            harf_shaper.coords(),
            None,
            trim.as_ref(),
            vertical.as_deref(),
            y_shift,
        );

        // The glyphs stay in the cache; the next run gets a new buffer.
        with_glyph_cache!(scx, |cache: &mut cache::GlyphCache| cache.insert(
            &glyph_key,
            glyph_buffer,
            metrics
        ));
        scx.unicode_buffer = Some(harfrust::UnicodeBuffer::new());
    };

    // This is the run being accumulated, i.e., consecutive graphemes for which `select_font`
    // returns the same font.
    let mut run: Option<(FontInstance, TextRange)> = None;
    // pyro: the font of the run shaped before it in the segment.
    let mut before_font: Option<FontInstance> = None;

    // The segment's characters with their analysis data and style indices.
    let mut chars = segment_text
        .chars()
        .zip(segment_char_info)
        .zip(segment_char_style_indices)
        .map(|((ch, &info), &style_index)| (ch, info, style_index));

    // The lengths of the segment's graphemes in characters.
    let grapheme_lengths = segment_char_info
        .chunk_by(|_, info| !info.is_grapheme_start())
        .map(<[_]>::len);

    // The end of the previous grapheme.
    let mut byte_end = text_range.start;
    let mut char_end = char_range.start;
    // pyro: per font of the segment, whether it shapes word by word (`shapes_word_by_word`).
    scx.word_fonts.clear();
    let mut word_fonts = &mut scx.word_fonts;

    // pyro: a grapheme of joiners alone (U+200D, U+200C: at the start of the text, after a space)
    // and its font, held to be shaped with the grapheme after it: a joiner is no glyph of its own
    // but tells the letter after it how to join, which a font shaping with `morx` (macOS's Geeza
    // Pro) reads only from its own buffer, not the context (WPT css-text `word-break-break-all-004`).
    // A soft hyphen too (a grapheme of its own, in a word): in the run of the letters around it
    // when they share a font, so it does not cut the word's shaping in two (WPT css-text
    // `hyphenate-character-005`).
    let mut pending_joiner: Option<(FontInstance, TextRange)> = None;

    for grapheme_length in grapheme_lengths {
        let (byte_start, char_start) = (byte_end, char_end);
        char_cluster.fill(chars.by_ref().take(grapheme_length), &mut byte_end);
        char_end += grapheme_length;
        let mut grapheme = TextRange {
            byte_range: byte_start..byte_end,
            char_range: char_start..char_end,
        };

        let font = select_font
            .select_font(segment, options, char_cluster)
            .ok_or(())?;

        if text[grapheme.byte_range.clone()].chars().all(|c| matches!(c, '\u{ad}' | '\u{200c}' | '\u{200d}')) {
            if let Some((held_font, held)) = pending_joiner.take() {
                grapheme.byte_range.start = held.byte_range.start;
                grapheme.char_range.start = held.char_range.start;
                pending_joiner = Some((held_font, grapheme));
            } else {
                pending_joiner = Some((font.into(), grapheme));
            }
            continue;
        }
        if let Some((held_font, held)) = pending_joiner.take() {
            if text[grapheme.byte_range.clone()].chars().next().is_some_and(char::is_whitespace) {
                match &mut run {
                    Some((_, run_range)) => {
                        run_range.byte_range.end = held.byte_range.end;
                        run_range.char_range.end = held.char_range.end;
                    }
                    None => run = Some((held_font, held)),
                }
            } else {
                grapheme.byte_range.start = held.byte_range.start;
                grapheme.char_range.start = held.char_range.start;
            }
        }

        // pyro: Blink shapes word by word (a space or no-break space alone, each word between
        // them alone) when the font's OpenType lookups never involve the space glyph, so a font
        // with only legacy `kern`/`morx` tables (Times, among the macOS fonts) never kerns
        // across a space. Such a run is broken at every space boundary.
        let is_space = |range: &TextRange| matches!(&text[range.byte_range.clone()], " " | "\u{a0}");
        let word_break = run.as_ref().is_some_and(|(run_font, run_range)| {
            run_font.as_ref() == font
                && {
                    let last = text[run_range.byte_range.clone()].chars().next_back();
                    matches!(last, Some(' ' | '\u{a0}')) || is_space(&grapheme)
                }
                && shapes_word_by_word(&mut word_fonts, run_font)
        });

        if let Some((run_font, run_range)) = &mut run
            && run_font.as_ref() == font
            && !word_break
        {
            run_range.byte_range.end = byte_end;
            run_range.char_range.end = char_end;
        } else {
            if let Some((run_font, run_range)) = run.take() {
                // The font changed: shape the previous run.
                let after_font: FontInstance = font.into();
                shape_run(&run_font, run_range, before_font.as_ref(), Some(&after_font));
                before_font = Some(run_font);
            }
            run = Some((font.into(), grapheme));
        }
    }
    // Joiners at the end of the segment go with the run before them.
    if let Some((held_font, held)) = pending_joiner.take() {
        match &mut run {
            Some((_, run_range)) => {
                run_range.byte_range.end = held.byte_range.end;
                run_range.char_range.end = held.char_range.end;
            }
            None => run = Some((held_font, held)),
        }
    }
    if let Some((run_font, run_range)) = run {
        shape_run(&run_font, run_range, before_font.as_ref(), None);
    }

    Ok(())
}

/// pyro: whether Blink shapes text in `font` word by word (`Font::CanShapeWordByWord`): its
/// OpenType lookups never take the space glyph. Only fonts without `GSUB` and `GPOS` are
/// recognized (their lookups take nothing); `fonts` keeps the answers of the segment.
fn shapes_word_by_word(fonts: &mut Vec<(u64, u32, bool)>, font: &FontInstance) -> bool {
    let (id, index) = (font.font.data.id(), font.font.index);
    if let Some(&(.., known)) = fonts.iter().find(|(i, x, _)| *i == id && *x == index) {
        return known;
    }
    let answer = harfrust::FontRef::from_index(font.font.data.as_ref(), index).is_ok_and(|font_ref| {
        use skrifa::raw::TopLevelTable as _;
        font_ref.table_data(skrifa::raw::tables::gsub::Gsub::TAG).is_none()
            && font_ref.table_data(skrifa::raw::tables::gpos::Gpos::TAG).is_none()
            // A legacy `kern` table kerns across spaces in Chrome 147 (macOS Times and Helvetica:
            // lines measure as v0.0.41's), so those fonts keep shaping whole runs.
            && font_ref.table_data(skrifa::raw::types::Tag::new(b"kern")).is_none()
    });
    fonts.push((id, index, answer));
    answer
}

/// pyro: the trimming data of `font` in `language` (`han_font_data`), from `fonts` or probed
/// and kept there.
fn han_data<'a>(
    fonts: &'a mut Vec<(u64, u32, Option<harfrust::Language>, han_kerning::FontData)>,
    font: &FontInstance,
    language: Option<&harfrust::Language>,
    options: &ShapeOptions<'_>,
) -> &'a han_kerning::FontData {
    let found = fonts.iter().position(|(id, index, lang, _)| {
        *id == font.font.data.id() && *index == font.font.index && lang.as_ref() == language
    });
    let index = found.unwrap_or_else(|| {
        let data = match harfrust::FontRef::from_index(font.font.data.as_ref(), font.font.index) {
            Ok(font_ref) => {
                let instance = harfrust::ShaperInstance::from_variations(
                    &font_ref,
                    variations_iter(&font.synthesis, options.variations),
                );
                han_font_data(&font_ref, &instance, language, options.point_size)
            }
            Err(_) => han_kerning::FontData::NONE,
        };
        if fonts.len() >= 32 {
            fonts.clear();
        }
        fonts.push((font.font.data.id(), font.font.index, language.cloned(), data));
        fonts.len() - 1
    });
    &fonts[index].3
}

/// pyro: what fullwidth punctuation trimming needs to know about `font` in `language`: whether
/// it has `halt`, and what `halt` does to the punctuation whose kind depends on the glyph, each
/// shaped alone in Han script (for which CJK fonts' `locl` picks the language's form).
fn han_font_data(
    font: &harfrust::FontRef<'_>,
    instance: &harfrust::ShaperInstance,
    language: Option<&harfrust::Language>,
    point_size: f32,
) -> han_kerning::FontData {
    use skrifa::raw::TableProvider as _;
    let halt = skrifa::raw::types::Tag::new(b"halt");
    let has_halt = font
        .gpos()
        .ok()
        .and_then(|gpos| gpos.feature_list().ok())
        .is_some_and(|list| list.feature_records().iter().any(|record| record.feature_tag() == halt));
    let data = harfrust::ShaperData::new(font);
    let shaper = data.shaper(font).instance(Some(instance)).build();
    // Blink shapes them in the locale's script for Han, whatever the run's script.
    let script = harfrust::script::HAN;
    let mut buffer = Some(harfrust::UnicodeBuffer::new());
    han_kerning::FontData::new(has_halt, |ch, with_halt| {
        let mut unicode = buffer.take().unwrap_or_default();
        unicode.clear();
        unicode.add(ch, 0);
        unicode.set_direction(harfrust::Direction::LeftToRight);
        unicode.set_script(script);
        if let Some(language) = language {
            unicode.set_language(language.clone());
        }
        let features = [harfrust::Feature::new(harfrust::Tag::new(b"halt"), u32::from(with_halt), ..)];
        let glyphs = shaper.shape(
            unicode,
            HarfShapeOptions::new().features(if with_halt { &features } else { &[] }).point_size(Some(point_size)),
        );
        let found = match (glyphs.glyph_infos(), glyphs.glyph_positions()) {
            ([info], [position]) if info.glyph_id != 0 => {
                Some((position.x_advance as f32, position.x_offset as f32))
            }
            _ => None,
        };
        buffer = Some(glyphs.clear());
        found
    })
}

/// pyro: the positions of `run_text`'s glyphs shaped top to bottom: each advance the vertical
/// one, each offset along the line the one the positioning features give it (the difference to
/// shaping without them, which leaves the glyph's vertical origin). `features` take their
/// vertical counterparts (`halt` `vhal`, `chws` `vchw`, `palt` `vpal`, `kern` `vkrn`), so the
/// metrics and the features that change advances combine (CSS Text 4 `text-spacing-trim` in
/// vertical lines).
#[allow(clippy::too_many_arguments)]
fn supports_all_variant_positions(
    shaper: &harfrust::Shaper<'_>,
    run_text: &str,
    pre: &str,
    post: &str,
    direction: harfrust::Direction,
    script: harfrust::Script,
    language: Option<&harfrust::Language>,
    features: &[harfrust::Feature],
    tag: harfrust::Tag,
    point_size: f32,
) -> bool {
    let mut without = features.to_vec();
    without.push(harfrust::Feature::new(tag, 0, ..));
    let shape = |feats: &[harfrust::Feature]| {
        let mut buffer = harfrust::UnicodeBuffer::new();
        buffer.reserve(run_text.len());
        for (i, ch) in run_text.chars().enumerate() {
            buffer.add(ch, i as u32);
        }
        buffer.set_pre_context(pre);
        buffer.set_post_context(post);
        buffer.set_direction(direction);
        buffer.set_script(script);
        if let Some(lang) = language {
            buffer.set_language(lang.clone());
        }
        shaper.shape(
            buffer,
            HarfShapeOptions::new()
                .features(feats)
                .point_size(Some(point_size)),
        )
    };
    let with_buf = shape(features);
    let without_buf = shape(&without);
    let with_infos = with_buf.glyph_infos();
    let without_infos = without_buf.glyph_infos();
    if with_infos.len() != without_infos.len() {
        return true;
    }
    !with_infos
        .iter()
        .zip(without_infos.iter())
        .any(|(a, b)| a.glyph_id == b.glyph_id)
}

fn vertical_positions(
    shaper: &harfrust::Shaper<'_>,
    run_text: &str,
    pre: &str,
    post: &str,
    script: harfrust::Script,
    language: Option<&harfrust::Language>,
    features: &[harfrust::Feature],
    point_size: f32,
) -> Option<Vec<harfrust::GlyphPosition>> {
    use alloc::vec::Vec;
    const POSITIONING: [&[u8; 4]; 4] = [b"vhal", b"vchw", b"vpal", b"vkrn"];
    let vertical_tag = |tag: harfrust::Tag| match &tag.to_be_bytes() {
        b"halt" => harfrust::Tag::new(b"vhal"),
        b"chws" => harfrust::Tag::new(b"vchw"),
        b"palt" => harfrust::Tag::new(b"vpal"),
        b"kern" => harfrust::Tag::new(b"vkrn"),
        _ => tag,
    };
    let with: Vec<harfrust::Feature> =
        features.iter().map(|f| harfrust::Feature { tag: vertical_tag(f.tag), ..*f }).collect();
    let mut without = with.clone();
    without.retain(|f| !POSITIONING.iter().any(|t| f.tag == harfrust::Tag::new(t)));
    without.extend(POSITIONING.iter().map(|t| harfrust::Feature::new(harfrust::Tag::new(t), 0, ..)));
    let shape = |features: &[harfrust::Feature]| {
        let mut buffer = harfrust::UnicodeBuffer::new();
        buffer.set_cluster_level(harfrust::BufferClusterLevel::MonotoneCharacters);
        #[expect(clippy::cast_possible_truncation, reason = "Deferred")]
        for (i, ch) in run_text.chars().enumerate() {
            let ch = match ch {
                '\t' | '\r' | '\u{a0}' | '\u{2028}' | '\u{2029}' => ' ',
                ch => ch,
            };
            buffer.add(ch, i as u32);
        }
        buffer.set_pre_context(pre);
        buffer.set_post_context(post);
        buffer.set_direction(harfrust::Direction::TopToBottom);
        buffer.set_script(script);
        if let Some(language) = language {
            buffer.set_language(language.clone());
        }
        shaper.shape(buffer, HarfShapeOptions::new().features(features).point_size(Some(point_size)))
    };
    let (with, without) = (shape(&with), shape(&without));
    let (positions, base) = (with.glyph_positions(), without.glyph_positions());
    if positions.len() != base.len() {
        return None;
    }
    Some(
        positions
            .iter()
            .zip(base)
            .map(|(p, b)| {
                let mut out = *p;
                out.x_advance = -p.y_advance;
                out.y_advance = 0;
                out.x_offset = -(p.y_offset - b.y_offset);
                out.y_offset = 0;
                out
            })
            .collect(),
    )
}

/// Up to harfrust's context length (5 characters) of `text`'s end.
fn context_before(text: &str) -> &str {
    let start = text.char_indices().rev().nth(4).map_or(0, |(i, _)| i);
    &text[start..]
}

/// Up to harfrust's context length (5 characters) of `text`'s start.
fn context_after(text: &str) -> &str {
    let end = text.char_indices().nth(5).map_or(text.len(), |(i, _)| i);
    &text[..end]
}

#[inline]
fn variations_iter<'a>(
    synthesis: &'a fontique::Synthesis,
    item: &'a [FontVariation],
) -> impl Iterator<Item = harfrust::Variation> + 'a {
    synthesis
        .variation_settings()
        .iter()
        .map(|(tag, value)| harfrust::Variation {
            tag: *tag,
            value: *value,
        })
        .chain(item.iter().map(|variation| harfrust::Variation {
            tag: harfrust::Tag::new(&variation.tag.to_bytes()),
            value: variation.value,
        }))
}

pub(crate) fn script_to_harfrust(script: fontique::Script) -> harfrust::Script {
    harfrust::Script::from_iso15924_tag(harfrust::Tag::new(&script.to_bytes()))
        .unwrap_or(harfrust::script::UNKNOWN)
}

/// Implements font selection for shaping.
pub trait FontSelector {
    /// Called when a new segment starts.
    ///
    /// This can be useful to inspect, e.g., the segment's script.
    fn begin_segment(&mut self, segment: &Segment, options: &ShapeOptions<'_>) {
        let _ = (segment, options);
    }

    /// Called once per character cluster within the current segment.
    ///
    /// A character cluster will usually be a grapheme, though if text direction or script changes
    /// mid-grapheme, it will be split over segments.
    ///
    /// Shaping is aborted if this returns `None`; [`ShapedText`] then contains a partial result.
    fn select_font(
        &mut self,
        segment: &Segment,
        options: &ShapeOptions<'_>,
        cluster: &mut CharCluster,
    ) -> Option<FontInstanceRef<'_>>;
}
