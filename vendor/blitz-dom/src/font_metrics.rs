use std::sync::{Arc, Mutex};

use crate::stylo_to_parley;
use app_units::Au;
use parley::{FontContext, FontVariation};
use skrifa::MetadataProvider as _;
use skrifa::charmap::Charmap;
use style::properties::style_structs::Font as FontStyles;
use style::{
    device::servo::FontMetricsProvider,
    font_metrics::FontMetrics,
    values::computed::{CSSPixelLength, font::QueryFontMetricsFlags},
};

/// Query fontique for the fonts matching `font_styles` (family list and attributes).
fn query_for_font_styles<'a>(
    font_ctx: &'a mut FontContext,
    font_styles: &'a FontStyles,
) -> parley::fontique::Query<'a> {
    use parley::fontique::Attributes;

    let families = &font_styles.font_family.families;
    let tree_scope = font_styles.font_family.tree_scope;
    let fallback = stylo_to_parley::fallback_font_family(families);
    let scoped_names: Vec<String> = if tree_scope != 0 {
        families
            .iter()
            .filter(|family| !stylo_to_parley::is_hidden_family(family))
            .filter_map(|family| match family {
                style::values::computed::font::SingleFontFamily::FamilyName(name) => {
                    Some(stylo_to_parley::scoped_family_name(tree_scope, name.name.as_str()))
                }
                _ => None,
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut query_families: Vec<parley::fontique::QueryFamily<'_>> =
        Vec::with_capacity(scoped_names.len() + families.list.len() + 1);
    let mut scoped_idx = 0;
    for family in families.iter() {
        if stylo_to_parley::is_hidden_family(family) {
            continue;
        }
        if tree_scope != 0
            && matches!(family, style::values::computed::font::SingleFontFamily::FamilyName(_))
        {
            query_families.push(parley::fontique::QueryFamily::Named(&scoped_names[scoped_idx]));
            scoped_idx += 1;
        }
        query_families.push(stylo_to_parley::query_font_family(family));
    }
    if let Some(fb) = fallback {
        query_families.push(parley::fontique::QueryFamily::Generic(fb));
    }
    let mut query = font_ctx.collection.query(&mut font_ctx.source_cache);
    query.set_families(query_families);
    query.set_attributes(Attributes {
        width: stylo_to_parley::font_width(font_styles.font_width),
        weight: stylo_to_parley::font_weight(font_styles.font_weight),
        style: stylo_to_parley::font_style(font_styles.font_style),
    });
    query
}

#[derive(Clone)]
pub(crate) struct BlitzFontMetricsProvider {
    pub(crate) font_ctx: Arc<Mutex<FontContext>>,
}

/// pyro: whether the first available font of `font_styles` has OpenType `GSUB` feature `tag`.
pub(crate) fn font_has_gsub_feature(
    font_ctx: &mut parley::FontContext,
    font_styles: &FontStyles,
    tag: skrifa::Tag,
) -> bool {
    use parley::fontique::{QueryFont, QueryStatus};
    use skrifa::raw::TableProvider as _;

    let mut query = query_for_font_styles(font_ctx, font_styles);
    let mut found = false;
    query.matches_with(|q_font: &QueryFont| {
        let Ok(font_ref) = skrifa::FontRef::from_index(q_font.blob.as_ref(), q_font.index) else {
            return QueryStatus::Continue;
        };
        found = font_ref
            .gsub()
            .ok()
            .and_then(|gsub| gsub.feature_list().ok())
            .is_some_and(|fl| fl.feature_records().iter().any(|r| r.feature_tag() == tag));
        QueryStatus::Stop
    });
    found
}

pub fn font_metrics_provider(font_ctx: Arc<Mutex<FontContext>>) -> Box<dyn FontMetricsProvider> {
    Box::new(BlitzFontMetricsProvider { font_ctx })
}

impl core::fmt::Debug for BlitzFontMetricsProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BlitzFontMetricsProvider")
    }
}

impl FontMetricsProvider for BlitzFontMetricsProvider {
    #[cfg(target_os = "macos")]
    fn system_font(&self, role: style::values::specified::font::SystemFont) -> style::device::servo::SystemFontMetrics {
        use objc2_core_text::{CTFont, CTFontSymbolicTraits, CTFontUIFontType};
        use style::device::servo::SystemFontMetrics;
        use style::values::{computed::font, specified::font::SystemFont};
        use std::sync::OnceLock;

        static ROLES: [OnceLock<Option<(f32, CTFontSymbolicTraits)>>; 6] = [const { OnceLock::new() }; 6];
        let ui_type = match role {
            SystemFont::Caption => CTFontUIFontType::WindowTitle,
            SystemFont::Icon => CTFontUIFontType::Label,
            SystemFont::Menu => CTFontUIFontType::MenuItem,
            SystemFont::MessageBox => CTFontUIFontType::Message,
            SystemFont::SmallCaption => CTFontUIFontType::UtilityWindowTitle,
            SystemFont::StatusBar => CTFontUIFontType::SystemDetail,
        };
        let platform = ROLES[role as usize].get_or_init(|| unsafe {
            let face = CTFont::new_ui_font_for_language(ui_type, 0.0, None)?;
            Some((face.size() as f32, face.symbolic_traits()))
        });
        let mut result = SystemFontMetrics::regular(self.base_size_for_generic(font::GenericFontFamily::SystemUi));
        if let Some((size, traits)) = platform {
            result.font_size = CSSPixelLength::new(*size);
            if traits.contains(CTFontSymbolicTraits::TraitBold) { result.font_weight = font::FontWeight::BOLD; }
            if traits.contains(CTFontSymbolicTraits::TraitItalic) { result.font_style = font::FontStyle::ITALIC; }
            if traits.contains(CTFontSymbolicTraits::TraitExpanded) { result.font_width = font::FontWidth::EXPANDED; }
            if traits.contains(CTFontSymbolicTraits::TraitCondensed) { result.font_width = font::FontWidth::CONDENSED; }
        }
        result
    }

    fn query_font_metrics(
        &self,
        vertical: bool,
        font_styles: &FontStyles,
        font_size: CSSPixelLength,
        _flags: QueryFontMetricsFlags,
    ) -> FontMetrics {
        // The first available font: the first of the list that has U+0020.
        let metrics = self.metrics_for_axis(font_styles, font_size, ' ', vertical);
        // pyro: under `font-size-adjust` the font is used at the adjusted size: `ex`, `ch`, `ic`
        // and `cap` measure it there (`em` stays the computed size).
        if font_styles.font_size_adjust == style::values::computed::font::FontSizeAdjust::None {
            return metrics;
        }
        let scale = self.font_size_adjust_scale(font_styles, font_size);
        if scale == 1.0 {
            return metrics;
        }
        let scaled = |length: CSSPixelLength| CSSPixelLength::new(length.px() * scale);
        FontMetrics {
            ascent: scaled(metrics.ascent),
            x_height: metrics.x_height.map(scaled),
            cap_height: metrics.cap_height.map(scaled),
            zero_advance_measure: metrics.zero_advance_measure.map(scaled),
            ic_width: metrics.ic_width.map(scaled),
            ..metrics
        }
    }

    fn base_size_for_generic(
        &self,
        generic: style::values::computed::font::GenericFontFamily,
    ) -> style::values::computed::Length {
        let size = match generic {
            style::values::computed::font::GenericFontFamily::Monospace => 13.0,
            _ => 16.0,
        };
        style::values::computed::Length::from(Au::from_f32_px(size))
    }

    /// pyro: `line-height: normal` as layout uses it (`layout::first_letter`): the first
    /// available font's ascent and descent in whole pixels, as Blink's, and its line gap.
    fn normal_line_height(&self, font_styles: &FontStyles, size: CSSPixelLength) -> Option<CSSPixelLength> {
        let (ascent, descent, gap, adjusted) = self.line_extents_for(font_styles, size.px(), ' ')?;
        let height = ascent.round() + descent.round();
        // (Chromium's taller ascent for Times, Helvetica and Courier, as parley's line boxes have
        // it: `parley_engine::shape::chromium_ascent_adjustment`.)
        let adjustment = if adjusted { (height * 0.15 + 0.5).floor() } else { 0.0 };
        Some(CSSPixelLength::new(height + adjustment + gap.max(0.0).round()))
    }
}

impl BlitzFontMetricsProvider {
    /// pyro: the ascent, descent (below the baseline, positive), line gap and cap height (CSS
    /// px, `font_size` big) of the first font of `font_styles`' list that draws `text_char` (in
    /// its `unicode-range` and character map), as parley measures them.
    pub(crate) fn extents_for(
        &self,
        font_styles: &FontStyles,
        font_size: f32,
        text_char: char,
    ) -> Option<(f32, f32, f32, f32)> {
        self.extents_and_family_for(font_styles, font_size, text_char, false).map(|(extents, _)| extents)
    }

    /// pyro: the ascent, descent and line gap of [`Self::extents_for`]'s font, and whether its
    /// family is Times, Helvetica or Courier (which Chromium gives a taller ascent).
    fn line_extents_for(&self, font_styles: &FontStyles, font_size: f32, text_char: char) -> Option<(f32, f32, f32, bool)> {
        self.extents_and_family_for(font_styles, font_size, text_char, true)
            .map(|((ascent, descent, gap, _), adjusted)| (ascent, descent, gap, adjusted))
    }

    fn extents_and_family_for(
        &self,
        font_styles: &FontStyles,
        font_size: f32,
        text_char: char,
        face_overrides: bool,
    ) -> Option<((f32, f32, f32, f32), bool)> {
        use parley::fontique::{QueryFont, QueryStatus};
        use skrifa::instance::{LocationRef, Size};
        use skrifa::metrics::Metrics;

        let mut font_ctx = self.font_ctx.lock().unwrap();
        let font_ctx = &mut *font_ctx;
        let mut query = query_for_font_styles(font_ctx, font_styles);
        let variations = stylo_to_parley::font_variations(font_styles, font_size);
        let mut found = None;
        query.matches_with(|q_font: &QueryFont| {
            if !q_font.unicode_range.contains(text_char.into()) {
                return QueryStatus::Continue;
            }
            let Ok(font_ref) = skrifa::FontRef::from_index(q_font.blob.as_ref(), q_font.index) else {
                return QueryStatus::Continue;
            };
            if font_ref.charmap().map(text_char).is_none() {
                return QueryStatus::Continue;
            }
            found = Some(q_font.clone());
            QueryStatus::Stop
        });
        let font = found?;
        let font_ref = skrifa::FontRef::from_index(font.blob.as_ref(), font.index).ok()?;
        let location = font_ref.axes().location(
            variations
                .iter()
                .map(|v| (skrifa::Tag::from_be_bytes(v.tag.to_bytes()), v.value)),
        );
        // pyro: at the size the face is used at (`size-adjust`, not where `font-size-adjust` sets
        // the size) and with the ascent, descent and line gap its `@font-face` rule overrides
        // (CSS Fonts 5 § 4.6-4.8), as layout's line boxes have them: `lh` and `normal` agree
        // with the laid-out line (WPT css-conditional container-queries `style-range-dynamic`).
        let size_adjust = face_overrides && font_styles.font_size_adjust == style::values::computed::font::FontSizeAdjust::None;
        let font_size = if size_adjust { font_size * font.synthesis.size_adjust() } else { font_size };
        let face = &if face_overrides { *font.synthesis.face_metrics() } else { Default::default() };
        let metrics = Metrics::new(&font_ref, Size::new(font_size), LocationRef::from(&location));
        let ascent = face.ascent.map_or(metrics.ascent, |a| a * font_size);
        let descent = face.descent.map_or(-metrics.descent, |d| d * font_size);
        let leading = face.line_gap.map_or(metrics.leading, |g| g * font_size);
        let cap_height = metrics.cap_height.unwrap_or(ascent);
        let adjusted = font_ref
            .localized_strings(skrifa::string::StringId::FAMILY_NAME)
            .english_or_first()
            .is_some_and(|family| ["Times", "Helvetica", "Courier"].iter().any(|name| family.chars().eq(name.chars())));
        Some(((ascent, descent, leading, cap_height), adjusted))
    }

    /// pyro: the math parameters (MathML Core § 3.1.3) of the first available font of
    /// `font_styles` (the first of its list that has U+0020, as `query_font_metrics`) at
    /// `font_size`: its OpenType MATH constants, when it has a MATH table, and its x-height.
    pub(crate) fn math_parameters_for(&self, font_styles: &FontStyles, font_size: f32) -> crate::layout::math::MathFontParameters {
        use crate::layout::math::{MathFontParameters, read_math_constants, scale_math_constants};
        use parley::fontique::{QueryFont, QueryStatus};
        use skrifa::instance::{LocationRef, Size};
        use skrifa::metrics::Metrics;

        let mut font_ctx = self.font_ctx.lock().unwrap();
        let font_ctx = &mut *font_ctx;
        let mut query = query_for_font_styles(font_ctx, font_styles);
        let variations = stylo_to_parley::font_variations(font_styles, font_size);
        let mut found = None;
        query.matches_with(|q_font: &QueryFont| {
            if !q_font.unicode_range.contains(' '.into()) {
                return QueryStatus::Continue;
            }
            let Ok(font_ref) = skrifa::FontRef::from_index(q_font.blob.as_ref(), q_font.index) else {
                return QueryStatus::Continue;
            };
            if font_ref.charmap().map(' ').is_none() {
                return QueryStatus::Continue;
            }
            found = Some(q_font.clone());
            QueryStatus::Stop
        });
        let Some(font) = found else { return MathFontParameters::default() };
        let Ok(font_ref) = skrifa::FontRef::from_index(font.blob.as_ref(), font.index) else {
            return MathFontParameters::default();
        };
        let location = font_ref
            .axes()
            .location(variations.iter().map(|v| (skrifa::Tag::from_be_bytes(v.tag.to_bytes()), v.value)));
        let metrics = Metrics::new(&font_ref, Size::new(font_size), LocationRef::from(&location));
        let upem = f32::from(metrics.units_per_em);
        let constants = font_ref
            .table_data(skrifa::Tag::new(b"MATH"))
            .and_then(|data| read_math_constants(data.as_bytes()))
            .filter(|_| upem > 0.0)
            .map(|values| scale_math_constants(values, font_size, upem));
        MathFontParameters { constants, x_height: metrics.x_height.filter(|x| *x > 0.0) }
    }

    /// pyro: the metrics of the first font of `font_styles`' list that draws `text_char` (in its
    /// `unicode-range` and character map): `' '` is CSS's first available font, a letter the
    /// font a run of Latin text is drawn in (`font-size-adjust` scales by that one).
    /// pyro: `font-size-adjust` (CSS Fonts 5 §3.6): the factor of the font size that gives the
    /// font that draws `x` the named metric's ratio (`ex-height`, `cap-height`, `ch-width`,
    /// `ic-width`, `ic-height`); a font without the metric is taken to have the spec's fallback
    /// (0.5em for `ex` and `ch`, 1em for `ic`, the ascent for `cap`). 1 for none.
    pub(crate) fn font_size_adjust_scale(&self, font_styles: &FontStyles, font_size: CSSPixelLength) -> f32 {
        use style::values::computed::font::FontSizeAdjust;
        let size = font_size.px();
        if font_styles.font_size_adjust == FontSizeAdjust::None || !(size > 0.0) {
            return 1.0;
        }
        // The font that draws the text: the property keeps the metric of each font used (a
        // fallback one too); a run is taken to be drawn in the font that has `x`.
        let metrics = self.metrics_for(font_styles, font_size, 'x');
        let (wanted, metric) = match font_styles.font_size_adjust {
            FontSizeAdjust::None => return 1.0,
            FontSizeAdjust::ExHeight(v) => (v.0, metrics.x_height.map_or(size * 0.5, |m| m.px())),
            FontSizeAdjust::CapHeight(v) => (v.0, metrics.cap_height.unwrap_or(metrics.ascent).px()),
            FontSizeAdjust::ChWidth(v) => (v.0, metrics.zero_advance_measure.map_or(size * 0.5, |m| m.px())),
            FontSizeAdjust::IcWidth(v) | FontSizeAdjust::IcHeight(v) => (v.0, metrics.ic_width.map_or(size, |m| m.px())),
        };
        let ratio = metric / size;
        // (A ratio of 0 is left as it is.)
        if ratio > 0.0 && ratio.is_finite() && wanted.is_finite() { wanted / ratio } else { 1.0 }
    }

    pub(crate) fn metrics_for(
        &self,
        font_styles: &FontStyles,
        font_size: CSSPixelLength,
        text_char: char,
    ) -> FontMetrics {
        self.metrics_for_axis(font_styles, font_size, text_char, false)
    }

    /// pyro: [`Self::metrics_for`], with `ch` measured along the vertical axis when `vertical`
    /// (upright text in a vertical writing mode: the "0" glyph's vertical advance).
    pub(crate) fn metrics_for_axis(
        &self,
        font_styles: &FontStyles,
        font_size: CSSPixelLength,
        text_char: char,
        vertical: bool,
    ) -> FontMetrics {
        use parley::fontique::{Query, QueryFont, QueryStatus};
        use skrifa::instance::{LocationRef, Size};
        use skrifa::metrics::{GlyphMetrics, Metrics};

        // Lock font_ctx. Explicit reborrow required for borrow checker.
        let mut font_ctx = self.font_ctx.lock().unwrap();
        let font_ctx = &mut *font_ctx;

        // Query fontique for the font that matches the font styles
        let mut query = query_for_font_styles(font_ctx, font_styles);
        // let fb_script = crate::swash_convert::script_to_fontique(script);
        // let fb_language = locale.and_then(crate::swash_convert::locale_to_fontique);
        // query.set_fallbacks(fontique::FallbackKey::new(fb_script, fb_language.as_ref()));

        let variations = stylo_to_parley::font_variations(font_styles, font_size.px());
        // pyro: a face's `size-adjust` scales its metrics, but not where `font-size-adjust` sets
        // the size (the text is then drawn without it).
        let size_adjust = font_styles.font_size_adjust == style::values::computed::font::FontSizeAdjust::None;
        // let features = self.rcx.features(style.font_features).unwrap_or(&[]);

        // fn name_of(font_ref: &skrifa::FontRef) -> String {
        //     use skrifa::string::StringId;
        //     font_ref
        //         .localized_strings(StringId::POSTSCRIPT_NAME)
        //         .english_or_first()
        //         .unwrap()
        //         .chars()
        //         .collect()
        // }

        fn find_font_for(query: &mut Query, ch: char) -> Option<QueryFont> {
            let mut font = None;
            query.matches_with(|q_font: &QueryFont| {
                use skrifa::MetadataProvider;

                // A face is not used for code points outside its `unicode-range`.
                if !q_font.unicode_range.contains(ch.into()) {
                    return QueryStatus::Continue;
                }
                let Ok(font_ref) = skrifa::FontRef::from_index(q_font.blob.as_ref(), q_font.index)
                else {
                    return QueryStatus::Continue;
                };

                let charmap = font_ref.charmap();
                if charmap.map(ch).is_some() {
                    font = Some(q_font.clone());
                    QueryStatus::Stop
                } else {
                    QueryStatus::Continue
                }
            });
            font
        }

        /// Scales the advance the same way as Parley's shaped glyph advances (font units × size / upem)
        /// rather than with skrifa's FreeType-compatible fixed-point scale, so that `ch`/`ic`
        /// lengths exactly match the width of the corresponding laid-out text.
        fn advance_of(
            query: &mut Query,
            ch: char,
            font_size: f32,
            variations: &[FontVariation],
            size_adjust: bool,
        ) -> Option<f32> {
            let font = find_font_for(query, ch)?;
            // pyro: at the size the font is used at (`size-adjust`).
            let font_size = if size_adjust { font_size * font.synthesis.size_adjust() } else { font_size };
            let font_ref = skrifa::FontRef::from_index(font.blob.as_ref(), font.index).ok()?;
            let location = font_ref.axes().location(
                variations
                    .iter()
                    .map(|v| (skrifa::Tag::from_be_bytes(v.tag.to_bytes()), v.value)),
            );
            let location_ref = LocationRef::from(&location);
            let upem = Metrics::new(&font_ref, Size::unscaled(), location_ref).units_per_em;
            if upem == 0 {
                return None;
            }
            let glyph_metrics = GlyphMetrics::new(&font_ref, Size::unscaled(), location_ref);
            let char_map = Charmap::new(&font_ref);
            let glyph_id = char_map.map(ch)?;
            let advance = glyph_metrics.advance_width(glyph_id)?;
            Some(advance * (font_size / upem as f32))
        }

        fn metrics_of(
            query: &mut Query,
            ch: char,
            font_size: f32,
            variations: &[FontVariation],
            size_adjust: bool,
        ) -> Option<(f32, Option<f32>, Option<f32>)> {
            let font = find_font_for(query, ch)?;
            // pyro: at the size the font is used at (`size-adjust`), with the ascent its
            // `@font-face` rule may override.
            let font_size = if size_adjust { font_size * font.synthesis.size_adjust() } else { font_size };
            let font_ref = skrifa::FontRef::from_index(font.blob.as_ref(), font.index).ok()?;
            let location = font_ref.axes().location(
                variations
                    .iter()
                    .map(|v| (skrifa::Tag::from_be_bytes(v.tag.to_bytes()), v.value)),
            );
            let location_ref = LocationRef::from(&location);
            let metrics = Metrics::new(&font_ref, Size::new(font_size), location_ref);
            let ascent = font.synthesis.face_metrics().ascent.map_or(metrics.ascent, |a| a * font_size);
            Some((ascent, metrics.x_height, metrics.cap_height))
        }

        // pyro: `ch` is the "0" of the face that would render it by `unicode-range` (the first
        // whose range covers U+0030, WPT css-values `ch-unit-018`), 0.5em when that face has no
        // "0" glyph (CSS Values 4 § 6.1.1; `ch-unit-019`), not a fallback font's; in upright
        // vertical text its vertical advance (`vmtx`; `ch-unit-017`).
        let zero_advance = (|| {
            // (Whatever glyphs it has.)
            let mut first = None;
            query.matches_with(|q_font: &QueryFont| {
                if q_font.unicode_range.contains('0'.into()) {
                    first = Some(q_font.clone());
                    QueryStatus::Stop
                } else {
                    QueryStatus::Continue
                }
            });
            let font = first?;
            let font_ref = skrifa::FontRef::from_index(font.blob.as_ref(), font.index).ok()?;
            use skrifa::MetadataProvider;
            let glyph = font_ref.charmap().map('0')?;
            if vertical {
                use skrifa::raw::TableProvider;
                let metrics = Metrics::new(&font_ref, Size::unscaled(), LocationRef::default());
                let upem = metrics.units_per_em;
                let size = if size_adjust { font_size.px() * font.synthesis.size_adjust() } else { font_size.px() };
                if upem != 0 {
                    // (Without vertical metrics, the font's height: parley's `shape::upright`.)
                    let advance = match font_ref.vmtx() {
                        Ok(vmtx) => vmtx.advance(glyph).map(f32::from),
                        Err(_) => Some(metrics.ascent - metrics.descent),
                    };
                    if let Some(advance) = advance {
                        return Some(advance * size / f32::from(upem));
                    }
                }
            }
            let size = if size_adjust { font_size.px() * font.synthesis.size_adjust() } else { font_size.px() };
            let location = font_ref.axes().location(
                variations.iter().map(|v| (skrifa::Tag::from_be_bytes(v.tag.to_bytes()), v.value)),
            );
            let location_ref = LocationRef::from(&location);
            let upem = Metrics::new(&font_ref, Size::unscaled(), location_ref).units_per_em;
            if upem == 0 {
                return None;
            }
            let advance = GlyphMetrics::new(&font_ref, Size::unscaled(), location_ref).advance_width(glyph)?;
            Some(advance * (size / upem as f32))
        })();
        let ic_advance = advance_of(&mut query, '\u{6C34}', font_size.px(), &variations, size_adjust);
        let (ascent, x_height, cap_height) =
            metrics_of(&mut query, text_char, font_size.px(), &variations, size_adjust)
                .unwrap_or((0.0, None, None));

        let (script_percent_scale_down, script_script_percent_scale_down) = (|| {
            use crate::layout::math::{MathConstant, read_math_constants};
            let font = find_font_for(&mut query, text_char)?;
            let font_ref = skrifa::FontRef::from_index(font.blob.as_ref(), font.index).ok()?;
            let math_data = font_ref.table_data(skrifa::Tag::new(b"MATH"))?;
            let constants = read_math_constants(math_data.as_bytes())?;
            let s1 = constants[MathConstant::ScriptPercentScaleDown as usize];
            let s2 = constants[MathConstant::ScriptScriptPercentScaleDown as usize];
            Some((
                (s1 > 0).then(|| f32::from(s1) / 100.0),
                (s2 > 0).then(|| f32::from(s2) / 100.0),
            ))
        })()
        .unwrap_or((None, None));

        FontMetrics {
            ascent: CSSPixelLength::new(ascent),
            x_height: x_height.filter(|xh| *xh != 0.0).map(CSSPixelLength::new),
            cap_height: cap_height.map(CSSPixelLength::new),
            zero_advance_measure: zero_advance.map(CSSPixelLength::new),
            ic_width: ic_advance.map(CSSPixelLength::new),
            script_percent_scale_down,
            script_script_percent_scale_down,
        }
    }
}
