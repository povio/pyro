//! Canvas text: one line shaped with Parley on the process's system fonts
//! ([`crate::fonts`]), with the glyphs, the advance width, the primary
//! font's ascent and descent, and the ink bounds `measureText` reports.
//!
//! The font context is made per thread on its first use (a clone of the
//! process's), so a page that never draws or measures text pays nothing.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

#[derive(Default)]
struct FastHasher(u64);

impl Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517cc1b727220a95);
        }
        self.0 = h;
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(0x517cc1b727220a95);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517cc1b727220a95);
    }
}

type FastHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;

use kurbo::Rect;
use parley::fontique::{FontStyle, FontWeight};
use parley::{FontContext, FontData, FontFamily, Layout, LayoutContext, PositionedLayoutItem, StyleProperty};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::raw::TableProvider as _;
use skrifa::MetadataProvider;

/// The font a text is drawn with.
#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle<'a> {
    /// CSS `font-family` list.
    pub family: &'a str,
    /// px.
    pub size: f32,
    pub weight: f32,
    /// Font width ratio (`1.0` for `normal`, `0.5` for `ultra-condensed`, `2.0` for `ultra-expanded`).
    pub stretch: f32,
    pub italic: bool,
    pub letter_spacing: f32,
    pub word_spacing: f32,
    /// BCP 47 language the text is shaped for (OpenType `locl`, such as Turkish
    /// keeping `fi` apart), `None` when unknown.
    pub lang: Option<&'a str>,
    /// `font-variant-caps` keyword (canvas `fontVariantCaps`); the small and
    /// petite caps values are synthesized ([`small_caps`]).
    pub variant_caps: &'a str,
    /// Kerning applies (canvas `fontKerning` other than `none`).
    pub kerning: bool,
    /// The paragraph's base direction (canvas `direction`): `Some(true)` right-to-left,
    /// `Some(false)` left-to-right, `None` from the first strong character.
    pub rtl: Option<bool>,
}

/// Glyphs of one font, positioned relative to the text's origin (the
/// alphabetic baseline at the start of the line, y down).
#[derive(Clone, Debug)]
pub struct TextRun {
    pub font: FontData,
    pub size: f32,
    pub coords: Vec<i16>,
    pub glyphs: Vec<vello_cpu::Glyph>,
    /// Synthesized oblique angle (degrees).
    pub skew: Option<f32>,
}

#[derive(Clone, Debug, Default)]
pub struct TextLayout {
    pub runs: Vec<TextRun>,
    /// Advance width (px).
    pub width: f64,
    /// The primary font's ascent and descent (px, both positive below/above
    /// the baseline as CSS measures them).
    pub ascent: f64,
    pub descent: f64,
    /// Ink bounds relative to the origin (y down), `None` for no ink.
    pub ink: Option<Rect>,
    /// The primary font's baselines from its `BASE` table.
    pub baselines: Baselines,
    /// The grapheme clusters of the line in visual order; only [`layout_with_clusters`] makes them.
    pub clusters: Vec<ClusterBox>,
}

impl TextLayout {
    /// The layout of only the glyphs of the clusters `which` (indexes into [`TextLayout::clusters`]),
    /// each glyph where the whole line has it, for drawing a part of a line.
    pub fn of_clusters(&self, which: &[usize]) -> TextLayout {
        let mut picked: Vec<Vec<std::ops::Range<usize>>> = vec![Vec::new(); self.runs.len()];
        for cluster in which.iter().filter_map(|&i| self.clusters.get(i)) {
            if let Some(ranges) = picked.get_mut(cluster.run) {
                ranges.push(cluster.glyphs.clone());
            }
        }
        let mut out = TextLayout { ascent: self.ascent, descent: self.descent, ..TextLayout::default() };
        for (run, ranges) in self.runs.iter().zip(picked) {
            let glyphs: Vec<_> =
                ranges.into_iter().flat_map(|r| run.glyphs.get(r).into_iter().flatten().copied()).collect();
            if !glyphs.is_empty() {
                out.runs.push(TextRun { glyphs, ..run.clone() });
            }
        }
        out
    }
}

/// One grapheme cluster of a shaped line (canvas text clusters, selection rectangles, hit
/// testing).
#[derive(Clone, Debug)]
pub struct ClusterBox {
    /// Its text as UTF-16 offsets into the text given to [`layout_with_clusters`].
    pub start: usize,
    pub end: usize,
    /// Left edge and width on the line (px, from the line's start).
    pub x: f64,
    pub width: f64,
    pub rtl: bool,
    /// The glyph run (`TextLayout::runs`) it is in, and its glyphs in that run (none for a
    /// continuation of a ligature, whose glyphs belong to its first cluster).
    pub run: usize,
    pub glyphs: std::ops::Range<usize>,
    /// Ink bounds of its glyphs relative to the origin (y down), `None` without ink.
    pub ink: Option<Rect>,
}

/// Baselines a font's `BASE` table gives (its horizontal axis, the default
/// script's values), in px above the alphabetic baseline; `None` where the
/// table has none.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Baselines {
    pub hanging: Option<f64>,
    pub ideographic: Option<f64>,
}

struct Context {
    fonts: FontContext,
    layout: LayoutContext<()>,
    reusable_layout: Layout<()>,
}

const LAYOUT_CACHE_SETS: usize = 128;
const LAYOUT_CACHE_WAYS: usize = 4;
const LAYOUT_CACHE_MAX_BYTES: usize = 512;
const ASCII_FONT_CACHE_CAP: usize = 16;

#[derive(Clone, Copy)]
struct AsciiGlyphInfo {
    id: u32,
    advance_per_em: f32,
    ink_per_em: Option<Rect>,
}

struct AsciiFontEntry {
    face_key: u64,
    family: String,
    lang: Option<String>,
    weight_bits: u32,
    stretch_bits: u32,
    italic: bool,
    kerning: bool,
    font: FontData,
    skew: Option<f32>,
    ascent_per_em: f64,
    descent_per_em: f64,
    hanging_per_em: Option<f64>,
    ideographic_per_em: Option<f64>,
    digits_fast: bool,
    letters_fast: bool,
    glyphs: [Option<AsciiGlyphInfo>; 95],
}

impl AsciiFontEntry {
    fn matches(&self, style: &TextStyle<'_>, face_key: u64) -> bool {
        self.face_key == face_key
            && self.italic == style.italic
            && self.kerning == style.kerning
            && self.weight_bits == style.weight.to_bits()
            && self.stretch_bits == style.stretch.to_bits()
            && self.family == style.family
            && self.lang.as_deref() == style.lang
    }
}

fn is_fast_digit_byte(b: u8) -> bool {
    matches!(b, b'0'..=b'9' | b'.' | b',' | b'-' | b'+' | b'%' | b':' | b'/' | b' ')
}

#[derive(Default)]
struct LayoutCache {
    sets: Vec<[Option<LayoutCacheEntry>; LAYOUT_CACHE_WAYS]>,
    tick: u64,
}

impl LayoutCache {
    #[inline]
    fn set_index(hash: u64) -> usize {
        ((hash ^ (hash >> 32)) as usize) & (LAYOUT_CACHE_SETS - 1)
    }

    fn get(&mut self, hash: u64, text: &str, style: &TextStyle<'_>, face_key: u64, clusters: bool) -> Option<Arc<TextLayout>> {
        if self.sets.is_empty() {
            return None;
        }
        let set = &mut self.sets[Self::set_index(hash)];
        for slot in set.iter_mut() {
            if let Some(entry) = slot {
                if entry.hash == hash && entry.matches(text, style, face_key, clusters) {
                    self.tick = self.tick.wrapping_add(1);
                    entry.tick = self.tick;
                    return Some(entry.layout.clone());
                }
            }
        }
        None
    }

    fn insert(&mut self, mut entry: LayoutCacheEntry) {
        if self.sets.is_empty() {
            self.sets = (0..LAYOUT_CACHE_SETS).map(|_| [None, None, None, None]).collect();
        }
        self.tick = self.tick.wrapping_add(1);
        entry.tick = self.tick;
        let set = &mut self.sets[Self::set_index(entry.hash)];
        let mut victim = 0usize;
        let mut oldest = u64::MAX;
        for (i, slot) in set.iter().enumerate() {
            match slot {
                None => {
                    victim = i;
                    break;
                }
                Some(e) if e.tick < oldest => {
                    oldest = e.tick;
                    victim = i;
                }
                _ => {}
            }
        }
        set[victim] = Some(entry);
    }

    fn clear(&mut self) {
        self.sets.clear();
        self.tick = 0;
    }
}

thread_local! {
    static CONTEXT: RefCell<Option<Context>> = const { RefCell::new(None) };
    /// pyro: contexts with web faces registered ([`layout_with_faces`]), by the key of their
    /// face set, least recently made first; at most [`FACED_CONTEXTS`].
    static FACED: RefCell<Vec<(u64, Context)>> = const { RefCell::new(Vec::new()) };
    /// Cached unscaled glyph ink bounds (in font units) for non-variable fonts: `(blob_id, index, glyph_id) -> Option<Rect>`.
    static GLYPH_INK_CACHE: RefCell<FastHashMap<(u64, u32, u32), Option<Rect>>> = RefCell::new(FastHashMap::default());
    /// Cached unscaled glyph ink bounds for variable fonts: `(blob_id, index, glyph_id, coords_hash) -> (coords, Option<Rect>)`.
    static VAR_GLYPH_INK_CACHE: RefCell<FastHashMap<(u64, u32, u32, u64), (Vec<i16>, Option<Rect>)>> = RefCell::new(FastHashMap::default());
    /// Cached unscaled `BASE` table baselines: `(blob_id, index) -> Option<(u16, Option<i16>, Option<i16>)>`.
    static BASE_CACHE: RefCell<FastHashMap<(u64, u32), Option<(u16, Option<i16>, Option<i16>)>>> = RefCell::new(FastHashMap::default());
    /// Thread-local 512-entry 4-way set-associative LRU cache of shaped `Arc<TextLayout>`s to avoid
    /// re-running Parley on repeated `measureText`/`fillText` pairs and steady-state text draws.
    static LAYOUT_CACHE: RefCell<LayoutCache> = const { RefCell::new(LayoutCache { sets: Vec::new(), tick: 0 }) };
    /// Thread-local cache of verified ASCII glyph/advance/ink tables per font style,
    /// bypassing Parley + BiDi + HarfBuzz for simple ASCII / numeric strings.
    static ASCII_FONT_CACHE: RefCell<Vec<AsciiFontEntry>> = const { RefCell::new(Vec::new()) };
}

struct LayoutCacheEntry {
    hash: u64,
    tick: u64,
    text: String,
    family: String,
    lang: Option<String>,
    variant_caps: String,
    size_bits: u32,
    weight_bits: u32,
    stretch_bits: u32,
    letter_spacing_bits: u32,
    word_spacing_bits: u32,
    italic: bool,
    kerning: bool,
    rtl: Option<bool>,
    face_key: u64,
    clusters: bool,
    layout: Arc<TextLayout>,
}

impl LayoutCacheEntry {
    fn matches(&self, text: &str, style: &TextStyle<'_>, face_key: u64, clusters: bool) -> bool {
        self.face_key == face_key
            && self.clusters == clusters
            && self.italic == style.italic
            && self.kerning == style.kerning
            && self.rtl == style.rtl
            && self.size_bits == style.size.to_bits()
            && self.weight_bits == style.weight.to_bits()
            && self.stretch_bits == style.stretch.to_bits()
            && self.letter_spacing_bits == style.letter_spacing.to_bits()
            && self.word_spacing_bits == style.word_spacing.to_bits()
            && self.text == text
            && self.family == style.family
            && self.lang.as_deref() == style.lang
            && self.variant_caps == style.variant_caps
    }
}

fn layout_cache_hash(text: &str, style: &TextStyle<'_>, face_key: u64, clusters: bool) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100000001b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x100000001b3);
    };
    mix(text.as_bytes());
    mix(style.family.as_bytes());
    if let Some(l) = style.lang {
        mix(l.as_bytes());
    }
    mix(style.variant_caps.as_bytes());
    let nums = [
        style.size.to_bits(),
        style.weight.to_bits(),
        style.stretch.to_bits(),
        style.letter_spacing.to_bits(),
        style.word_spacing.to_bits(),
    ];
    mix(bytemuck::cast_slice(&nums));
    mix(&face_key.to_ne_bytes());
    let flags = u8::from(style.italic)
        | (u8::from(style.kerning) << 1)
        | (u8::from(clusters) << 2)
        | match style.rtl {
            None => 0,
            Some(false) => 1 << 3,
            Some(true) => 2 << 3,
        };
    mix(&[flags]);
    h
}

/// pyro: face sets whose contexts a thread keeps (a page that keeps adding faces replaces its
/// context instead of piling up font collections).
const FACED_CONTEXTS: usize = 4;

/// pyro: a web font a page gave canvas text (a document `@font-face` rule's loaded source or a
/// loaded script `FontFace`), found by `family` as an installed font is.
#[derive(Clone)]
pub struct WebFace {
    pub family: String,
    pub data: parley::fontique::Blob<u8>,
    /// Optional font width ratio from CSS `font-stretch` / `FontFace.stretch` (`1.0` for normal).
    pub width: Option<f32>,
}

impl WebFace {
    /// `bytes`: an OpenType/TrueType font or collection (not WOFF-compressed).
    pub fn new(family: String, bytes: Vec<u8>) -> WebFace {
        WebFace::shared(family, std::sync::Arc::new(bytes))
    }

    /// [`WebFace::new`] over bytes held elsewhere too (not copied).
    pub fn shared(family: String, bytes: std::sync::Arc<Vec<u8>>) -> WebFace {
        WebFace { family, data: parley::fontique::Blob::new(bytes as _), width: None }
    }

    /// Sets the face's width ratio (`font-stretch` descriptor).
    pub fn with_width(mut self, width: Option<f32>) -> WebFace {
        self.width = width;
        self
    }
}

/// Drops this thread's text shaping state, the font collection included
/// (the web fonts pages registered are in it): the next [`layout`] makes it
/// again.
pub fn release_thread() {
    let context = CONTEXT.with(|cell| cell.try_borrow_mut().ok().and_then(|mut cell| cell.take()));
    drop(context);
    let faced = FACED.with(|cell| cell.try_borrow_mut().map(|mut cell| std::mem::take(&mut *cell)).unwrap_or_default());
    drop(faced);
    GLYPH_INK_CACHE.with(|cell| {
        if let Ok(mut c) = cell.try_borrow_mut() {
            c.clear();
        }
    });
    VAR_GLYPH_INK_CACHE.with(|cell| {
        if let Ok(mut c) = cell.try_borrow_mut() {
            c.clear();
        }
    });
    BASE_CACHE.with(|cell| {
        if let Ok(mut c) = cell.try_borrow_mut() {
            c.clear();
        }
    });
    LAYOUT_CACHE.with(|cell| {
        if let Ok(mut c) = cell.try_borrow_mut() {
            c.clear();
        }
    });
    ASCII_FONT_CACHE.with(|cell| {
        if let Ok(mut c) = cell.try_borrow_mut() {
            c.clear();
        }
    });
    crate::image_decoder::release_thread();
}

/// HTML "text preparation": ASCII whitespace becomes spaces (one line). U+0000 is dropped: it
/// draws nothing and takes no space, as in Chromium (`2d.text.measure.width.nullCharacter`), where
/// a font without it would otherwise fall back to one that draws it. The other characters that
/// break lines (U+000B, U+0085, U+2028, U+2029) stay on the line, as in Chromium
/// (`2d.text.draw.space.collapse.nonspace`): the controls become U+0001, a control that breaks
/// nothing, which the shaper draws as the font's missing glyph as it would them (and which,
/// being a control, picks no font); the separators become spaces, as the shaper draws them.
fn prepare(text: &str) -> Cow<'_, str> {
    let needs_work = text
        .as_bytes()
        .iter()
        .any(|&b| matches!(b, b'\t' | b'\n' | b'\x0c' | b'\r' | 0 | 0x0b) || b >= 0x80);
    if !needs_work {
        return Cow::Borrowed(text);
    }
    let changed =
        |c: char| matches!(c, '\t' | '\n' | '\x0c' | '\r' | '\0' | '\u{b}' | '\u{85}' | '\u{2028}' | '\u{2029}');
    if !text.chars().any(changed) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        text.chars()
            .filter(|&c| c != '\0')
            .map(|c| match c {
                '\t' | '\n' | '\x0c' | '\r' | '\u{2028}' | '\u{2029}' => ' ',
                '\u{b}' | '\u{85}' => '\u{1}',
                c => c,
            })
            .collect(),
    )
}

/// Shapes `text` as one line in `style`.
pub fn layout(text: &str, style: &TextStyle<'_>) -> TextLayout {
    (*layout_in_arc(text, style, 0, &[], false)).clone()
}

/// Shapes `text` as one line in `style`, returning a shared `Arc<TextLayout>` to avoid
/// deep-cloning glyph runs on cache hits.
pub fn layout_arc(text: &str, style: &TextStyle<'_>) -> Arc<TextLayout> {
    layout_in_arc(text, style, 0, &[], false)
}

/// pyro: [`layout`] with a page's web faces besides the process's fonts. `key` names the face set
/// (the caller changes it whenever `faces` change); the thread keeps the font collections of the
/// last few sets. Without faces, exactly [`layout`].
pub fn layout_with_faces(text: &str, style: &TextStyle<'_>, key: u64, faces: &[WebFace]) -> TextLayout {
    (*layout_in_arc(text, style, key, faces, false)).clone()
}

/// [`layout_with_faces`] returning a shared `Arc<TextLayout>`.
pub fn layout_with_faces_arc(text: &str, style: &TextStyle<'_>, key: u64, faces: &[WebFace]) -> Arc<TextLayout> {
    layout_in_arc(text, style, key, faces, false)
}

/// pyro: [`layout_with_faces`] that also gives the grapheme clusters of the line
/// ([`TextLayout::clusters`]), for the text clusters, hit testing and selection rectangles of
/// canvas `TextMetrics`. Only this function pays for them.
pub fn layout_with_clusters(text: &str, style: &TextStyle<'_>, key: u64, faces: &[WebFace]) -> TextLayout {
    (*layout_in_arc(text, style, key, faces, true)).clone()
}

fn build_ascii_font_entry(style: &TextStyle<'_>, face_key: u64, faces: &[WebFace]) -> Option<AsciiFontEntry> {
    const PROBE_SIZE: f32 = 100.0;
    const DIGIT_PROBE: &str = "0123456789.,-+%:/ ";
    const LETTER_PROBE: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let probe_style = TextStyle {
        size: PROBE_SIZE,
        letter_spacing: 0.0,
        word_spacing: 0.0,
        variant_caps: "normal",
        rtl: None,
        ..*style
    };
    let shape_probe = |text: &str| -> TextLayout {
        if faces.is_empty() {
            CONTEXT.with(|cell| {
                let mut cell = cell.borrow_mut();
                let cx = cell.get_or_insert_with(|| Context {
                    fonts: crate::fonts::font_context(),
                    layout: LayoutContext::new(),
                    reusable_layout: Layout::new(),
                });
                line(cx, text, &probe_style, false)
            })
        } else {
            FACED.with(|cell| {
                let mut cell = cell.borrow_mut();
                let at = match cell.iter().position(|(k, _)| *k == face_key) {
                    Some(at) => at,
                    None => {
                        if cell.len() >= FACED_CONTEXTS {
                            cell.remove(0);
                        }
                        let mut fonts = crate::fonts::font_context();
                        for face in faces {
                            let info_override = parley::fontique::FontInfoOverride {
                                family_name: Some(face.family.as_str()),
                                width: face.width.map(parley::fontique::FontWidth::from_ratio),
                                ..Default::default()
                            };
                            fonts.collection.register_fonts(face.data.clone(), Some(info_override));
                        }
                        cell.push((
                            face_key,
                            Context { fonts, layout: LayoutContext::new(), reusable_layout: Layout::new() },
                        ));
                        cell.len() - 1
                    }
                };
                line(&mut cell[at].1, text, &probe_style, false)
            })
        }
    };

    let digit_layout = shape_probe(DIGIT_PROBE);
    if digit_layout.runs.len() != 1 {
        return None;
    }
    let run = &digit_layout.runs[0];
    if !run.coords.is_empty() || run.glyphs.len() != DIGIT_PROBE.len() {
        return None;
    }
    let font = run.font.clone();
    let font_ref = skrifa::FontRef::from_index(font.data.as_ref(), font.index).ok()?;
    let upem = f64::from(font_ref.head().ok()?.units_per_em());
    if upem <= 0.0 {
        return None;
    }
    let inv_upem = 1.0 / upem;
    let charmap = font_ref.charmap();
    let metrics = font_ref.glyph_metrics(Size::unscaled(), LocationRef::default());
    let outlines = font_ref.outline_glyphs();

    let mut glyphs = [None; 95];
    for b in 0x20u8..=0x7eu8 {
        if let Some(gid) = charmap.map(b as char) {
            let adv = metrics.advance_width(gid)? as f64 * inv_upem;
            let ink = outlines.get(gid).and_then(|outline| {
                let mut pen = BoundsPen::default();
                outline.draw(DrawSettings::unhinted(Size::unscaled(), LocationRef::default()), &mut pen).ok()?;
                pen.rect().map(|r| Rect::new(r.x0 * inv_upem, r.y0 * inv_upem, r.x1 * inv_upem, r.y1 * inv_upem))
            });
            glyphs[(b - 0x20) as usize] = Some(AsciiGlyphInfo {
                id: gid.to_u32(),
                advance_per_em: adv as f32,
                ink_per_em: ink,
            });
        }
    }

    let verify_probe = |probe: &str, layout: &TextLayout| -> bool {
        if layout.runs.len() != 1
            || layout.runs[0].font.data.id() != font.data.id()
            || layout.runs[0].font.index != font.index
            || !layout.runs[0].coords.is_empty()
            || layout.runs[0].glyphs.len() != probe.len()
        {
            return false;
        }
        let mut x = 0.0f32;
        for (b, g) in probe.bytes().zip(&layout.runs[0].glyphs) {
            let Some(info) = glyphs[(b - 0x20) as usize] else { return false };
            if g.id != info.id || (g.x - x).abs() > 1e-2 || g.y.abs() > 1e-2 {
                return false;
            }
            x += info.advance_per_em * PROBE_SIZE;
        }
        (f64::from(x) - layout.width).abs() < 5e-2
    };

    let digits_fast = verify_probe(DIGIT_PROBE, &digit_layout);
    let letters_fast = if digits_fast {
        let letter_layout = shape_probe(LETTER_PROBE);
        verify_probe(LETTER_PROBE, &letter_layout)
    } else {
        false
    };
    if !digits_fast && !letters_fast {
        return None;
    }

    Some(AsciiFontEntry {
        face_key,
        family: style.family.to_owned(),
        lang: style.lang.map(str::to_owned),
        weight_bits: style.weight.to_bits(),
        stretch_bits: style.stretch.to_bits(),
        italic: style.italic,
        kerning: style.kerning,
        font,
        skew: run.skew,
        ascent_per_em: digit_layout.ascent / f64::from(PROBE_SIZE),
        descent_per_em: digit_layout.descent / f64::from(PROBE_SIZE),
        hanging_per_em: digit_layout.baselines.hanging.map(|v| v / f64::from(PROBE_SIZE)),
        ideographic_per_em: digit_layout.baselines.ideographic.map(|v| v / f64::from(PROBE_SIZE)),
        digits_fast,
        letters_fast,
        glyphs,
    })
}

fn try_layout_ascii_fast(text: &str, style: &TextStyle<'_>, face_key: u64, faces: &[WebFace]) -> Option<TextLayout> {
    if text.is_empty()
        || style.variant_caps != "normal"
        || style.rtl == Some(true)
        || (style.letter_spacing.is_finite() && style.letter_spacing != 0.0)
        || (style.word_spacing.is_finite() && style.word_spacing != 0.0)
    {
        return None;
    }
    let mut all_printable = true;
    let mut all_digits = true;
    for &b in text.as_bytes() {
        if !(0x20..=0x7e).contains(&b) {
            all_printable = false;
            break;
        }
        if !is_fast_digit_byte(b) {
            all_digits = false;
        }
    }
    if !all_printable {
        return None;
    }

    let size = if style.size.is_finite() && style.size > 0.0 { style.size.min(10_000.0) } else { 10.0 };
    let size_f64 = f64::from(size);

    let shape_with_entry = |entry: &AsciiFontEntry| -> Option<TextLayout> {
        if all_digits {
            if !entry.digits_fast {
                return None;
            }
        } else if !entry.letters_fast {
            return None;
        }
        let mut glyphs = Vec::with_capacity(text.len());
        let mut x = 0.0f32;
        let mut ink: Option<Rect> = None;
        for &b in text.as_bytes() {
            let info = entry.glyphs[(b - 0x20) as usize]?;
            glyphs.push(vello_cpu::Glyph { id: info.id, x, y: 0.0 });
            if let Some(unit_r) = info.ink_per_em {
                let r = Rect::new(
                    f64::from(x) + unit_r.x0 * size_f64,
                    -unit_r.y1 * size_f64,
                    f64::from(x) + unit_r.x1 * size_f64,
                    -unit_r.y0 * size_f64,
                );
                ink = Some(ink.map_or(r, |acc| acc.union(r)));
            }
            x += info.advance_per_em * size;
        }
        Some(TextLayout {
            runs: vec![TextRun {
                font: entry.font.clone(),
                size,
                coords: Vec::new(),
                glyphs,
                skew: entry.skew,
            }],
            width: f64::from(x),
            ascent: entry.ascent_per_em * size_f64,
            descent: entry.descent_per_em * size_f64,
            ink,
            baselines: Baselines {
                hanging: entry.hanging_per_em.map(|v| v * size_f64),
                ideographic: entry.ideographic_per_em.map(|v| v * size_f64),
            },
            clusters: Vec::new(),
        })
    };

    let found = ASCII_FONT_CACHE.with(|cell| {
        let cache = cell.borrow();
        cache.iter().find(|e| e.matches(style, face_key)).map(shape_with_entry)
    });
    if let Some(res) = found {
        return res;
    }
    let entry = build_ascii_font_entry(style, face_key, faces)?;
    let res = shape_with_entry(&entry);
    ASCII_FONT_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.len() >= ASCII_FONT_CACHE_CAP {
            cache.remove(0);
        }
        cache.push(entry);
    });
    res
}

fn layout_in_arc(original: &str, style: &TextStyle<'_>, key: u64, faces: &[WebFace], clusters: bool) -> Arc<TextLayout> {
    let face_key = if faces.is_empty() { 0 } else { key };
    let cacheable = original.len() <= LAYOUT_CACHE_MAX_BYTES;
    let hash = if cacheable {
        let h = layout_cache_hash(original, style, face_key, clusters);
        let hit = LAYOUT_CACHE.with(|cell| cell.borrow_mut().get(h, original, style, face_key, clusters));
        if let Some(layout) = hit {
            return layout;
        }
        h
    } else {
        0
    };
    if !clusters {
        if let Some(fast) = try_layout_ascii_fast(original, style, face_key, faces) {
            let arc = Arc::new(fast);
            if cacheable {
                LAYOUT_CACHE.with(|cell| {
                    cell.borrow_mut().insert(LayoutCacheEntry {
                        hash,
                        tick: 0,
                        text: original.to_owned(),
                        family: style.family.to_owned(),
                        lang: style.lang.map(str::to_owned),
                        variant_caps: style.variant_caps.to_owned(),
                        size_bits: style.size.to_bits(),
                        weight_bits: style.weight.to_bits(),
                        stretch_bits: style.stretch.to_bits(),
                        letter_spacing_bits: style.letter_spacing.to_bits(),
                        word_spacing_bits: style.word_spacing.to_bits(),
                        italic: style.italic,
                        kerning: style.kerning,
                        rtl: style.rtl,
                        face_key,
                        clusters,
                        layout: arc.clone(),
                    });
                });
            }
            return arc;
        }
    }
    let text = prepare(original);
    let mut out = if faces.is_empty() {
        CONTEXT.with(|cell| {
            let mut cell = cell.borrow_mut();
            let cx = cell.get_or_insert_with(|| Context {
                fonts: crate::fonts::font_context(),
                layout: LayoutContext::new(),
                reusable_layout: Layout::new(),
            });
            line(cx, &text, style, clusters)
        })
    } else {
        FACED.with(|cell| {
            let mut cell = cell.borrow_mut();
            let at = match cell.iter().position(|(k, _)| *k == key) {
                Some(at) => at,
                None => {
                    if cell.len() >= FACED_CONTEXTS {
                        cell.remove(0);
                    }
                    let mut fonts = crate::fonts::font_context();
                    for face in faces {
                        // As blitz-dom registers a document's `@font-face` fonts (document.rs).
                        let info_override = parley::fontique::FontInfoOverride {
                            family_name: Some(face.family.as_str()),
                            width: face.width.map(parley::fontique::FontWidth::from_ratio),
                            ..Default::default()
                        };
                        fonts.collection.register_fonts(face.data.clone(), Some(info_override));
                    }
                    cell.push((
                        key,
                        Context { fonts, layout: LayoutContext::new(), reusable_layout: Layout::new() },
                    ));
                    cell.len() - 1
                }
            };
            line(&mut cell[at].1, &text, style, clusters)
        })
    };
    if clusters && original.contains('\0') {
        // `prepare` drops U+0000: the offsets name the text the caller gave.
        let mut map = Vec::new();
        let mut at = 0;
        for c in original.chars() {
            if c != '\0' {
                map.extend((0..c.len_utf16()).map(|k| at + k));
            }
            at += c.len_utf16();
        }
        map.push(at);
        let last = map.len() - 1;
        for c in &mut out.clusters {
            c.start = map[c.start.min(last)];
            c.end = map[c.end.min(last)];
        }
    }
    let arc = Arc::new(out);
    if cacheable {
        LAYOUT_CACHE.with(|cell| {
            cell.borrow_mut().insert(LayoutCacheEntry {
                hash,
                tick: 0,
                text: original.to_owned(),
                family: style.family.to_owned(),
                lang: style.lang.map(str::to_owned),
                variant_caps: style.variant_caps.to_owned(),
                size_bits: style.size.to_bits(),
                weight_bits: style.weight.to_bits(),
                stretch_bits: style.stretch.to_bits(),
                letter_spacing_bits: style.letter_spacing.to_bits(),
                word_spacing_bits: style.word_spacing.to_bits(),
                italic: style.italic,
                kerning: style.kerning,
                rtl: style.rtl,
                face_key,
                clusters,
                layout: arc.clone(),
            });
        });
    }
    arc
}

/// One prepared line in `cx`.
fn line(cx: &mut Context, text: &str, style: &TextStyle<'_>, clusters: bool) -> TextLayout {
    if text.is_empty() {
        // No glyphs: the metrics of the font a space would use.
        let space = shape(cx, " ", style, false);
        return TextLayout {
            ascent: space.ascent,
            descent: space.descent,
            baselines: space.baselines,
            ..TextLayout::default()
        };
    }
    let mut out = shape(cx, text, style, clusters);
    if out.runs.is_empty() {
        // No glyphs (empty text): the metrics of the font a space
        // would use.
        let space = shape(cx, " ", style, false);
        out.ascent = space.ascent;
        out.descent = space.descent;
        out.baselines = space.baselines;
    }
    out
}

/// Synthesized small caps, as Chromium draws them for a font without them: the
/// letters `variant_caps` makes small (lowercase ones; for `all-` values
/// uppercase ones too) uppercased, and the byte ranges of `text` to draw at
/// 70% of the size. `None` for other values or nothing to make small.
fn small_caps(text: &str, variant_caps: &str) -> Option<(String, Vec<std::ops::Range<usize>>)> {
    let all = match variant_caps {
        "small-caps" | "petite-caps" => false,
        "all-small-caps" | "all-petite-caps" => true,
        _ => return None,
    };
    let mut out = String::with_capacity(text.len());
    let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
    for c in text.chars() {
        let small = c.is_lowercase() || (all && c.is_uppercase());
        let start = out.len();
        if small {
            out.extend(c.to_uppercase());
            match ranges.last_mut() {
                Some(r) if r.end == start => r.end = out.len(),
                _ => ranges.push(start..out.len()),
            }
        } else {
            out.push(c);
        }
    }
    (!ranges.is_empty()).then_some((out, ranges))
}

/// The share of the size synthesized small caps are drawn at (Chromium).
const SMALL_CAPS_SCALE: f32 = 0.7;

fn shape(cx: &mut Context, text: &str, style: &TextStyle<'_>, want_clusters: bool) -> TextLayout {
    let size = if style.size.is_finite() && style.size > 0.0 { style.size.min(10_000.0) } else { 10.0 };
    let caps = small_caps(text, style.variant_caps);
    let text = caps.as_ref().map_or(text, |(t, _)| t.as_str());
    let mut builder = cx.layout.ranged_builder(&mut cx.fonts, text, 1.0, false);
    if let Some(rtl) = style.rtl {
        builder.set_base_direction(if rtl { parley::BaseDirection::Rtl } else { parley::BaseDirection::Ltr });
    }
    builder.push_default(StyleProperty::FontFamily(FontFamily::Source(Cow::Borrowed(style.family))));
    builder.push_default(StyleProperty::FontSize(size));
    builder.push_default(StyleProperty::FontWeight(FontWeight::new(style.weight.clamp(1.0, 1000.0))));
    if style.stretch.is_finite() && style.stretch > 0.0 && (style.stretch - 1.0).abs() > f32::EPSILON {
        builder.push_default(StyleProperty::FontWidth(parley::fontique::FontWidth::from_ratio(style.stretch)));
    }
    if style.italic {
        builder.push_default(StyleProperty::FontStyle(FontStyle::Italic));
    }
    if style.letter_spacing.is_finite() && style.letter_spacing != 0.0 {
        builder.push_default(StyleProperty::LetterSpacing(style.letter_spacing));
    }
    if style.word_spacing.is_finite() && style.word_spacing != 0.0 {
        builder.push_default(StyleProperty::WordSpacing(style.word_spacing));
    }
    if let Some(lang) = style.lang.and_then(|l| parley::Language::parse(l).ok()) {
        builder.push_default(StyleProperty::Locale(Some(lang)));
    }
    if !style.kerning {
        builder.push_default(StyleProperty::FontFeatures(parley::FontFeatures::Source(Cow::Borrowed("\"kern\" 0"))));
    }
    for range in caps.iter().flat_map(|(_, ranges)| ranges) {
        builder.push(StyleProperty::FontSize(size * SMALL_CAPS_SCALE), range.clone());
    }
    builder.build_into(&mut cx.reusable_layout, text);
    let layout = &mut cx.reusable_layout;
    layout.break_all_lines(None);
    let mut out = TextLayout { width: f64::from(layout.full_width()), ..TextLayout::default() };
    // HTML Canvas 2D: fontBoundingBoxAscent/Descent and getSelectionRects() come from the
    // first available font of the style (root span), not the glyph-fallback font of the text.
    let root_metrics = layout.root_span_metrics();
    if let Some(root) = root_metrics {
        out.ascent = f64::from(root.ascent);
        out.descent = f64::from(root.descent);
    }
    let Some(line) = layout.lines().next() else { return out };
    let baseline = line.metrics().baseline;
    let mut first = true;
    // HTML Canvas 2D includes `letterSpacing` on every grapheme cluster; Parley only omits it at
    // the visual end of the line (`trailing_letter_trim` on the final item). Run::visual_clusters()
    // already includes letterSpacing on every cluster, whereas layout.full_width() trimmed it once.
    let mut last_trim = 0.0f64;
    let utf16 = (want_clusters && !text.is_ascii()).then(|| utf16_offsets(text));
    for item in line.items() {
        let PositionedLayoutItem::GlyphRun(glyph_run) = item else { continue };
        let run = glyph_run.run();
        let trailing_trim = f64::from(glyph_run.trailing_letter_trim());
        let metrics = run.font_metrics();
        if first {
            if root_metrics.is_none() {
                // At the text's size: a first run of small caps is drawn smaller.
                let scale = if run.font_size() > 0.0 { size / run.font_size() } else { 1.0 };
                out.ascent = f64::from(metrics.ascent * scale);
                out.descent = f64::from(metrics.descent * scale);
            }
            out.baselines = base_baselines(run.font(), size).unwrap_or_default();
            first = false;
        }
        let glyphs: Vec<vello_cpu::Glyph> =
            glyph_run.positioned_glyphs().map(|g| vello_cpu::Glyph { id: g.id, x: g.x, y: g.y - baseline }).collect();
        let coords: Vec<i16> = bytemuck::cast_slice(run.normalized_coords()).to_vec();
        let font = run.font().clone();
        if want_clusters {
            // The run's clusters left to right: each takes the next glyphs of the run (a
            // continuation of a ligature none) and its advance of the line.
            let mut at = f64::from(glyph_run.offset());
            let mut next = 0;
            for cluster in glyph_run.visual_clusters() {
                let bytes = cluster.text_range();
                let advance = f64::from(cluster.advance());
                let count = cluster.glyphs().count().min(glyphs.len() - next);
                let own = next..next + count;
                next += count;
                let c_ink = ink_bounds(&font, run.font_size(), &coords, &glyphs[own.clone()]);
                out.ink = match (out.ink, c_ink) {
                    (Some(a), Some(b)) => Some(a.union(b)),
                    (a, b) => a.or(b),
                };
                let (start, end) = match &utf16 {
                    Some(map) => (map[bytes.start.min(text.len())], map[bytes.end.min(text.len())]),
                    None => (bytes.start.min(text.len()), bytes.end.min(text.len())),
                };
                out.clusters.push(ClusterBox {
                    start,
                    end,
                    x: at,
                    width: advance,
                    rtl: cluster.is_rtl(),
                    run: out.runs.len(),
                    ink: c_ink,
                    glyphs: own,
                });
                at += advance;
            }
        } else {
            let ink = ink_bounds(&font, run.font_size(), &coords, &glyphs);
            out.ink = match (out.ink, ink) {
                (Some(a), Some(b)) => Some(a.union(b)),
                (a, b) => a.or(b),
            };
        }
        if glyph_run.advance() != 0.0 {
            last_trim = trailing_trim;
        }
        out.runs.push(TextRun { font, size: run.font_size(), coords, glyphs, skew: run.synthesis().skew() });
    }
    if last_trim != 0.0 {
        out.width += last_trim;
    }
    out
}

/// UTF-16 offset of every byte offset of `text` that starts a character (and of its end).
fn utf16_offsets(text: &str) -> Vec<usize> {
    let mut offsets = vec![0; text.len() + 1];
    let mut at = 0;
    for (i, c) in text.char_indices() {
        for slot in &mut offsets[i..i + c.len_utf8()] {
            *slot = at;
        }
        at += c.len_utf16();
    }
    offsets[text.len()] = at;
    offsets
}

/// The hanging and ideographic baselines of `font`'s `BASE` table at `size`
/// px (its default script: `DFLT`, else `latn`, else the first), as Chromium
/// reads them for `measureText` and `textBaseline`.
fn base_baselines(font: &FontData, size: f32) -> Option<Baselines> {
    let key = (font.data.id(), font.index);
    let cached = BASE_CACHE.with(|cell| cell.borrow().get(&key).copied());
    let (upem, hang, ideo) = match cached {
        Some(Some(v)) => v,
        Some(None) => return None,
        None => {
            let parsed = (|| {
                let font_ref = skrifa::FontRef::from_index(font.data.as_ref(), font.index).ok()?;
                let upem = font_ref.head().ok()?.units_per_em();
                if upem == 0 {
                    return None;
                }
                let base = font_ref.base().ok()?;
                let axis = base.horiz_axis()?.ok()?;
                let tags = axis.base_tag_list()?.ok()?;
                let tags = tags.baseline_tags();
                let scripts = axis.base_script_list().ok()?;
                let records = scripts.base_script_records();
                let record = [skrifa::Tag::new(b"DFLT"), skrifa::Tag::new(b"latn")]
                    .iter()
                    .find_map(|tag| records.iter().find(|r| r.base_script_tag() == *tag))
                    .or_else(|| records.first())?;
                let script = record.base_script(scripts.offset_data()).ok()?;
                let values = script.base_values()?.ok()?;
                let coords = values.base_coords();
                let coord = |tag: &[u8; 4]| {
                    let i = tags.iter().position(|t| t.get() == skrifa::Tag::new(tag))?;
                    coords.get(i).ok().map(|c| c.coordinate())
                };
                Some((upem, coord(b"hang"), coord(b"ideo")))
            })();
            BASE_CACHE.with(|cell| {
                let mut c = cell.borrow_mut();
                if c.len() >= 1024 {
                    c.clear();
                }
                c.insert(key, parsed);
            });
            parsed?
        }
    };
    let scale = f64::from(size) / f64::from(upem);
    Some(Baselines {
        hanging: hang.map(|v| f64::from(v) * scale),
        ideographic: ideo.map(|v| f64::from(v) * scale),
    })
}

/// Ink bounds of `glyphs` (y down), from the outlines' control boxes.
fn ink_bounds(font: &FontData, size: f32, coords: &[i16], glyphs: &[vello_cpu::Glyph]) -> Option<Rect> {
    if glyphs.is_empty() {
        return None;
    }
    let blob_id = font.data.id();
    let font_idx = font.index;
    let scale = f64::from(size);
    if coords.is_empty() {
        // Check cache first; lazily parse FontRef starting from the first miss.
        let mut bounds: Option<Rect> = None;
        let mut first_miss = glyphs.len();
        GLYPH_INK_CACHE.with(|cell| {
            let cache = cell.borrow();
            for (idx, g) in glyphs.iter().enumerate() {
                match cache.get(&(blob_id, font_idx, g.id)) {
                    Some(Some(unit_r)) => {
                        let r = Rect::new(
                            f64::from(g.x) + unit_r.x0 * scale,
                            f64::from(g.y) - unit_r.y1 * scale,
                            f64::from(g.x) + unit_r.x1 * scale,
                            f64::from(g.y) - unit_r.y0 * scale,
                        );
                        bounds = Some(bounds.map_or(r, |b| b.union(r)));
                    }
                    Some(None) => {}
                    None => {
                        first_miss = idx;
                        break;
                    }
                }
            }
        });
        if first_miss == glyphs.len() {
            return bounds;
        }
        let font_ref = skrifa::FontRef::from_index(font.data.as_ref(), font.index).ok()?;
        let upem = f64::from(font_ref.head().ok()?.units_per_em());
        if upem <= 0.0 {
            return None;
        }
        let inv_upem = 1.0 / upem;
        let outlines = font_ref.outline_glyphs();
        GLYPH_INK_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            if cache.len() >= 8192 {
                cache.clear();
            }
            for g in &glyphs[first_miss..] {
                let key = (blob_id, font_idx, g.id);
                let unit_r = if let Some(&cached) = cache.get(&key) {
                    cached
                } else {
                    let computed = outlines.get(skrifa::GlyphId::new(g.id)).and_then(|outline| {
                        let mut pen = BoundsPen::default();
                        outline.draw(DrawSettings::unhinted(Size::unscaled(), LocationRef::default()), &mut pen).ok()?;
                        pen.rect().map(|r| Rect::new(r.x0 * inv_upem, r.y0 * inv_upem, r.x1 * inv_upem, r.y1 * inv_upem))
                    });
                    cache.insert(key, computed);
                    computed
                };
                if let Some(unit_r) = unit_r {
                    let r = Rect::new(
                        f64::from(g.x) + unit_r.x0 * scale,
                        f64::from(g.y) - unit_r.y1 * scale,
                        f64::from(g.x) + unit_r.x1 * scale,
                        f64::from(g.y) - unit_r.y0 * scale,
                    );
                    bounds = Some(bounds.map_or(r, |b| b.union(r)));
                }
            }
        });
        return bounds;
    }
    // Variable font: cache unscaled unit-em bounds keyed by `(blob_id, index, glyph_id, coords_hash)`.
    let mut coords_hash = 0xcbf29ce484222325u64;
    for &c in coords {
        coords_hash = (coords_hash.rotate_left(5) ^ u64::from(c as u16)).wrapping_mul(0x517cc1b727220a95);
    }
    let mut bounds: Option<Rect> = None;
    let mut first_miss = glyphs.len();
    VAR_GLYPH_INK_CACHE.with(|cell| {
        let cache = cell.borrow();
        for (idx, g) in glyphs.iter().enumerate() {
            match cache.get(&(blob_id, font_idx, g.id, coords_hash)) {
                Some((cached_coords, unit_r)) if cached_coords.as_slice() == coords => {
                    if let Some(unit_r) = unit_r {
                        let r = Rect::new(
                            f64::from(g.x) + unit_r.x0 * scale,
                            f64::from(g.y) - unit_r.y1 * scale,
                            f64::from(g.x) + unit_r.x1 * scale,
                            f64::from(g.y) - unit_r.y0 * scale,
                        );
                        bounds = Some(bounds.map_or(r, |b| b.union(r)));
                    }
                }
                _ => {
                    first_miss = idx;
                    break;
                }
            }
        }
    });
    if first_miss == glyphs.len() {
        return bounds;
    }
    let font_ref = skrifa::FontRef::from_index(font.data.as_ref(), font.index).ok()?;
    let upem = f64::from(font_ref.head().ok()?.units_per_em());
    if upem <= 0.0 {
        return None;
    }
    let inv_upem = 1.0 / upem;
    let outlines = font_ref.outline_glyphs();
    let norm_coords: &[skrifa::instance::NormalizedCoord] = bytemuck::cast_slice(coords);
    let location = LocationRef::new(norm_coords);
    VAR_GLYPH_INK_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.len() >= 4096 {
            cache.clear();
        }
        for g in &glyphs[first_miss..] {
            let key = (blob_id, font_idx, g.id, coords_hash);
            let unit_r = match cache.get(&key) {
                Some((cached_coords, r)) if cached_coords.as_slice() == coords => *r,
                _ => {
                    let computed = outlines.get(skrifa::GlyphId::new(g.id)).and_then(|outline| {
                        let mut pen = BoundsPen::default();
                        outline.draw(DrawSettings::unhinted(Size::unscaled(), location), &mut pen).ok()?;
                        pen.rect().map(|r| Rect::new(r.x0 * inv_upem, r.y0 * inv_upem, r.x1 * inv_upem, r.y1 * inv_upem))
                    });
                    cache.insert(key, (coords.to_vec(), computed));
                    computed
                }
            };
            if let Some(unit_r) = unit_r {
                let r = Rect::new(
                    f64::from(g.x) + unit_r.x0 * scale,
                    f64::from(g.y) - unit_r.y1 * scale,
                    f64::from(g.x) + unit_r.x1 * scale,
                    f64::from(g.y) - unit_r.y0 * scale,
                );
                bounds = Some(bounds.map_or(r, |b| b.union(r)));
            }
        }
    });
    bounds
}

#[derive(Default)]
struct BoundsPen {
    rect: Option<Rect>,
}

impl BoundsPen {
    fn add(&mut self, x: f32, y: f32) {
        let (x, y) = (f64::from(x), f64::from(y));
        self.rect = Some(match self.rect {
            Some(r) => r.union_pt(kurbo::Point::new(x, y)),
            None => Rect::new(x, y, x, y),
        });
    }
    fn rect(&self) -> Option<Rect> {
        self.rect
    }
}

impl OutlinePen for BoundsPen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.add(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.add(x, y);
    }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.add(cx0, cy0);
        self.add(x, y);
    }
    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.add(cx0, cy0);
        self.add(cx1, cy1);
        self.add(x, y);
    }
    fn close(&mut self) {}
}
