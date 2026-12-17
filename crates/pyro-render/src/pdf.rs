//! PDF output: the recorded display list ([`Scene`]) replayed into krilla,
//! one PDF page per page box. Vector paths, gradients, images and text
//! (embedded, subset fonts) stay vector; what the PDF model has no
//! equivalent for is skipped and counted in [`PdfStats`].
//!
//! Text is written as glyph ids with positions, as Blitz shaped it. The text
//! a glyph stands for comes from the text runs Blitz painted
//! ([`blitz_paint::paint_scene_recording_text`]): the characters of the
//! cluster it was shaped from, so glyphs that OpenType features substituted
//! (tabular figures, case-sensitive forms, ligatures) extract as the
//! characters they stand for ([`glyph_texts`]). Runs painted without their
//! source text (list markers, form controls) fall back to the font's cmap
//! (reverse lookup).
//!
//! A PDF has no variable fonts. Each instance of one that a document draws
//! (a weight, an optical size) is embedded as a font of its own, with that
//! instance's outlines and advances ([`PdfCache::font`]).
//!
//! Paper-cut documents (no page boxes) also pass [`Extras`]: the elements
//! behind the text runs, which give link annotations and a tag tree
//! (headings, paragraphs, links). Blurred outset box shadows are drawn on
//! both (`PYRO_PDF_SHADOWS=0` skips them).

use rustc_hash::FxHashMap;

use anyrender::recording::{RenderCommand, Scene};
use anyrender::Paint;
use krilla::color::rgb;
use krilla::geom::{Path, PathBuilder, Point as KPoint, Quadrilateral, Rect as KRect, Size, Transform};
use krilla::image::{BitsPerComponent, CustomImage, ImageColorspace};
use krilla::num::NormalizedF32;
use krilla::page::PageSettings;
use krilla::paint::{
    Fill as KFill, FillRule, LineCap, LineJoin, LinearGradient, RadialGradient, SpreadMethod, Stop, Stroke as KStroke,
    StrokeDash, SweepGradient,
};
use krilla::surface::Surface;
use krilla::text::{Font, GlyphId, KrillaGlyph};
use kurbo::{Affine, BezPath, PathEl, Rect, Shape};
use peniko::color::{AlphaColor, Srgb};
use peniko::{Extend, Fill, FontData, Gradient, GradientKind, ImageAlphaType, ImageBrush, ImageFormat, Mix, Style};

/// CSS px to PDF points.
pub const PX_TO_PT: f64 = 0.75;

/// What the replay wrote and what it had to leave out.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfStats {
    pub fills: u32,
    pub strokes: u32,
    pub glyph_runs: u32,
    pub glyphs: u32,
    /// Glyphs drawn with no text behind them: no source text, cmap entry or
    /// text the same glyph was drawn for elsewhere.
    pub glyphs_without_text: u32,
    pub images: u32,
    /// Inset box shadows, written as box-minus-hole fills.
    pub inset_shadows: u32,
    /// Zero-area or fully transparent fills: not written.
    pub degenerate_skipped: u32,
    /// Commands outside the page they were replayed for.
    pub culled: u32,
    /// Blurred shadows: outset ones not drawn, inset ones drawn unblurred.
    pub box_shadows_skipped: u32,
    /// Blurred outset shadows drawn (as an image of the blurred shape).
    pub box_shadows: u32,
    /// Link annotations written.
    pub links: u32,
    /// Glyph runs written with their source text.
    pub runs_with_source: u32,
    /// Blurred outset shadows hidden on the page by their element's opaque
    /// background: not drawn.
    pub box_shadows_covered: u32,
    /// Layer filters and backdrop filters: content drawn unfiltered.
    pub filters_skipped: u32,
    /// Compositing other than source-over: drawn as source-over.
    pub compose_skipped: u32,
    /// Runs of a variable font away from its default instance: drawn with
    /// the instance (weight, optical size, ...) they were shaped at.
    pub variable_runs: u32,
    /// Synthetic bold runs: drawn without emboldening.
    pub embolden_skipped: u32,
    /// Fonts krilla could not read: their runs are not drawn.
    pub fonts_failed: u32,
    /// `Paint::Resource` / `Paint::Custom` brushes: not drawn.
    pub brushes_skipped: u32,
    /// Raster images downscaled to the configured print DPI.
    pub images_downscaled: u32,
}

/// A font face, as krilla reads it.
struct FontEntry {
    /// At its default instance.
    font: Font,
    /// A variable font at the other instances runs were shaped at, by their
    /// normalized coordinates.
    instances: FxHashMap<Box<[i16]>, Font>,
    /// By glyph id: the character the cmap maps to it (the lowest code point).
    chars: Vec<Option<char>>,
    /// Secondary code points in the cmap that map to the same glyph id as a
    /// lower code point (avoids re-parsing `skrifa::FontRef` per glyph run).
    alias_cmap: FxHashMap<char, u32>,
    /// The bundled font list bullets are drawn with.
    marker: bool,
}

impl FontEntry {
    fn char(&self, glyph: u32) -> Option<char> {
        self.chars.get(glyph as usize).copied().flatten()
    }
}

fn font_bytes(data: &FontData) -> krilla::Data {
    let bytes: std::sync::Arc<dyn AsRef<[u8]> + Send + Sync> = std::sync::Arc::new(data.data.clone());
    krilla::Data::from(bytes)
}

/// A variable font's axis values (as `font-variation-settings` gives them)
/// at `coords`, the normalized coordinates a run was shaped at.
///
/// A run carries only the normalized coordinates, the ones outlines are
/// interpolated at; krilla takes an instance as axis values and normalizes
/// them itself. Normalizing has no inverse to compute directly: the `avar`
/// table bends each axis, and its version 2 moves an axis by the others. So
/// each value is searched for with the normalization krilla runs (skrifa's,
/// which is also the shaper's): the lowest value whose coordinate reaches
/// the run's. The values normalize to exactly the run's coordinates after
/// one pass over the axes; with `avar` version 2, further passes close in
/// on them.
fn axis_values(font: &skrifa::FontRef, coords: &[i16]) -> Vec<(skrifa::Tag, f32)> {
    use skrifa::MetadataProvider;
    let axes = font.axes();
    let mut values: Vec<(skrifa::Tag, f32)> = axes.iter().map(|a| (a.tag(), a.default_value())).collect();
    let mut at = vec![skrifa::instance::NormalizedCoord::default(); values.len()];
    let target = |i: usize| coords.get(i).copied().unwrap_or(0);
    for _ in 0..4 {
        axes.location_to_slice(&values, &mut at);
        if at.iter().enumerate().all(|(i, c)| c.to_bits() == target(i)) {
            break;
        }
        for (i, axis) in axes.iter().enumerate() {
            if at[i].to_bits() == target(i) {
                continue;
            }
            // In 16.16 steps, the precision axis values are read at.
            let step = |value: f32| value as f64 * 65536.0;
            let (mut low, mut high) = (step(axis.min_value()).floor() as i64, step(axis.max_value()).ceil() as i64);
            while low < high {
                let middle = low + (high - low) / 2;
                values[i].1 = (middle as f64 / 65536.0) as f32;
                axes.location_to_slice(&values, &mut at);
                if at[i].to_bits() >= target(i) {
                    high = middle;
                } else {
                    low = middle + 1;
                }
            }
            values[i].1 = (low as f64 / 65536.0) as f32;
            axes.location_to_slice(&values, &mut at);
        }
    }
    values
}

/// The font at the instance of `coords`.
fn instance(data: &FontData, coords: &[i16]) -> Option<Font> {
    let font = skrifa::FontRef::from_index(data.data.as_ref(), data.index).ok()?;
    let values: Vec<(krilla::text::Tag, f32)> = axis_values(&font, coords)
        .iter()
        .map(|(tag, value)| (krilla::text::Tag::new(&tag.to_be_bytes()), *value))
        .collect();
    Font::new_variable(font_bytes(data), data.index, &values)
}

/// Maximum number of font faces retained in [`PdfCache`].
const MAX_CACHED_FONTS: usize = 128;
/// Maximum number of converted PDF images retained in [`PdfCache`].
const MAX_CACHED_IMAGES: usize = 256;
/// Maximum number of blurred box-shadow images retained in [`PdfCache`].
const MAX_CACHED_SHADOWS: usize = 128;

type ShadowKey = (i64, i64, i64, i64, [u8; 4]);

/// Fonts and images converted for krilla, kept across documents with LRU bounding.
#[derive(Default)]
pub struct PdfCache {
    tick: u64,
    fonts: FxHashMap<(u64, u32), (u64, Option<FontEntry>)>,
    images: FxHashMap<(u64, Option<(u32, u32)>), (u64, Option<krilla::image::Image>)>,
    shadows: FxHashMap<ShadowKey, (u64, Option<(krilla::image::Image, (f64, f64))>)>,
}

impl PdfCache {
    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn evict_lru<K: Eq + std::hash::Hash + Copy, V>(map: &mut FxHashMap<K, (u64, V)>, max: usize) {
        if map.len() < max {
            return;
        }
        let target = max / 2;
        let mut by_age: Vec<(u64, K)> = map.iter().map(|(&k, (t, _))| (*t, k)).collect();
        let drop_count = map.len().saturating_sub(target);
        if drop_count > 0 && drop_count < by_age.len() {
            by_age.select_nth_unstable_by_key(drop_count, |&(t, _)| t);
            for &(_, k) in &by_age[..drop_count] {
                map.remove(&k);
            }
        }
    }

    /// The font of a run shaped at `coords` (a variable font's normalized
    /// coordinates; none or zeros are its default instance), and its face.
    ///
    /// A PDF has no variable fonts: krilla embeds each instance as a font of
    /// its own, with the outlines and advances of that instance. It names
    /// them all after the face, and tags a subset by the glyphs it draws:
    /// two instances that draw the same glyphs in the same order have the
    /// same name (readers tell fonts apart by object, not by name).
    fn font(&mut self, data: &FontData, coords: &[i16]) -> Option<(Font, &FontEntry)> {
        let key = (data.data.id(), data.index);
        let now = self.next_tick();
        if !self.fonts.contains_key(&key) {
            Self::evict_lru(&mut self.fonts, MAX_CACHED_FONTS);
        }
        let slot = self.fonts.entry(key).or_insert_with(|| {
            let font = match Font::new(font_bytes(data), data.index) {
                Some(f) => f,
                None => return (now, None),
            };
            let mut chars = Vec::new();
            let mut alias_cmap = FxHashMap::default();
            use skrifa::MetadataProvider;
            if let Ok(f) = skrifa::FontRef::from_index(data.data.as_ref(), data.index) {
                // Mappings come in code point order.
                for (cp, gid) in f.charmap().mappings() {
                    let (Some(c), glyph) = (char::from_u32(cp), gid.to_u32() as usize) else { continue };
                    if glyph <= usize::from(u16::MAX) {
                        if glyph >= chars.len() {
                            chars.resize(glyph + 1, None);
                        }
                        if let Some(existing) = chars[glyph] {
                            if existing != c {
                                alias_cmap.insert(c, glyph as u32);
                            }
                        } else {
                            chars[glyph] = Some(c);
                        }
                    }
                }
            }
            let marker = data.data.as_ref() == blitz_dom::BULLET_FONT;
            (now, Some(FontEntry { font, instances: FxHashMap::default(), chars, alias_cmap, marker }))
        });
        slot.0 = now;
        let entry = slot.1.as_mut()?;
        let font = if coords.iter().all(|&c| c == 0) {
            entry.font.clone()
        } else if let Some(font) = entry.instances.get(coords) {
            font.clone()
        } else {
            // krilla read the font for its default instance: it reads at any other.
            let font = instance(data, coords).unwrap_or_else(|| entry.font.clone());
            entry.instances.insert(coords.into(), font.clone());
            font
        };
        Some((font, entry))
    }

    fn image(&mut self, brush: &ImageBrush, target: Option<(u32, u32)>) -> Option<krilla::image::Image> {
        let image = &brush.image;
        let key = (image.data.id(), target);
        let now = self.next_tick();
        if !self.images.contains_key(&key) {
            Self::evict_lru(&mut self.images, MAX_CACHED_IMAGES);
        }
        let slot = self.images.entry(key).or_insert_with(|| (now, prepare_image(image, target)));
        slot.0 = now;
        slot.1.clone()
    }

    fn insert_prepared(&mut self, key: (u64, Option<(u32, u32)>), prepared: Option<krilla::image::Image>) {
        let now = self.next_tick();
        if !self.images.contains_key(&key) {
            Self::evict_lru(&mut self.images, MAX_CACHED_IMAGES);
        }
        self.images.insert(key, (now, prepared));
    }
}

fn prepare_image(image: &peniko::ImageData, target: Option<(u32, u32)>) -> Option<krilla::image::Image> {
    let (w, h) = (image.width, image.height);
    if target.is_none() {
        // A JPEG a PDF reader shows as these pixels goes in as the file it is (a
        // `/DCTDecode` stream): a tenth of the bytes, and nothing to deflate.
        if let Some(jpeg) = pyro_raster::jpeg_source(image.data.id()) {
            let jpeg = krilla::image::Image::from_jpeg(krilla::Data::from(jpeg), false).ok();
            if let Some(jpeg) = jpeg.filter(|jpeg| jpeg.size() == (w, h)) {
                return Some(jpeg);
            }
        }
    }
    if let Some((dw, dh)) = target {
        if let Some(jpeg_src) = pyro_raster::jpeg_source(image.data.id()) {
            if let Some(jpeg_bytes) = downscale_jpeg_dct(&jpeg_src, dw, dh, 90) {
                if let Ok(jpeg) = krilla::image::Image::from_jpeg(krilla::Data::from(jpeg_bytes), false) {
                    return Some(jpeg);
                }
            }
        }
    }
    let src = image.data.data();
    let expected = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if w == 0 || h == 0 || src.len() < expected {
        return None;
    }
    let slice = &src[..expected];
    if let Some((dw, dh)) = target {
        let resized = if image.format == ImageFormat::Rgba8 && image.alpha_type == ImageAlphaType::Alpha {
            let img_buf = image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(w, h, slice)?;
            image::imageops::resize(&img_buf, dw, dh, image::imageops::FilterType::Triangle)
        } else {
            let rgba = to_straight_rgba(slice, image.format, image.alpha_type);
            let img_buf = image::RgbaImage::from_raw(w, h, rgba)?;
            image::imageops::resize(&img_buf, dw, dh, image::imageops::FilterType::Triangle)
        };
        if pyro_raster::jpeg_source(image.data.id()).is_some() {
            if let Ok(jpeg_bytes) = encode_jpeg_rgba(resized.as_raw(), dw as usize, dh as usize, 90) {
                if let Ok(jpeg) = krilla::image::Image::from_jpeg(krilla::Data::from(jpeg_bytes), false) {
                    return Some(jpeg);
                }
            }
        }
        let out = krilla::image::Image::from_rgba8(resized.into_raw(), dw, dh);
        out.resolve();
        return Some(out);
    }
    let rgba = to_straight_rgba(slice, image.format, image.alpha_type);
    let out = krilla::image::Image::from_rgba8(rgba, w, h);
    out.resolve();
    Some(out)
}

pub(crate) fn to_straight_rgba(slice: &[u8], format: ImageFormat, alpha_type: ImageAlphaType) -> Vec<u8> {
    let premul = alpha_type == ImageAlphaType::AlphaPremultiplied;
    if format != ImageFormat::Bgra8 && !premul {
        return slice.to_vec();
    }
    let mut rgba = if format == ImageFormat::Bgra8 {
        #[cfg(target_arch = "aarch64")]
        {
            use std::arch::aarch64::{uint8x16x4_t, vld4q_u8, vst4q_u8};
            let len = slice.len();
            let mut out = Vec::with_capacity(len);
            let blocks = len / 64;
            // SAFETY: `blocks * 64 <= len == slice.len()`, `out` has capacity `len`, and every
            // byte in `0..len` is initialized before `out.set_len(len)`.
            unsafe {
                let mut src = slice.as_ptr();
                let mut dst = out.as_mut_ptr();
                for _ in 0..blocks {
                    let bgra = vld4q_u8(src);
                    vst4q_u8(dst, uint8x16x4_t(bgra.2, bgra.1, bgra.0, bgra.3));
                    src = src.add(64);
                    dst = dst.add(64);
                }
                let done = blocks * 64;
                let mut i = done;
                while i + 4 <= len {
                    *dst = *src.add(2);
                    *dst.add(1) = *src.add(1);
                    *dst.add(2) = *src;
                    *dst.add(3) = *src.add(3);
                    src = src.add(4);
                    dst = dst.add(4);
                    i += 4;
                }
                if i < len {
                    std::ptr::copy_nonoverlapping(src, dst, len - i);
                }
                out.set_len(len);
            }
            out
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            let mut out = slice.to_vec();
            for px in out.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            out
        }
    } else {
        slice.to_vec()
    };
    if premul {
        crate::unpremultiply(&mut rgba);
    }
    rgba
}

fn scaling_factors() -> &'static [turbojpeg::ScalingFactor] {
    static FACTORS: std::sync::OnceLock<Vec<turbojpeg::ScalingFactor>> = std::sync::OnceLock::new();
    FACTORS.get_or_init(turbojpeg::Decompressor::supported_scaling_factors)
}

fn downscale_jpeg_dct(jpeg_bytes: &[u8], dw: u32, dh: u32, quality: i32) -> Option<Vec<u8>> {
    use std::cell::RefCell;
    thread_local! {
        static DECOMP: RefCell<Option<turbojpeg::Decompressor>> = const { RefCell::new(None) };
        static COMP: RefCell<Option<turbojpeg::Compressor>> = const { RefCell::new(None) };
    }
    let (sw, sh, rgb) = DECOMP.with(|slot| -> Option<(usize, usize, Vec<u8>)> {
        let mut guard = slot.borrow_mut();
        let decomp = match guard.as_mut() {
            Some(d) => d,
            None => guard.insert(turbojpeg::Decompressor::new().ok()?),
        };
        let header = decomp.read_header(jpeg_bytes).ok()?;
        let mut best_factor = turbojpeg::ScalingFactor::ONE;
        let mut best_area = header.width.saturating_mul(header.height);
        for &factor in scaling_factors() {
            let scaled = header.scaled(factor);
            if scaled.width >= dw as usize && scaled.height >= dh as usize {
                let area = scaled.width.saturating_mul(scaled.height);
                if area < best_area {
                    best_area = area;
                    best_factor = factor;
                }
            }
        }
        decomp.set_scaling_factor(best_factor).ok()?;
        let scaled = header.scaled(best_factor);
        let (sw, sh) = (scaled.width, scaled.height);
        let mut rgb = vec![0u8; sw.checked_mul(sh)?.checked_mul(3)?];
        let img = turbojpeg::Image {
            pixels: rgb.as_mut_slice(),
            width: sw,
            pitch: sw * 3,
            height: sh,
            format: turbojpeg::PixelFormat::RGB,
        };
        decomp.decompress(jpeg_bytes, img).ok()?;
        Some((sw, sh, rgb))
    })?;

    let final_rgb = if sw as u32 == dw && sh as u32 == dh {
        rgb
    } else {
        let rgb_img = image::RgbImage::from_raw(sw as u32, sh as u32, rgb)?;
        image::imageops::resize(&rgb_img, dw, dh, image::imageops::FilterType::CatmullRom).into_raw()
    };

    COMP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let comp = match guard.as_mut() {
            Some(c) => c,
            None => guard.insert(turbojpeg::Compressor::new().ok()?),
        };
        comp.set_quality(quality).ok()?;
        comp.set_subsamp(turbojpeg::Subsamp::Sub2x2).ok()?;
        let img = turbojpeg::Image {
            pixels: final_rgb.as_slice(),
            width: dw as usize,
            pitch: dw as usize * 3,
            height: dh as usize,
            format: turbojpeg::PixelFormat::RGB,
        };
        comp.compress_to_vec(img).ok()
    })
}

fn encode_jpeg_rgba(rgba: &[u8], width: usize, height: usize, quality: i32) -> Result<Vec<u8>, turbojpeg::Error> {
    use std::cell::RefCell;
    thread_local! {
        static COMP: RefCell<Option<turbojpeg::Compressor>> = const { RefCell::new(None) };
    }
    COMP.with(|slot| {
        let mut guard = slot.borrow_mut();
        let comp = match guard.as_mut() {
            Some(c) => c,
            None => guard.insert(turbojpeg::Compressor::new()?),
        };
        comp.set_quality(quality)?;
        comp.set_subsamp(turbojpeg::Subsamp::Sub2x2)?;
        let img =
            turbojpeg::Image { pixels: rgba, width, pitch: width * 4, height, format: turbojpeg::PixelFormat::RGBA };
        comp.compress_to_vec(img)
    })
}

fn target_size(
    image: &peniko::ImageData,
    total: Affine,
    page_scale: f64,
    image_dpi: Option<f64>,
) -> Option<(u32, u32)> {
    let max_dpi = image_dpi?;
    let [a, b, c, d, _, _] = total.as_coeffs();
    let scale_x_pt = a.hypot(b) * page_scale;
    let scale_y_pt = c.hypot(d) * page_scale;
    if scale_x_pt <= 0.0 || scale_y_pt <= 0.0 {
        return None;
    }
    let target_w = ((image.width as f64) * scale_x_pt * max_dpi / 72.0).ceil() as u32;
    let target_h = ((image.height as f64) * scale_y_pt * max_dpi / 72.0).ceil() as u32;
    let dw = target_w.clamp(1, image.width);
    let dh = target_h.clamp(1, image.height);
    if dw >= image.width && dh >= image.height {
        return None;
    }
    // For lossless non-JPEG rasters, only downscale when pixel area shrinks by
    // at least 2x so small resizes don't blur sharp edges and bloat FlateDecode.
    if pyro_raster::jpeg_source(image.data.id()).is_none() {
        let new_area = (dw as u64) * (dh as u64);
        let old_area = (image.width as u64) * (image.height as u64);
        if new_area * 2 > old_area {
            return None;
        }
    }
    Some((dw, dh))
}

fn effective_image_dpi(opt: Option<f64>) -> Option<f64> {
    opt.filter(|&d| d > 0.0 && d.is_finite()).or_else(|| {
        std::env::var("PYRO_PDF_IMAGE_DPI")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|&d| d > 0.0 && d.is_finite())
    })
}

/// Where a page's content goes on paper larger than it (printing with
/// margins or a scale).
#[derive(Clone, Copy, Debug)]
pub struct Placement {
    /// The page box (pt).
    pub paper: (f64, f64),
    /// Top-left corner of the content (pt).
    pub offset: (f64, f64),
    /// Content scale (1 = 100%).
    pub scale: f64,
}

/// What a structure element of the tag tree is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StructKind {
    /// `h1`-`h6`.
    Heading(u8),
    Paragraph,
    /// The link of [`Extras::links`] at this index.
    Link(usize),
}

/// A structure element: its kind and the element it sits in (`None`: the
/// document).
#[derive(Clone, Debug)]
pub struct Struct {
    pub kind: StructKind,
    pub parent: Option<u32>,
}

/// Where a link goes.
#[derive(Clone, Debug)]
pub enum LinkTarget {
    Uri(String),
    /// A point in the document (device px, document coordinates).
    Internal(f64, f64),
}

/// A link: the areas it covers (device px, document coordinates) and its
/// structure element.
#[derive(Clone, Debug)]
pub struct Link {
    pub rects: Vec<Rect>,
    pub target: LinkTarget,
    pub structure: u32,
    /// It covers its border box (else its text, line by line).
    pub boxed: bool,
}

/// What a paper-cut document carries besides its display list and text runs.
#[derive(Clone, Debug, Default)]
pub struct Extras {
    /// Each text run's innermost structure element.
    pub run_struct: Vec<Option<u32>>,
    pub structs: Vec<Struct>,
    pub links: Vec<Link>,
    /// Write a tag tree.
    pub tagged: bool,
    pub lang: Option<String>,
    /// A full slice's height (device px) and the canvas background: pages
    /// cut short (at a break) are filled with it to the slice's height.
    pub slice_height: f64,
    pub canvas: Option<[u8; 4]>,
    /// How much of a page's slice the paper's content box shows (device px).
    /// A page holds whole CSS px, so its last row can be cut by this.
    pub shown_height: f64,
}

type Leaves = Vec<(krilla::tagging::Identifier, Option<u32>)>;

/// Writes `scene` (device px, document coordinates) as a PDF with one page
/// per rectangle of `placed`; `scale` converts device px to points. Without
/// a placement a page is its rectangle's size. `runs`: the text runs painted
/// into `scene`, in paint order.
pub fn write(
    scene: &Scene,
    placed: &[(Rect, Option<Placement>)],
    scale: f64,
    runs: &[blitz_paint::TextRun],
    extras: Option<&Extras>,
    image_dpi: Option<f64>,
    cache: &mut PdfCache,
) -> Result<(Vec<u8>, PdfStats), String> {
    let mut stats = PdfStats::default();
    let image_dpi = effective_image_dpi(image_dpi);
    let recorded = Recorded::new(scene, runs);
    let tagged = extras.is_some_and(|e| e.tagged);
    let mut doc = match extras {
        Some(_) => {
            krilla::Document::new_with(krilla::SerializeSettings { enable_tagging: tagged, ..Default::default() })
        }
        None => krilla::Document::new(),
    };
    let dpr = PX_TO_PT / scale;
    let mut leaves: Leaves = Vec::new();
    let pages: Vec<Rect> = placed.iter().map(|&(page, _)| page).collect();
    // Prepare unique uncached images in parallel before replaying pages.
    if !placed.is_empty() {
        let mut page_scales: Vec<f64> = Vec::new();
        for &(_, placement) in placed {
            let ps = match placement {
                Some(p) => scale * p.scale,
                None => scale,
            };
            if !page_scales.iter().any(|&s| (s - ps).abs() < 1e-12) {
                page_scales.push(ps);
            }
        }
        let mut seen: rustc_hash::FxHashSet<(u64, Option<(u32, u32)>)> = rustc_hash::FxHashSet::default();
        let mut jobs: Vec<((u64, Option<(u32, u32)>), &peniko::ImageData)> = Vec::new();
        for cmd in &scene.commands {
            if let RenderCommand::Fill(c) = cmd {
                if let Paint::Image(img) = &c.brush {
                    let bt = c.brush_transform.unwrap_or(Affine::IDENTITY);
                    let total = c.transform * bt;
                    for &ps in &page_scales {
                        let target = target_size(&img.image, total, ps, image_dpi);
                        let key = (img.image.data.id(), target);
                        if !cache.images.contains_key(&key) && seen.insert(key) {
                            jobs.push((key, &img.image));
                        }
                    }
                }
            }
        }
        let heavy_work =
            jobs.iter().any(|(key, data)| key.1.is_some() || pyro_raster::jpeg_source(data.data.id()).is_none());
        if jobs.len() >= 2 && heavy_work {
            let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(jobs.len());
            let next = std::sync::atomic::AtomicUsize::new(0);
            let results: Vec<std::sync::Mutex<Vec<((u64, Option<(u32, u32)>), Option<krilla::image::Image>)>>> =
                (0..workers).map(|_| std::sync::Mutex::new(Vec::new())).collect();
            let jobs_ref = &jobs;
            let next_ref = &next;
            let tasks: Vec<_> = results
                .iter()
                .map(|slot| {
                    move || {
                        let mut local = Vec::new();
                        loop {
                            let idx = next_ref.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            if idx >= jobs_ref.len() {
                                break;
                            }
                            let (key, data) = jobs_ref[idx];
                            local.push((key, prepare_image(data, key.1)));
                        }
                        *slot.lock().unwrap_or_else(|e| e.into_inner()) = local;
                    }
                })
                .collect();
            crate::compare::run_parallel(tasks);
            for slot in results {
                for (key, img) in slot.into_inner().unwrap_or_else(|e| e.into_inner()) {
                    cache.insert_prepared(key, img);
                }
            }
        }
    }
    let y_sorted = pages.windows(2).all(|w| w[0].y0 <= w[1].y0 && w[0].y1 <= w[1].y1);
    // For multi-page documents, spatially bucket commands into page Y-intervals
    // in a single O(Commands) pass instead of replaying every command on every page.
    let spatial = (placed.len() > 1).then(|| bucket_commands(scene, &pages, extras, &recorded, dpr));
    let link_buckets = extras.filter(|ex| !ex.links.is_empty() && placed.len() > 1).map(|ex| {
        let mut buckets: Vec<Vec<usize>> = (0..pages.len()).map(|_| Vec::new()).collect();
        for (li, link) in ex.links.iter().enumerate() {
            let mut y0 = f64::INFINITY;
            let mut y1 = f64::NEG_INFINITY;
            for r in &link.rects {
                y0 = y0.min(r.y0);
                y1 = y1.max(r.y1);
            }
            if !(y0 < y1) {
                continue;
            }
            if y_sorted {
                let start = pages.partition_point(|p| p.y1 <= y0);
                for (p_idx, page) in pages.iter().enumerate().skip(start) {
                    if page.y0 >= y1 {
                        break;
                    }
                    buckets[p_idx].push(li);
                }
            } else {
                for (p_idx, page) in pages.iter().enumerate() {
                    if y1 > page.y0 && y0 < page.y1 {
                        buckets[p_idx].push(li);
                    }
                }
            }
        }
        buckets
    });
    for (page_idx, (page, placement)) in placed.iter().enumerate() {
        let placement = *placement;
        let (w, h) = match placement {
            Some(p) => (p.paper.0 as f32, p.paper.1 as f32),
            None => ((page.width() * scale) as f32, (page.height() * scale) as f32),
        };
        let settings = PageSettings::from_wh(w.max(1.0), h.max(1.0)).ok_or("bad page size")?;
        let mut p = doc.start_page_with(settings);
        let mut s = p.surface();
        let scale = match placement {
            Some(p) => {
                s.push_transform(&Transform::from_translate(p.offset.0 as f32, p.offset.1 as f32));
                scale * p.scale
            }
            None => scale,
        };
        s.push_transform(&Transform::from_scale(scale as f32, scale as f32));
        s.push_transform(&Transform::from_translate(-page.x0 as f32, -page.y0 as f32));
        if let Some(ex) = extras {
            fill_short_page(&mut s, *page, ex);
        }
        // What the paper's content box shows of the page.
        let shown = match extras {
            Some(ex) => Rect::new(page.x0, page.y0, page.x1, page.y1.min(page.y0 + ex.shown_height)),
            None => *page,
        };
        if let Some(clip) = rect_path(shown) {
            s.push_clip_path(&clip, &FillRule::NonZero);
        }
        let mut replay = Replay {
            s: &mut s,
            page: *page,
            cache,
            stats: &mut stats,
            layers: Vec::new(),
            extras,
            recorded: &recorded,
            dpr,
            page_scale: scale,
            image_dpi,
            glyph_runs: 0,
            leaves: if tagged { Some(&mut leaves) } else { None },
            glyph_buf: Vec::new(),
            text_buf: String::new(),
            ranges_buf: Vec::new(),
        };
        match &spatial {
            Some((buckets, glyph_run_idx, cmd_bounds)) => {
                replay.run_indexed(scene, &buckets[page_idx], glyph_run_idx, cmd_bounds)
            }
            None => replay.run(scene),
        }
        s.pop();
        s.pop();
        s.pop();
        if placement.is_some() {
            s.pop();
        }
        s.finish();
        if let Some(ex) = extras {
            // `scale` already includes the placement's scale.
            let offset = placement.map_or((0.0, 0.0), |p| p.offset);
            let mut emit_link = |link: &Link| {
                let Some(annotation) = link_annotation(link, *page, shown, &pages, y_sorted, offset, scale) else {
                    return;
                };
                stats.links += 1;
                if tagged {
                    leaves.push((p.add_tagged_annotation(annotation), Some(link.structure)));
                } else {
                    p.add_annotation(annotation);
                }
            };
            match &link_buckets {
                Some(buckets) => {
                    for &li in &buckets[page_idx] {
                        emit_link(&ex.links[li]);
                    }
                }
                None => {
                    for link in &ex.links {
                        emit_link(link);
                    }
                }
            }
        }
        p.finish();
    }
    if let (true, Some(ex)) = (tagged, extras) {
        doc.set_tag_tree(tag_tree(ex, leaves));
    }
    let bytes = doc.finish().map_err(|e| format!("krilla: {e:?}"))?;
    Ok((bytes, stats))
}

/// A page cut short at a break: the rest of the slice in the canvas color.
fn fill_short_page(s: &mut Surface<'_>, page: Rect, ex: &Extras) {
    let Some(color) = ex.canvas else { return };
    if page.height() >= ex.slice_height - 0.5 {
        return;
    }
    let Some(rest) = rect_path(Rect::new(page.x0, page.y1, page.x1, page.y0 + ex.slice_height)) else { return };
    s.set_stroke(None);
    s.set_fill(Some(KFill {
        paint: rgb::Color::new(color[0], color[1], color[2]).into(),
        opacity: norm(color[3] as f32 / 255.0),
        rule: FillRule::NonZero,
    }));
    s.draw_path(&rest);
}

/// `link`'s annotation on `page`, of what `shown` shows of it (`None`: it is
/// not on it). `offset` and `content_scale` place the page's content on paper
/// (pt).
fn link_annotation(
    link: &Link,
    page: Rect,
    shown: Rect,
    pages: &[Rect],
    y_sorted: bool,
    offset: (f64, f64),
    content_scale: f64,
) -> Option<krilla::annotation::Annotation> {
    use krilla::annotation::{Annotation, LinkAnnotation, Target};
    let rects: Vec<KRect> = link
        .rects
        .iter()
        .filter_map(|r| {
            let r = r.intersect(shown);
            if r.width() <= 0.0 || r.height() <= 0.0 {
                return None;
            }
            let x = |v: f64| ((v - page.x0) * content_scale + offset.0) as f32;
            let y = |v: f64| ((v - page.y0) * content_scale + offset.1) as f32;
            KRect::from_ltrb(x(r.x0), y(r.y0), x(r.x1), y(r.y1))
        })
        .collect();
    if rects.is_empty() {
        return None;
    }
    let target = match &link.target {
        LinkTarget::Uri(uri) => Target::Action(krilla::action::LinkAction::new(uri.clone()).into()),
        LinkTarget::Internal(x, y) => {
            // A target in a margin dropped at a cut is at the next page's top.
            let i = if y_sorted {
                let idx = pages.partition_point(|p| p.y1 <= *y);
                (idx < pages.len()).then_some(idx)?
            } else {
                pages.iter().position(|p| *y < p.y1)?
            };
            let px = (x - pages[i].x0).max(0.0) * content_scale + offset.0;
            let py = (y - pages[i].y0).max(0.0) * content_scale + offset.1;
            let dest = krilla::destination::XyzDestination::new(i, KPoint::from_xy(px as f32, py as f32));
            Target::Destination(krilla::destination::Destination::Xyz(dest))
        }
    };
    // One area: its rect, as Chrome writes them; several (a link wrapping
    // across lines): quad points.
    let annotation = match rects.as_slice() {
        [rect] => LinkAnnotation::new(*rect, target),
        _ => LinkAnnotation::new_with_quad_points(rects.into_iter().map(Quadrilateral::from).collect(), target),
    };
    Some(Annotation::new_link(annotation, None))
}

/// The tag tree of `ex`'s structure elements holding `leaves` (marked
/// content and annotations, in reading order). Structure elements come in
/// the order their first content does; text outside any is grouped in
/// `NonStruct` elements, as Chrome does.
fn tag_tree(ex: &Extras, leaves: Leaves) -> krilla::tagging::TagTree {
    use krilla::tagging::{Identifier, Node, Tag, TagGroup, TagKind, TagTree};
    enum Child {
        Leaf(Identifier),
        Struct(u32),
        Loose(Vec<Identifier>),
    }
    fn place(s: u32, ex: &Extras, placed: &mut [bool], children: &mut [Vec<Child>], root: &mut Vec<Child>) {
        let i = s as usize;
        if placed[i] {
            return;
        }
        placed[i] = true;
        match ex.structs[i].parent {
            Some(parent) => {
                blitz_dom::util::ensure_stack(|| place(parent, ex, placed, children, root));
                children[parent as usize].push(Child::Struct(s));
            }
            None => root.push(Child::Struct(s)),
        }
    }
    fn build(child: Child, ex: &Extras, children: &mut Vec<Vec<Child>>) -> Node {
        match child {
            Child::Leaf(id) => id.into(),
            Child::Loose(ids) => {
                TagGroup::with_children(Tag::NonStruct, ids.into_iter().map(Node::from).collect()).into()
            }
            Child::Struct(s) => {
                let kind: TagKind = match ex.structs[s as usize].kind {
                    StructKind::Heading(level) => {
                        let level =
                            std::num::NonZeroU16::new(level.clamp(1, 6) as u16).unwrap_or(std::num::NonZeroU16::MIN);
                        Tag::Hn(level, None).into()
                    }
                    StructKind::Paragraph => Tag::P.into(),
                    StructKind::Link(_) => Tag::Link.into(),
                };
                let kids = std::mem::take(&mut children[s as usize]);
                let nodes =
                    kids.into_iter().map(|c| blitz_dom::util::ensure_stack(|| build(c, ex, children))).collect();
                TagGroup::with_children(kind, nodes).into()
            }
        }
    }
    let n = ex.structs.len();
    let mut children: Vec<Vec<Child>> = (0..n).map(|_| Vec::new()).collect();
    let mut placed = vec![false; n];
    let mut root: Vec<Child> = Vec::new();
    for (id, s) in leaves {
        match s.filter(|&s| (s as usize) < n) {
            Some(s) => {
                place(s, ex, &mut placed, &mut children, &mut root);
                children[s as usize].push(Child::Leaf(id));
            }
            None => match root.last_mut() {
                Some(Child::Loose(ids)) => ids.push(id),
                _ => root.push(Child::Loose(vec![id])),
            },
        }
    }
    let mut tree = TagTree::new().with_lang(ex.lang.clone());
    for child in root {
        tree.push(build(child, ex, &mut children));
    }
    tree
}

enum Layer {
    Clip { path: Option<Path>, rule: FillRule },
    Group { path: Option<Path>, rule: FillRule, alpha: f32, blend: krilla::blend::BlendMode },
}

/// A layer of the display list; pushed to krilla only once something is
/// drawn inside it on this page (most layers of a long document are on
/// other pages).
struct Pending {
    layer: Layer,
    /// Surface pushes made for it (`None`: not pushed yet).
    pushed: Option<u32>,
    /// What this and the layers under it let through.
    clip: Rect,
}

struct Replay<'a, 'b> {
    s: &'a mut Surface<'b>,
    page: Rect,
    cache: &'a mut PdfCache,
    stats: &'a mut PdfStats,
    layers: Vec<Pending>,
    /// Paper cuts: links and structure.
    extras: Option<&'a Extras>,
    recorded: &'a Recorded<'a>,
    /// Device px per CSS px.
    dpr: f64,
    /// Effective points per device px on the current page.
    page_scale: f64,
    /// Optional maximum image resolution in DPI for downscaling.
    image_dpi: Option<f64>,
    /// Glyph run commands met so far (an index of `recorded.run_of`).
    glyph_runs: usize,
    /// Tagged content written, with its structure element.
    leaves: Option<&'a mut Leaves>,
    /// Scratch buffers reused across glyph runs on this page.
    glyph_buf: Vec<KrillaGlyph>,
    text_buf: String,
    ranges_buf: Vec<std::ops::Range<usize>>,
}

/// The text runs Blitz painted ([`blitz_paint::paint_scene_recording_text`])
/// behind a scene's glyph runs.
struct Recorded<'a> {
    scene: &'a Scene,
    runs: &'a [blitz_paint::TextRun],
    /// For each glyph run command of the scene, in order: the run it draws.
    run_of: Vec<Option<usize>>,
    /// [`Recorded::learned`].
    learned: std::cell::OnceCell<FxHashMap<(u64, u32, u32), Box<str>>>,
}

impl<'a> Recorded<'a> {
    fn new(scene: &'a Scene, runs: &'a [blitz_paint::TextRun]) -> Recorded<'a> {
        let mut run_of = Vec::with_capacity(runs.len());
        let mut next = 0;
        for c in glyph_runs(scene) {
            // Runs are recorded in paint order; glyph runs Blitz's text
            // painting did not draw (custom widgets) match none.
            let matched = runs.get(next).is_some_and(|r| {
                r.glyphs == c.glyphs.len()
                    && r.fingerprint == blitz_paint::glyphs_fingerprint(c.glyphs.iter().map(|g| (g.id, g.x, g.y)))
            });
            run_of.push(matched.then_some(next));
            next += usize::from(matched);
        }
        Recorded { scene, runs, run_of, learned: Default::default() }
    }

    /// Glyphs alone in their cluster in a recorded run (font data id, face
    /// index, glyph id) to the text the first of them stands for: what a
    /// glyph the cmap does not reach stands for in a run painted without its
    /// source text. Made when first needed.
    fn learned(&self) -> &FxHashMap<(u64, u32, u32), Box<str>> {
        self.learned.get_or_init(|| {
            let mut learned = FxHashMap::default();
            for (c, run) in glyph_runs(self.scene).zip(&self.run_of) {
                let Some(r) = run.and_then(|i| self.runs.get(i)).filter(|r| !r.text.is_empty()) else { continue };
                for (i, g) in c.glyphs.iter().enumerate() {
                    let range = &r.glyph_text[i];
                    let alone = (i == 0 || r.glyph_text[i - 1] != *range) && r.glyph_text.get(i + 1) != Some(range);
                    let text = r.text.get(range.start as usize..range.end as usize).unwrap_or_default();
                    if alone && !text.is_empty() {
                        learned.entry((c.font_data.data.id(), c.font_data.index, g.id)).or_insert_with(|| text.into());
                    }
                }
            }
            learned
        })
    }
}

fn glyph_runs(scene: &Scene) -> impl Iterator<Item = &anyrender::recording::GlyphRunCommand> {
    scene.commands.iter().filter_map(|c| match c {
        RenderCommand::GlyphRun(c) => Some(c),
        _ => None,
    })
}

/// The text each glyph of `shown` stands for: ranges of the returned string.
///
/// With the run's source text, a glyph stands for the characters of the
/// cluster it was shaped from: glyphs that OpenType features substituted
/// (tabular figures, case-sensitive forms, small caps) and ligatures extract
/// as those characters. A glyph the font's cmap maps its character to keeps
/// the cmap's lowest code point, as in Chrome's ToUnicode (krilla maps a
/// glyph to the first text it is written with: a no-break space written
/// first would be the text of every space); so does a space the font drew
/// with another space's glyph. A cluster of several glyphs splits into one
/// character per glyph when the cmap maps each to its glyph (a base and a
/// mark with no precomposed glyph); otherwise its first glyph gets all of
/// its text (krilla writes it as ActualText).
///
/// Without source text a glyph stands for its cmap character, else for what
/// the same glyph stands for in the recorded runs ([`Recorded::learned`]).
fn glyph_texts_into(
    c: &anyrender::recording::GlyphRunCommand,
    shown: Option<&[usize]>,
    source: Option<&blitz_paint::TextRun>,
    entry: &FontEntry,
    recorded: &Recorded,
    text: &mut String,
    ranges: &mut Vec<std::ops::Range<usize>>,
) {
    text.clear();
    ranges.clear();
    let push = |text: &mut String, s: &str| {
        let start = text.len();
        text.push_str(s);
        start..text.len()
    };
    let fallback = |text: &mut String, glyph: u32| match entry.char(glyph) {
        Some(ch) => push(text, ch.encode_utf8(&mut [0; 4])),
        None => {
            let learned = recorded.learned().get(&(c.font_data.data.id(), c.font_data.index, glyph));
            push(text, learned.map_or("", |t| t))
        }
    };
    let Some(r) = source else {
        match shown {
            Some(shown) => ranges.extend(shown.iter().map(|&i| fallback(text, c.glyphs[i].id))),
            None => ranges.extend(c.glyphs.iter().map(|g| fallback(text, g.id))),
        }
        return;
    };
    text.push_str(&r.text);
    // The cmap character `glyph` stands for in place of `ch`, if any.
    let as_cmap = |ch: char, glyph: u32| {
        let own = entry.char(glyph)?;
        if own == ch {
            return Some(own);
        }
        let mapped = entry.alias_cmap.get(&ch).copied() == Some(glyph);
        (mapped || (ch.is_whitespace() && own.is_whitespace())).then_some(own)
    };
    let n = c.glyphs.len();
    ranges.reserve(n);
    let mut i = 0;
    while i < n {
        let cluster = r.glyph_text[i].start as usize..r.glyph_text[i].end as usize;
        let mut end = i + 1;
        while end < n && r.glyph_text[end] == r.glyph_text[i] {
            end += 1;
        }
        let glyphs = &c.glyphs[i..end];
        let cluster_text = r.text.get(cluster.clone()).unwrap_or_default();
        let mut one = cluster_text.chars();
        if let ([g], Some(ch), None) = (glyphs, one.next(), one.next()) {
            // One glyph for one character: most text.
            ranges.push(match as_cmap(ch, g.id) {
                Some(own) if own != ch => push(text, own.encode_utf8(&mut [0; 4])),
                _ => cluster,
            });
            i = end;
            continue;
        }
        let chars: Vec<(usize, char)> = cluster_text.char_indices().collect();
        // One character per glyph, each the font's own.
        let own: Option<Vec<char>> = (chars.len() == glyphs.len())
            .then(|| glyphs.iter().zip(&chars).map(|(g, &(_, ch))| as_cmap(ch, g.id)).collect())
            .flatten();
        if chars.is_empty() {
            ranges.extend(glyphs.iter().map(|g| fallback(text, g.id)));
        } else if let Some(own) = own {
            for (k, (&(at, ch), own)) in chars.iter().zip(own).enumerate() {
                if own == ch {
                    let to = chars.get(k + 1).map_or(cluster.end, |&(next, _)| cluster.start + next);
                    ranges.push(cluster.start + at..to);
                } else {
                    ranges.push(push(text, own.encode_utf8(&mut [0; 4])));
                }
            }
        } else {
            ranges.extend(glyphs.iter().map(|_| cluster.clone()));
        }
        i = end;
    }
    if let Some(shown) = shown {
        let filtered: Vec<_> = shown.iter().map(|&idx| ranges[idx].clone()).collect();
        *ranges = filtered;
    }
}

struct BucketLayer {
    cmd_idx: usize,
    clip: Rect,
    pushed_pages: Vec<usize>,
    pushed_set: Option<rustc_hash::FxHashSet<usize>>,
}

impl BucketLayer {
    fn ensure_pushed(&mut self, page_idx: usize, bucket: &mut Vec<usize>) {
        let already = match &mut self.pushed_set {
            Some(set) => !set.insert(page_idx),
            None => {
                if self.pushed_pages.contains(&page_idx) {
                    true
                } else {
                    if self.pushed_pages.len() >= 8 {
                        let mut set: rustc_hash::FxHashSet<usize> = self.pushed_pages.iter().copied().collect();
                        set.insert(page_idx);
                        self.pushed_set = Some(set);
                    }
                    false
                }
            }
        };
        if !already {
            self.pushed_pages.push(page_idx);
            bucket.push(self.cmd_idx);
        }
    }
}

/// Spatially buckets `scene.commands` into per-page index lists in a single
/// O(Commands) pass so multi-page PDF replay only touches commands whose
/// bounding boxes intersect each page (plus their enclosing layer pushes/pops).
fn bucket_commands(
    scene: &Scene,
    pages: &[Rect],
    extras: Option<&Extras>,
    recorded: &Recorded<'_>,
    dpr: f64,
) -> (Vec<Vec<usize>>, Vec<u32>, Vec<Rect>) {
    let cmds = &scene.commands;
    let mut buckets: Vec<Vec<usize>> = (0..pages.len()).map(|_| Vec::new()).collect();
    let mut glyph_run_idx: Vec<u32> = vec![0; cmds.len()];
    let mut cmd_bounds: Vec<Rect> = vec![Rect::ZERO; cmds.len()];
    let mut layers: Vec<BucketLayer> = Vec::new();
    let mut glyph_runs: u32 = 0;

    // Pages in standard PDF output are monotonically ordered in Y and non-overlapping.
    let y_sorted = pages.windows(2).all(|w| w[0].y0 <= w[1].y0 && w[0].y1 <= w[1].y1);
    let max_y = pages.iter().map(|p| p.y1).fold(f64::NEG_INFINITY, f64::max);
    let min_y = pages.iter().map(|p| p.y0).fold(f64::INFINITY, f64::min);

    let mut matching_pages = Vec::new();
    let mut i = 0;
    while i < cmds.len() {
        let cmd_idx = i;
        let cmd = &cmds[i];
        i += 1;

        let mut emit_for_bounds = |bounds: Rect, buckets: &mut [Vec<usize>], layers: &mut [BucketLayer]| {
            let clipped = match layers.last() {
                Some(top) => bounds.intersect(top.clip),
                None => bounds,
            };
            if clipped.width() <= 0.0 || clipped.height() <= 0.0 {
                return;
            }
            if clipped.y1 <= min_y || clipped.y0 >= max_y {
                return;
            }
            matching_pages.clear();
            if y_sorted {
                // First page whose `y1 > clipped.y0`.
                let start = pages.partition_point(|p| p.y1 <= clipped.y0);
                for (p_idx, page) in pages.iter().enumerate().skip(start) {
                    if page.y0 >= clipped.y1 {
                        break;
                    }
                    if clipped.x1 > page.x0 && clipped.x0 < page.x1 {
                        matching_pages.push(p_idx);
                    }
                }
            } else {
                for (p_idx, page) in pages.iter().enumerate() {
                    if clipped.x1 > page.x0
                        && clipped.x0 < page.x1
                        && clipped.y1 > page.y0
                        && clipped.y0 < page.y1
                    {
                        matching_pages.push(p_idx);
                    }
                }
            }
            for &p_idx in &matching_pages {
                let bucket = &mut buckets[p_idx];
                for layer in layers.iter_mut() {
                    layer.ensure_pushed(p_idx, bucket);
                }
                bucket.push(cmd_idx);
            }
        };

        // Inset box-shadow 4-command pattern.
        if let (
            RenderCommand::Fill(f),
            Some(RenderCommand::PushLayer(l)),
            Some(RenderCommand::BoxShadow(b)),
            Some(RenderCommand::PopLayer),
        ) = (cmd, cmds.get(i), cmds.get(i + 1), cmds.get(i + 2))
        {
            if l.blend.compose == peniko::Compose::DestOut {
                i += 3;
                let fb = f.transform.transform_rect_bbox(f.shape.bounding_box());
                let bb = b.transform.transform_rect_bbox(b.rect);
                emit_for_bounds(fb.union(bb), &mut buckets, &mut layers);
                continue;
            }
        }

        match cmd {
            RenderCommand::PushClipLayer(c) => {
                let local = c.transform.transform_rect_bbox(c.clip.bounding_box());
                cmd_bounds[cmd_idx] = local;
                let clip = match layers.last() {
                    Some(top) => top.clip.intersect(local),
                    None => local,
                };
                layers.push(BucketLayer { cmd_idx, clip, pushed_pages: Vec::new(), pushed_set: None });
            }
            RenderCommand::PushLayer(c) if c.blend.compose == peniko::Compose::DestIn => {
                let mut depth = 1;
                while depth > 0 && i < cmds.len() {
                    match &cmds[i] {
                        RenderCommand::PushLayer(_) | RenderCommand::PushClipLayer(_) => depth += 1,
                        RenderCommand::PopLayer => depth -= 1,
                        RenderCommand::GlyphRun(_) => glyph_runs += 1,
                        _ => {}
                    }
                    i += 1;
                }
            }
            RenderCommand::PushLayer(c) => {
                let local = c.transform.transform_rect_bbox(c.clip.bounding_box());
                cmd_bounds[cmd_idx] = local;
                let clip = match layers.last() {
                    Some(top) => top.clip.intersect(local),
                    None => local,
                };
                layers.push(BucketLayer { cmd_idx, clip, pushed_pages: Vec::new(), pushed_set: None });
            }
            RenderCommand::PopLayer => {
                if let Some(layer) = layers.pop() {
                    for p_idx in layer.pushed_pages {
                        buckets[p_idx].push(cmd_idx);
                    }
                }
            }
            RenderCommand::Fill(c) => {
                let bbox = fast_rect(&c.shape).unwrap_or_else(|| c.shape.bounding_box());
                let bounds = c.transform.transform_rect_bbox(bbox);
                emit_for_bounds(bounds, &mut buckets, &mut layers);
            }
            RenderCommand::Stroke(c) => {
                let bounds = c.transform.transform_rect_bbox(c.shape.bounding_box().inflate(c.style.width, c.style.width));
                emit_for_bounds(bounds, &mut buckets, &mut layers);
            }
            RenderCommand::GlyphRun(c) => {
                glyph_run_idx[cmd_idx] = glyph_runs;
                let source = recorded.run_of.get(glyph_runs as usize).copied().flatten();
                glyph_runs += 1;
                if c.glyphs.is_empty() {
                    continue;
                }
                let bounds = match extras.and(source).and_then(|idx| recorded.runs.get(idx)) {
                    Some(r) => r.bounds.inflate(-0.5, 0.5 - r.bounds.height() / 2.0),
                    None => {
                        let size = c.font_size as f64;
                        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
                        for g in &c.glyphs {
                            x0 = x0.min(g.x as f64);
                            y0 = y0.min(g.y as f64);
                            x1 = x1.max(g.x as f64);
                            y1 = y1.max(g.y as f64);
                        }
                        c.transform.transform_rect_bbox(Rect::new(x0 - size, y0 - size * 1.5, x1 + size * 2.0, y1 + size))
                    }
                };
                emit_for_bounds(bounds, &mut buckets, &mut layers);
            }
            RenderCommand::BoxShadow(c) => {
                let bounds = if shadows_enabled() {
                    let sigma = c.std_dev / 2.0 * dpr;
                    c.transform.transform_rect_bbox(c.rect.inflate(sigma * 3.0, sigma * 3.0))
                } else {
                    c.transform.transform_rect_bbox(c.rect.inflate(c.radius, c.radius))
                };
                cmd_bounds[cmd_idx] = bounds;
                emit_for_bounds(bounds, &mut buckets, &mut layers);
            }
        }
    }
    (buckets, glyph_run_idx, cmd_bounds)
}

impl Replay<'_, '_> {
    fn run_indexed(&mut self, scene: &Scene, indices: &[usize], glyph_run_idx: &[u32], cmd_bounds: &[Rect]) {
        let cmds = &scene.commands;
        for &cmd_idx in indices {
            let cmd = &cmds[cmd_idx];
            let next_i = cmd_idx + 1;
            if let (
                RenderCommand::Fill(f),
                Some(RenderCommand::PushLayer(l)),
                Some(RenderCommand::BoxShadow(b)),
                Some(RenderCommand::PopLayer),
            ) = (cmd, cmds.get(next_i), cmds.get(next_i + 1), cmds.get(next_i + 2))
            {
                if l.blend.compose == peniko::Compose::DestOut {
                    let mut path = f.shape.clone();
                    path.apply_affine(f.transform);
                    let mut hole = kurbo::RoundedRect::from_rect(b.rect, b.radius).to_path(0.1);
                    hole.apply_affine(b.transform);
                    path.extend(hole);
                    if !self.visible(path.bounding_box()) {
                        continue;
                    }
                    if b.std_dev > 0.5 {
                        self.stats.box_shadows_skipped += 1;
                    }
                    self.stats.inset_shadows += 1;
                    self.fill(&path, Affine::IDENTITY, Fill::EvenOdd, &f.brush, f.brush_transform);
                    continue;
                }
            }
            match cmd {
                RenderCommand::PushClipLayer(c) => {
                    let clip = self.clip_with(cmd_bounds[cmd_idx]);
                    self.layers.push(Pending {
                        layer: Layer::Clip { path: to_path(&c.clip, c.transform), rule: rule(c.fill) },
                        pushed: None,
                        clip,
                    })
                }
                RenderCommand::PushLayer(c) => {
                    if c.filter.is_some() || c.backdrop_filter.is_some() {
                        self.stats.filters_skipped += 1;
                    }
                    if c.blend.compose != peniko::Compose::SrcOver {
                        self.stats.compose_skipped += 1;
                    }
                    let clip = self.clip_with(cmd_bounds[cmd_idx]);
                    self.layers.push(Pending {
                        clip,
                        layer: Layer::Group {
                            path: to_path(&c.clip, c.transform),
                            rule: rule(c.fill),
                            alpha: c.alpha,
                            blend: blend(c.blend.mix),
                        },
                        pushed: None,
                    })
                }
                RenderCommand::PopLayer => {
                    if let Some(Pending { pushed: Some(n), .. }) = self.layers.pop() {
                        for _ in 0..n {
                            self.s.pop();
                        }
                    }
                }
                RenderCommand::Fill(c) => {
                    // `bucket_commands` already intersected this command's bounds with `self.page`.
                    if matches!(&c.brush, Paint::Solid(col) if col.components[3] == 0.0) {
                        self.stats.degenerate_skipped += 1;
                        continue;
                    }
                    let area = match fast_rect(&c.shape) {
                        Some(r) => r.width() * r.height(),
                        None => c.shape.area().abs(),
                    };
                    if area < 1e-3 {
                        self.stats.degenerate_skipped += 1;
                        continue;
                    }
                    self.stats.fills += 1;
                    self.fill(&c.shape, c.transform, c.fill, &c.brush, c.brush_transform);
                }
                RenderCommand::Stroke(c) => {
                    let Some(paint) = self.paint(&c.brush, c.brush_transform) else { continue };
                    let Some(path) = to_path(&c.shape, Affine::IDENTITY) else { continue };
                    self.stats.strokes += 1;
                    self.flush();
                    let stroke = KStroke { opacity: paint.1, ..stroke(&c.style, paint.0) };
                    self.with_transform(c.transform, |s| {
                        s.set_fill(None);
                        s.set_stroke(Some(stroke));
                        s.draw_path(&path);
                        s.set_stroke(None);
                    });
                }
                RenderCommand::GlyphRun(c) => {
                    let source = self.recorded.run_of.get(glyph_run_idx[cmd_idx] as usize).copied().flatten();
                    if c.glyphs.is_empty() {
                        continue;
                    }
                    self.glyph_run(c, source);
                }
                RenderCommand::BoxShadow(c) => {
                    if shadows_enabled() {
                        let reach = cmd_bounds[cmd_idx];
                        if !self.visible(reach) {
                            continue;
                        }
                        if covered(&cmds[next_i..], reach.intersect(self.page)) {
                            self.stats.box_shadows_covered += 1;
                            continue;
                        }
                        let sigma = c.std_dev / 2.0 * self.dpr;
                        self.box_shadow(c, sigma);
                    } else if self.visible(cmd_bounds[cmd_idx]) {
                        self.stats.box_shadows_skipped += 1;
                    }
                }
            }
        }
        while let Some(p) = self.layers.pop() {
            for _ in 0..p.pushed.unwrap_or(0) {
                self.s.pop();
            }
        }
    }

    fn run(&mut self, scene: &Scene) {
        let cmds = &scene.commands;
        let mut i = 0;
        while i < cmds.len() {
            let cmd = &cmds[i];
            i += 1;
            // Blitz's inset box-shadow: fill the box, then knock the shadow's
            // hole out with a `DestOut` layer. PDF has no destination-out;
            // the same pixels are one even-odd fill of box minus hole (the
            // blur is dropped).
            if let (
                RenderCommand::Fill(f),
                Some(RenderCommand::PushLayer(l)),
                Some(RenderCommand::BoxShadow(b)),
                Some(RenderCommand::PopLayer),
            ) = (cmd, cmds.get(i), cmds.get(i + 1), cmds.get(i + 2))
            {
                if l.blend.compose == peniko::Compose::DestOut {
                    i += 3;
                    let mut path = f.shape.clone();
                    path.apply_affine(f.transform);
                    let mut hole = kurbo::RoundedRect::from_rect(b.rect, b.radius).to_path(0.1);
                    hole.apply_affine(b.transform);
                    path.extend(hole);
                    if !self.visible(path.bounding_box()) {
                        continue;
                    }
                    if b.std_dev > 0.5 {
                        self.stats.box_shadows_skipped += 1;
                    }
                    self.stats.inset_shadows += 1;
                    self.fill(&path, Affine::IDENTITY, Fill::EvenOdd, &f.brush, f.brush_transform);
                    continue;
                }
            }
            match cmd {
                RenderCommand::PushClipLayer(c) => {
                    let clip = self.clip_with(c.transform.transform_rect_bbox(c.clip.bounding_box()));
                    self.layers.push(Pending {
                        layer: Layer::Clip { path: to_path(&c.clip, c.transform), rule: rule(c.fill) },
                        pushed: None,
                        clip,
                    })
                }
                // A mask or a clip path of several shapes (CSS masks, SVG
                // `<mask>` and `<clipPath>`): a `DestIn` layer multiplies what its
                // isolated parent layer drew by its alpha. PDF has no
                // destination-in, and drawn as a group the layer would paint
                // over what it masks, so it is left out: the content stays
                // unmasked.
                RenderCommand::PushLayer(c) if c.blend.compose == peniko::Compose::DestIn => {
                    self.stats.compose_skipped += 1;
                    let mut depth = 1;
                    while depth > 0 && i < cmds.len() {
                        match &cmds[i] {
                            RenderCommand::PushLayer(_) | RenderCommand::PushClipLayer(_) => depth += 1,
                            RenderCommand::PopLayer => depth -= 1,
                            // Recorded text runs are matched to glyph runs by their order.
                            RenderCommand::GlyphRun(_) => self.glyph_runs += 1,
                            _ => {}
                        }
                        i += 1;
                    }
                }
                RenderCommand::PushLayer(c) => {
                    if c.filter.is_some() || c.backdrop_filter.is_some() {
                        self.stats.filters_skipped += 1;
                    }
                    if c.blend.compose != peniko::Compose::SrcOver {
                        self.stats.compose_skipped += 1;
                    }
                    let clip = self.clip_with(c.transform.transform_rect_bbox(c.clip.bounding_box()));
                    self.layers.push(Pending {
                        clip,
                        layer: Layer::Group {
                            path: to_path(&c.clip, c.transform),
                            rule: rule(c.fill),
                            alpha: c.alpha,
                            blend: blend(c.blend.mix),
                        },
                        pushed: None,
                    })
                }
                RenderCommand::PopLayer => {
                    if let Some(Pending { pushed: Some(n), .. }) = self.layers.pop() {
                        for _ in 0..n {
                            self.s.pop();
                        }
                    }
                }
                RenderCommand::Fill(c) => {
                    let rect = fast_rect(&c.shape);
                    let bbox = rect.unwrap_or_else(|| c.shape.bounding_box());
                    if !self.visible(c.transform.transform_rect_bbox(bbox)) {
                        continue;
                    }
                    // Zero-area shapes (the ring of a zero-width border) and
                    // invisible colors: a PDF rasterizer paints every pixel a
                    // fill touches, so these would show as hairlines.
                    if matches!(&c.brush, Paint::Solid(col) if col.components[3] == 0.0)
                        || rect.map_or_else(|| c.shape.area().abs(), |r| r.width() * r.height()) < 1e-3
                    {
                        self.stats.degenerate_skipped += 1;
                        continue;
                    }
                    self.stats.fills += 1;
                    self.fill(&c.shape, c.transform, c.fill, &c.brush, c.brush_transform);
                }
                RenderCommand::Stroke(c) => {
                    let bounds = c.shape.bounding_box().inflate(c.style.width, c.style.width);
                    if !self.visible(c.transform.transform_rect_bbox(bounds)) {
                        continue;
                    }
                    let Some(paint) = self.paint(&c.brush, c.brush_transform) else { continue };
                    let Some(path) = to_path(&c.shape, Affine::IDENTITY) else { continue };
                    self.stats.strokes += 1;
                    self.flush();
                    let stroke = KStroke { opacity: paint.1, ..stroke(&c.style, paint.0) };
                    self.with_transform(c.transform, |s| {
                        s.set_fill(None);
                        s.set_stroke(Some(stroke));
                        s.draw_path(&path);
                        s.set_stroke(None);
                    });
                }
                RenderCommand::GlyphRun(c) => {
                    let source = self.recorded.run_of.get(self.glyph_runs).copied().flatten();
                    self.glyph_runs += 1;
                    if c.glyphs.is_empty() {
                        continue;
                    }
                    let size = c.font_size as f64;
                    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
                    for g in &c.glyphs {
                        x0 = x0.min(g.x as f64);
                        y0 = y0.min(g.y as f64);
                        x1 = x1.max(g.x as f64);
                        y1 = y1.max(g.y as f64);
                    }
                    let bounds = Rect::new(x0 - size, y0 - size * 1.5, x1 + size * 2.0, y1 + size);
                    // Paper cuts: a recorded run's middle. A line on the next page
                    // (cuts are at line tops, and a content area can start above
                    // its line box) is not written on this one.
                    let bounds = match self.extras.and(source).and_then(|i| self.recorded.runs.get(i)) {
                        Some(r) => r.bounds.inflate(-0.5, 0.5 - r.bounds.height() / 2.0),
                        None => c.transform.transform_rect_bbox(bounds),
                    };
                    if !self.visible(bounds) {
                        continue;
                    }
                    self.glyph_run(c, source);
                }
                RenderCommand::BoxShadow(c) => {
                    if shadows_enabled() {
                        // Chrome's blur: a Gaussian of standard deviation blur / 2.
                        let sigma = c.std_dev / 2.0 * self.dpr;
                        let reach = c.transform.transform_rect_bbox(c.rect.inflate(sigma * 3.0, sigma * 3.0));
                        if !self.visible(reach) {
                            continue;
                        }
                        // The element's own opaque background is painted right
                        // after its shadows: what of the shadow it covers on
                        // this page (a page box's shadow on its own page) is
                        // not drawn.
                        if covered(&cmds[i..], reach.intersect(self.page)) {
                            self.stats.box_shadows_covered += 1;
                            continue;
                        }
                        self.box_shadow(c, sigma);
                    } else if self.visible(c.transform.transform_rect_bbox(c.rect.inflate(c.radius, c.radius))) {
                        self.stats.box_shadows_skipped += 1;
                    }
                }
            }
        }
        while let Some(p) = self.layers.pop() {
            for _ in 0..p.pushed.unwrap_or(0) {
                self.s.pop();
            }
        }
    }

    /// A blurred outset box shadow: its rounded rectangle blurred by `sigma`
    /// (device px) into an image's alpha, drawn in the shadow's color.
    fn box_shadow(&mut self, c: &anyrender::recording::BoxShadowCommand, sigma: f64) {
        let color = c.brush.to_rgba8();
        if color.a == 0 {
            return;
        }
        if sigma < 0.25 {
            let path = kurbo::RoundedRect::from_rect(c.rect, c.radius).to_path(0.1);
            self.stats.box_shadows += 1;
            self.fill(&path, c.transform, Fill::NonZero, &Paint::Solid(c.brush), None);
            return;
        }
        // Only the part on this page (a page-sized shadow crossing pages
        // becomes one image per page).
        let limit = c.transform.inverse().transform_rect_bbox(self.page.inflate(1.0, 1.0));
        let rgba = [color.r, color.g, color.b, color.a];
        let full_area = c.rect.inflate(sigma * 3.0, sigma * 3.0);
        let unclipped = sigma.is_finite()
            && full_area.width() > 0.0
            && full_area.height() > 0.0
            && limit.x0 <= full_area.x0
            && limit.y0 <= full_area.y0
            && limit.x1 >= full_area.x1
            && limit.y1 >= full_area.y1;
        let Some((image, area)) = (if unclipped {
            let q = |v: f64| (v * 256.0).round() as i64;
            let key: ShadowKey = (q(c.rect.width()), q(c.rect.height()), q(c.radius), q(sigma), rgba);
            let now = self.cache.next_tick();
            if !self.cache.shadows.contains_key(&key) {
                PdfCache::evict_lru(&mut self.cache.shadows, MAX_CACHED_SHADOWS);
            }
            let slot = self.cache.shadows.entry(key).or_insert_with(|| {
                let local_rect = Rect::new(0.0, 0.0, c.rect.width(), c.rect.height());
                let local_limit = local_rect.inflate(sigma * 3.0 + 1.0, sigma * 3.0 + 1.0);
                let built = shadow_image(local_rect, c.radius, sigma, rgba, local_limit)
                    .map(|(img, a)| (img, (a.width(), a.height())));
                (now, built)
            });
            slot.0 = now;
            slot.1.as_ref().map(|(img, (aw, ah))| {
                (img.clone(), Rect::new(full_area.x0, full_area.y0, full_area.x0 + *aw, full_area.y0 + *ah))
            })
        } else {
            shadow_image(c.rect, c.radius, sigma, rgba, limit)
        }) else {
            return;
        };
        let Some(size) = Size::from_wh(area.width() as f32, area.height() as f32) else { return };
        self.stats.box_shadows += 1;
        self.flush();
        self.with_transform(c.transform * Affine::translate((area.x0, area.y0)), |s| s.draw_image(image, size));
    }

    /// What the current layers let through, also clipped by `bounds`.
    fn clip_with(&self, bounds: Rect) -> Rect {
        self.layers.last().map_or(bounds, |l| l.clip.intersect(bounds))
    }

    /// Whether no glyph of a run can be clipped, which most runs show at the cost
    /// of one rectangle instead of one per glyph.
    fn run_all_shown(&self, c: &anyrender::recording::GlyphRunCommand) -> bool {
        let size = c.font_size as f64;
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for g in &c.glyphs {
            x0 = x0.min(g.x as f64);
            x1 = x1.max(g.x as f64);
            y0 = y0.min(g.y as f64);
            y1 = y1.max(g.y as f64);
        }
        let run = c.transform.transform_rect_bbox(Rect::new(x0, y0 - size, x1 + size, y1 + size * 0.3));
        run.x0 >= self.page.x0
            && run.x1 <= self.page.x1
            && self.layers.last().is_none_or(|l| {
                run.x0 >= l.clip.x0 && run.x1 <= l.clip.x1 && run.y0 >= l.clip.y0 && run.y1 <= l.clip.y1
            })
    }

    /// The glyphs of a run a paper-cut page writes. Chrome's PDF has no clipped
    /// text: Skia's PDF device skips a glyph outside the clip's bounds (the page's
    /// sides or an overflow clip), so it is not extracted either. The page's top
    /// and bottom are not looked at: a line's place on a page is decided for the
    /// whole run.
    fn glyphs_shown(&self, c: &anyrender::recording::GlyphRunCommand) -> Vec<usize> {
        let size = c.font_size as f64;
        let clip = self.layers.last().map(|l| l.clip);
        let (left, right) =
            clip.map_or((self.page.x0, self.page.x1), |l| (self.page.x0.max(l.x0), self.page.x1.min(l.x1)));
        let (top, bottom) = clip.map_or((f64::MIN, f64::MAX), |l| (l.y0, l.y1));
        let inside = |glyph: Rect| glyph.x0 < right && left < glyph.x1 && glyph.y0 < bottom && top < glyph.y1;
        let edges = |i: usize| {
            let g = &c.glyphs[i];
            let (x, y) = (g.x as f64, g.y as f64);
            let end = c.glyphs.get(i + 1).map_or(x + size * 0.6, |n| (n.x as f64).max(x));
            Rect::new(x, y - size, end, y + size * 0.3)
        };
        let all = 0..c.glyphs.len();
        let [a, b, skew, d, e, f] = c.transform.as_coeffs();
        // Text is hardly ever rotated: no corners to work out per glyph.
        if b == 0.0 && skew == 0.0 && a > 0.0 && d > 0.0 {
            all.filter(|&i| {
                let r = edges(i);
                inside(Rect::new(a * r.x0 + e, d * r.y0 + f, a * r.x1 + e, d * r.y1 + f))
            })
            .collect()
        } else {
            all.filter(|&i| inside(c.transform.transform_rect_bbox(edges(i)))).collect()
        }
    }

    fn visible(&mut self, bounds: Rect) -> bool {
        let hit = bounds.x1 >= self.page.x0
            && bounds.x0 <= self.page.x1
            && bounds.y1 >= self.page.y0
            && bounds.y0 <= self.page.y1;
        if !hit {
            self.stats.culled += 1;
        }
        hit
    }

    /// Pushes the layers nothing was drawn in yet.
    fn flush(&mut self) {
        for p in self.layers.iter_mut().filter(|p| p.pushed.is_none()) {
            let mut n = 0;
            match &p.layer {
                Layer::Clip { path, rule } => {
                    // An empty clip clips everything: a zero-size rect.
                    let empty = path.is_none().then(|| rect_path(Rect::new(0.0, 0.0, 0.0, 0.0))).flatten();
                    if let Some(path) = path.as_ref().or(empty.as_ref()) {
                        self.s.push_clip_path(path, rule);
                        n += 1;
                    }
                }
                Layer::Group { path, rule, alpha, blend } => {
                    if let Some(path) = path {
                        self.s.push_clip_path(path, rule);
                        n += 1;
                    }
                    if *blend != krilla::blend::BlendMode::Normal {
                        self.s.push_blend_mode(*blend);
                        n += 1;
                    }
                    if *alpha < 1.0 {
                        self.s.push_opacity(NormalizedF32::new(alpha.max(0.0)).unwrap_or(NormalizedF32::ZERO));
                        n += 1;
                    }
                }
            }
            p.pushed = Some(n);
        }
    }

    fn with_transform(&mut self, t: Affine, f: impl FnOnce(&mut Surface<'_>)) {
        if t == Affine::IDENTITY {
            f(self.s);
        } else {
            self.s.push_transform(&transform(t));
            f(self.s);
            self.s.pop();
        }
    }

    /// The brush as a krilla paint and its opacity.
    fn paint(
        &mut self,
        brush: &Paint,
        brush_transform: Option<Affine>,
    ) -> Option<(krilla::paint::Paint, NormalizedF32)> {
        match brush {
            Paint::Solid(c) => {
                let c = c.to_rgba8();
                Some((rgb::Color::new(c.r, c.g, c.b).into(), norm(c.a as f32 / 255.0)))
            }
            Paint::Gradient(g) => Some((gradient(g, brush_transform.unwrap_or(Affine::IDENTITY)), NormalizedF32::ONE)),
            _ => {
                self.stats.brushes_skipped += 1;
                None
            }
        }
    }

    fn fill(&mut self, shape: &BezPath, t: Affine, fill: Fill, brush: &Paint, brush_transform: Option<Affine>) {
        if let Paint::Image(img) = brush {
            let Some(path) = to_path(shape, Affine::IDENTITY) else { return };
            let bt = brush_transform.unwrap_or(Affine::IDENTITY);
            let target = target_size(&img.image, t * bt, self.page_scale, self.image_dpi);
            let Some(image) = self.cache.image(img, target) else {
                self.stats.brushes_skipped += 1;
                return;
            };
            if target.is_some() {
                self.stats.images_downscaled += 1;
            }
            self.stats.images += 1;
            self.flush();
            let (w, h) = (img.image.width as f64, img.image.height as f64);
            // Tiles of a repeated image covering the shape (in image space).
            let tiles = {
                let area = bt.inverse().transform_rect_bbox(shape.bounding_box());
                let range = |repeat: bool, lo: f64, hi: f64, step: f64| {
                    if repeat && step > 0.0 {
                        ((lo / step).floor() as i64, ((hi / step).ceil() as i64).max((lo / step).floor() as i64 + 1))
                    } else {
                        (0, 1)
                    }
                };
                let (xs, xe) = range(img.sampler.x_extend == Extend::Repeat, area.x0, area.x1, w);
                let (ys, ye) = range(img.sampler.y_extend == Extend::Repeat, area.y0, area.y1, h);
                let mut tiles = Vec::new();
                'outer: for ty in ys..ye {
                    for tx in xs..xe {
                        tiles.push((tx as f64 * w, ty as f64 * h));
                        if tiles.len() >= 2000 {
                            break 'outer;
                        }
                    }
                }
                tiles
            };
            let alpha = img.sampler.alpha;
            self.with_transform(t, |s| {
                s.push_clip_path(&path, &rule(fill));
                s.push_transform(&transform(bt));
                if alpha < 1.0 {
                    s.push_opacity(norm(alpha));
                }
                let size = Size::from_wh(w as f32, h as f32);
                for (x, y) in tiles {
                    s.push_transform(&Transform::from_translate(x as f32, y as f32));
                    if let Some(size) = size {
                        s.draw_image(image.clone(), size);
                    }
                    s.pop();
                }
                if alpha < 1.0 {
                    s.pop();
                }
                s.pop();
                s.pop();
            });
            return;
        }
        let Some(path) = to_path(shape, Affine::IDENTITY) else { return };
        let Some((paint, opacity)) = self.paint(brush, brush_transform) else { return };
        self.flush();
        self.with_transform(t, |s| {
            s.set_stroke(None);
            s.set_fill(Some(KFill { paint, opacity, rule: rule(fill) }));
            s.draw_path(&path);
        });
    }

    fn glyph_run(&mut self, c: &anyrender::recording::GlyphRunCommand, source: Option<usize>) {
        if c.normalized_coords.iter().any(|&c| c != 0) {
            self.stats.variable_runs += 1;
        }
        let embolden_w = (c.embolden.x.abs().max(c.embolden.y.abs()) * 2.0) as f32;
        if embolden_w > 0.0 && !matches!(c.style, Style::Fill(_)) {
            self.stats.embolden_skipped += 1;
        }
        // Clipped glyphs and outlined bullets: only a paper-cut page.
        let paper_cut = self.extras.is_some();
        let shown_vec: Option<Vec<usize>> =
            if paper_cut && !self.run_all_shown(c) { Some(self.glyphs_shown(c)) } else { None };
        let first = match &shown_vec {
            Some(v) => match v.first() {
                Some(&f) => f,
                None => return,
            },
            None => {
                if c.glyphs.is_empty() {
                    return;
                }
                0
            }
        };
        let Some((paint, opacity)) = self.paint(&c.brush, None) else { return };
        let opacity = norm(opacity.get() * c.brush_alpha);
        let Some((font, entry)) = self.cache.font(&c.font_data, &c.normalized_coords) else {
            self.stats.fonts_failed += 1;
            return;
        };
        // Chrome draws bullets (disc, circle, square, disclosure) as shapes,
        // which are not text in the PDF. Here they are glyphs of the marker
        // font, drawn as outlines.
        let outlined = paper_cut && entry.marker;
        let size = c.font_size;
        let (gx, gy) = (c.glyphs[first].x, c.glyphs[first].y);
        let ex = self.extras;
        let run = source.and_then(|i| self.recorded.runs.get(i)).filter(|r| !r.text.is_empty());
        if run.is_some() {
            self.stats.runs_with_source += 1;
        }
        glyph_texts_into(
            c,
            shown_vec.as_deref(),
            run,
            entry,
            self.recorded,
            &mut self.text_buf,
            &mut self.ranges_buf,
        );
        self.glyph_buf.clear();
        match &shown_vec {
            Some(shown) => {
                self.glyph_buf.reserve(shown.len());
                for (at, (&i, range)) in shown.iter().zip(self.ranges_buf.drain(..)).enumerate() {
                    let g = &c.glyphs[i];
                    if range.is_empty() {
                        self.stats.glyphs_without_text += 1;
                    }
                    let advance = shown.get(at + 1).map_or(0.0, |&n| c.glyphs[n].x - g.x);
                    self.glyph_buf.push(KrillaGlyph::new(
                        GlyphId::new(g.id),
                        advance / size,
                        0.0,
                        -(g.y - gy) / size,
                        0.0,
                        range,
                        None,
                    ));
                }
            }
            None => {
                let n = c.glyphs.len();
                self.glyph_buf.reserve(n);
                for (at, (g, range)) in c.glyphs.iter().zip(self.ranges_buf.drain(..)).enumerate() {
                    if range.is_empty() {
                        self.stats.glyphs_without_text += 1;
                    }
                    let advance = if at + 1 < n { c.glyphs[at + 1].x - g.x } else { 0.0 };
                    self.glyph_buf.push(KrillaGlyph::new(
                        GlyphId::new(g.id),
                        advance / size,
                        0.0,
                        -(g.y - gy) / size,
                        0.0,
                        range,
                        None,
                    ));
                }
            }
        }
        let structure = source.and_then(|i| ex?.run_struct.get(i).copied().flatten());
        self.stats.glyph_runs += 1;
        self.stats.glyphs += self.glyph_buf.len() as u32;
        self.flush();
        let style = c.style.clone();
        let glyph_transform = c.glyph_transform;
        let mut leaves = self.leaves.take();
        let glyphs = std::mem::take(&mut self.glyph_buf);
        let text = std::mem::take(&mut self.text_buf);
        self.with_transform(c.transform, |s| {
            let span = krilla::tagging::ContentTag::Span(krilla::tagging::SpanTag::empty());
            let tag = leaves.as_deref_mut().map(|l| (l, s.start_tagged(span)));
            match &style {
                Style::Fill(f) => {
                    if embolden_w > 0.0 {
                        s.set_fill(Some(KFill { paint: paint.clone(), opacity, rule: rule(*f) }));
                        s.set_stroke(Some(KStroke {
                            paint,
                            width: embolden_w,
                            miter_limit: 4.0,
                            line_cap: LineCap::Butt,
                            line_join: LineJoin::Round,
                            opacity,
                            dash: None,
                        }));
                    } else {
                        s.set_stroke(None);
                        s.set_fill(Some(KFill { paint, opacity, rule: rule(*f) }));
                    }
                }
                Style::Stroke(st) => {
                    s.set_fill(None);
                    s.set_stroke(Some(KStroke { opacity, ..stroke(st, paint) }));
                }
            }
            match glyph_transform {
                // Per-glyph transform (synthetic italic): one glyph at a time.
                Some(gt) => {
                    for (at, kg) in glyphs.iter().enumerate() {
                        let idx = shown_vec.as_deref().map_or(at, |v| v[at]);
                        let g = &c.glyphs[idx];
                        s.push_transform(&transform(Affine::translate((g.x as f64, g.y as f64)) * gt));
                        let one = KrillaGlyph { y_offset: 0.0, ..kg.clone() };
                        s.draw_glyphs(KPoint::from_xy(0.0, 0.0), &[one], font.clone(), &text, size, outlined);
                        s.pop();
                    }
                }
                None => s.draw_glyphs(KPoint::from_xy(gx, gy), &glyphs, font, &text, size, outlined),
            }
            s.set_stroke(None);
            if let Some((leaves, id)) = tag {
                s.end_tagged();
                leaves.push((id, structure));
            }
        });
        self.glyph_buf = glyphs;
        self.text_buf = text;
        self.leaves = leaves;
    }
}

/// Whether `area` (device px) is under the opaque rectangular fill that
/// follows the box shadows at the start of `next` (an element paints its
/// outset shadows, then its background; a shadow clipped to outside the box
/// is in a layer, and the layer comes first).
fn covered(next: &[RenderCommand], area: Rect) -> bool {
    let Some(RenderCommand::Fill(f)) = next.iter().find(|c| !matches!(c, RenderCommand::BoxShadow(_))) else {
        return false;
    };
    let opaque = matches!(&f.brush, Paint::Solid(c) if c.components[3] >= 1.0);
    if !opaque || area.width() <= 0.0 || area.height() <= 0.0 {
        return false;
    }
    // Only an axis-aligned rectangle: its bounding box is what it covers.
    let b = f.shape.bounding_box();
    let corners = f.shape.elements().iter().all(|el| match el {
        PathEl::MoveTo(p) | PathEl::LineTo(p) => (p.x == b.x0 || p.x == b.x1) && (p.y == b.y0 || p.y == b.y1),
        PathEl::ClosePath => true,
        _ => false,
    });
    let [sx, ky, kx, sy, _, _] = f.transform.as_coeffs();
    if !corners || ky != 0.0 || kx != 0.0 || sx <= 0.0 || sy <= 0.0 {
        return false;
    }
    let cover = f.transform.transform_rect_bbox(b);
    cover.x0 <= area.x0 && cover.y0 <= area.y0 && cover.x1 >= area.x1 && cover.y1 >= area.y1
}

/// A shadow's alpha as an image: color channels constant, drawn with
/// interpolation so the low-resolution mask stays smooth.
#[derive(Clone, Hash)]
struct ShadowImage {
    rgb: std::sync::Arc<Vec<u8>>,
    alpha: std::sync::Arc<Vec<u8>>,
    size: (u32, u32),
}

impl CustomImage for ShadowImage {
    fn color_channel(&self) -> &[u8] {
        &self.rgb
    }
    fn alpha_channel(&self) -> Option<&[u8]> {
        Some(&self.alpha)
    }
    fn bits_per_component(&self) -> BitsPerComponent {
        BitsPerComponent::Eight
    }
    fn size(&self) -> (u32, u32) {
        self.size
    }
    fn icc_profile(&self) -> Option<&[u8]> {
        None
    }
    fn color_space(&self) -> ImageColorspace {
        ImageColorspace::Rgb
    }
}

/// The rounded rectangle `rect` (radius `radius`) blurred by a Gaussian of
/// standard deviation `sigma`, as an image and the area it covers (both in
/// the shadow's coordinates). The shape is sampled at three cells per sigma
/// (at most 512 cells a side), then blurred with a separable kernel.
fn shadow_image(
    rect: Rect,
    radius: f64,
    sigma: f64,
    color: [u8; 4],
    limit: Rect,
) -> Option<(krilla::image::Image, Rect)> {
    let (image, area) = shadow_mask(rect, radius, sigma, color, limit)?;
    Some((krilla::image::Image::from_custom(image, true).ok()?, area))
}

/// Whether blurred outset box shadows are drawn (`PYRO_PDF_SHADOWS=0`
/// skips them, counted in [`PdfStats::box_shadows_skipped`], as before).
fn shadows_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("PYRO_PDF_SHADOWS").map_or(true, |v| v != "0"))
}

/// [`shadow_image`]'s pixels: straight (not premultiplied) alpha over a
/// constant color, for the part of the blur inside `limit`.
fn shadow_mask(rect: Rect, radius: f64, sigma: f64, color: [u8; 4], limit: Rect) -> Option<(ShadowImage, Rect)> {
    let area = rect.inflate(sigma * 3.0, sigma * 3.0).intersect(limit);
    if !(area.width() > 0.0 && area.height() > 0.0 && sigma.is_finite()) {
        return None;
    }
    let cell = (sigma / 3.0).max(0.5).max(area.width().max(area.height()) / 512.0);
    let (w, h) = ((area.width() / cell).ceil() as usize, (area.height() / cell).ceil() as usize);
    let area = Rect::new(area.x0, area.y0, area.x0 + w as f64 * cell, area.y0 + h as f64 * cell);
    let r = radius.clamp(0.0, rect.width().min(rect.height()) / 2.0);
    let (cx, cy) = (rect.center().x, rect.center().y);
    let (hw, hh) = (rect.width() / 2.0 - r, rect.height() / 2.0 - r);
    // Coverage of each cell, from the shape's signed distance.
    let mut cov = vec![0f32; w * h];
    for y in 0..h {
        let py = area.y0 + (y as f64 + 0.5) * cell;
        for x in 0..w {
            let px = area.x0 + (x as f64 + 0.5) * cell;
            let (dx, dy) = ((px - cx).abs() - hw, (py - cy).abs() - hh);
            let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
            let d = outside + dx.max(dy).min(0.0) - r;
            cov[y * w + x] = (0.5 - d / cell).clamp(0.0, 1.0) as f32;
        }
    }
    let s = sigma / cell;
    let half = (s * 3.0).ceil() as isize;
    let half_u = half as usize;
    let mut kernel: Vec<f32> = (-half..=half).map(|i| (-(i as f64).powi(2) / (2.0 * s * s)).exp() as f32).collect();
    let total: f32 = kernel.iter().sum();
    for k in &mut kernel {
        *k /= total;
    }
    // Horizontal pass (row-major contiguous, splitting bounds-check-free interior from edges).
    let mut tmp = vec![0f32; w * h];
    let interior_end = w.saturating_sub(half_u);
    for y in 0..h {
        let src = &cov[y * w..(y + 1) * w];
        let dst = &mut tmp[y * w..(y + 1) * w];
        let left_end = half_u.min(w);
        for x in 0..left_end {
            let mut acc = 0.0f32;
            for (k, &weight) in kernel.iter().enumerate() {
                let j = x as isize + k as isize - half;
                if j >= 0 && (j as usize) < w {
                    acc += src[j as usize] * weight;
                }
            }
            dst[x] = acc;
        }
        if half_u < interior_end {
            for x in half_u..interior_end {
                let win = &src[x - half_u..x - half_u + kernel.len()];
                let mut acc = 0.0f32;
                for (&v, &weight) in win.iter().zip(&kernel) {
                    acc += v * weight;
                }
                dst[x] = acc;
            }
        }
        for x in interior_end.max(left_end)..w {
            let mut acc = 0.0f32;
            for (k, &weight) in kernel.iter().enumerate() {
                let j = x as isize + k as isize - half;
                if j >= 0 && (j as usize) < w {
                    acc += src[j as usize] * weight;
                }
            }
            dst[x] = acc;
        }
    }
    // Vertical pass: outer y, inner k, innermost contiguous x (cache-friendly + SIMD auto-vectorized).
    cov.fill(0.0);
    for y in 0..h {
        let dst = &mut cov[y * w..(y + 1) * w];
        for (k, &weight) in kernel.iter().enumerate() {
            let sy = y as isize + k as isize - half;
            if sy >= 0 && (sy as usize) < h {
                let src = &tmp[sy as usize * w..(sy as usize + 1) * w];
                for (d, &v) in dst.iter_mut().zip(src) {
                    *d += v * weight;
                }
            }
        }
    }
    let a = color[3] as f32;
    let alpha: Vec<u8> = cov.iter().map(|&v| (v * a).round().clamp(0.0, 255.0) as u8).collect();
    let mut rgb = Vec::with_capacity(w * h * 3);
    let c3 = [color[0], color[1], color[2]];
    for _ in 0..w * h {
        rgb.extend_from_slice(&c3);
    }
    Some((ShadowImage { rgb: rgb.into(), alpha: alpha.into(), size: (w as u32, h as u32) }, area))
}

fn norm(v: f32) -> NormalizedF32 {
    NormalizedF32::new(v.clamp(0.0, 1.0)).unwrap_or(NormalizedF32::ONE)
}

fn rule(f: Fill) -> FillRule {
    match f {
        Fill::NonZero => FillRule::NonZero,
        Fill::EvenOdd => FillRule::EvenOdd,
    }
}

fn transform(a: Affine) -> Transform {
    let [sx, ky, kx, sy, tx, ty] = a.as_coeffs();
    Transform::from_row(sx as f32, ky as f32, kx as f32, sy as f32, tx as f32, ty as f32)
}

fn rect_path(r: Rect) -> Option<Path> {
    let mut b = PathBuilder::new();
    b.push_rect(krilla::geom::Rect::from_ltrb(
        r.x0 as f32,
        r.y0 as f32,
        r.x1.max(r.x0 + 0.001) as f32,
        r.y1.max(r.y0 + 0.001) as f32,
    )?);
    b.finish()
}

/// Fast-path detector for a 4-corner axis-aligned rectangle `BezPath`
/// (`[MoveTo, LineTo, LineTo, LineTo, ClosePath]`), avoiding general segment
/// integration / `bounding_box` / `PathEl` dispatch on ~90% of CSS fills.
#[inline]
fn fast_rect(p: &BezPath) -> Option<Rect> {
    let els = p.elements();
    if els.len() != 5 {
        return None;
    }
    if let (
        PathEl::MoveTo(a),
        PathEl::LineTo(b),
        PathEl::LineTo(c),
        PathEl::LineTo(d),
        PathEl::ClosePath,
    ) = (els[0], els[1], els[2], els[3], els[4])
    {
        if (a.y == b.y && b.x == c.x && c.y == d.y && d.x == a.x)
            || (a.x == b.x && b.y == c.y && c.x == d.x && d.y == a.y)
        {
            return Some(Rect::new(a.x.min(c.x), a.y.min(c.y), a.x.max(c.x), a.y.max(c.y)));
        }
    }
    None
}

fn to_path(p: &BezPath, t: Affine) -> Option<Path> {
    let mut b = PathBuilder::new();
    let id = t == Affine::IDENTITY;
    if id {
        if let Some(r) = fast_rect(p) {
            if let Some(kr) = krilla::geom::Rect::from_ltrb(r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32) {
                b.push_rect(kr);
                return b.finish();
            }
        }
    }
    let pt = |p: kurbo::Point| {
        let p = if id { p } else { t * p };
        (p.x as f32, p.y as f32)
    };
    for el in p.elements() {
        match *el {
            PathEl::MoveTo(p) => {
                let (x, y) = pt(p);
                b.move_to(x, y)
            }
            PathEl::LineTo(p) => {
                let (x, y) = pt(p);
                b.line_to(x, y)
            }
            PathEl::QuadTo(p1, p) => {
                let ((x1, y1), (x, y)) = (pt(p1), pt(p));
                b.quad_to(x1, y1, x, y)
            }
            PathEl::CurveTo(p1, p2, p) => {
                let ((x1, y1), (x2, y2), (x, y)) = (pt(p1), pt(p2), pt(p));
                b.cubic_to(x1, y1, x2, y2, x, y)
            }
            PathEl::ClosePath => b.close(),
        }
    }
    b.finish()
}

fn stroke(st: &kurbo::Stroke, paint: krilla::paint::Paint) -> KStroke {
    KStroke {
        paint,
        width: st.width as f32,
        miter_limit: st.miter_limit as f32,
        line_cap: match st.start_cap {
            kurbo::Cap::Butt => LineCap::Butt,
            kurbo::Cap::Round => LineCap::Round,
            kurbo::Cap::Square => LineCap::Square,
        },
        line_join: match st.join {
            kurbo::Join::Bevel => LineJoin::Bevel,
            kurbo::Join::Miter => LineJoin::Miter,
            kurbo::Join::Round => LineJoin::Round,
        },
        opacity: NormalizedF32::ONE,
        dash: (!st.dash_pattern.is_empty()).then(|| StrokeDash {
            array: st.dash_pattern.iter().map(|d| *d as f32).collect(),
            offset: st.dash_offset as f32,
        }),
    }
}

fn blend(mix: Mix) -> krilla::blend::BlendMode {
    use krilla::blend::BlendMode as B;
    #[allow(deprecated)]
    match mix {
        Mix::Multiply => B::Multiply,
        Mix::Screen => B::Screen,
        Mix::Overlay => B::Overlay,
        Mix::Darken => B::Darken,
        Mix::Lighten => B::Lighten,
        Mix::ColorDodge => B::ColorDodge,
        Mix::ColorBurn => B::ColorBurn,
        Mix::HardLight => B::HardLight,
        Mix::SoftLight => B::SoftLight,
        Mix::Difference => B::Difference,
        Mix::Exclusion => B::Exclusion,
        Mix::Hue => B::Hue,
        Mix::Saturation => B::Saturation,
        Mix::Color => B::Color,
        Mix::Luminosity => B::Luminosity,
        _ => B::Normal,
    }
}

fn gradient(g: &Gradient, bt: Affine) -> krilla::paint::Paint {
    let stops: Vec<Stop> = g
        .stops
        .iter()
        .map(|s| {
            let c: AlphaColor<Srgb> = s.color.to_alpha_color();
            let c = c.to_rgba8();
            Stop {
                offset: norm(s.offset),
                color: rgb::Color::new(c.r, c.g, c.b).into(),
                opacity: norm(c.a as f32 / 255.0),
            }
        })
        .collect();
    let spread_method = match g.extend {
        Extend::Pad => SpreadMethod::Pad,
        Extend::Repeat => SpreadMethod::Repeat,
        Extend::Reflect => SpreadMethod::Reflect,
    };
    let transform = transform(bt);
    match g.kind {
        GradientKind::Linear(l) => LinearGradient {
            x1: l.start.x as f32,
            y1: l.start.y as f32,
            x2: l.end.x as f32,
            y2: l.end.y as f32,
            transform,
            spread_method,
            stops,
            anti_alias: true,
        }
        .into(),
        GradientKind::Radial(r) => RadialGradient {
            fx: r.start_center.x as f32,
            fy: r.start_center.y as f32,
            fr: r.start_radius,
            cx: r.end_center.x as f32,
            cy: r.end_center.y as f32,
            cr: r.end_radius,
            transform,
            spread_method,
            stops,
            anti_alias: true,
        }
        .into(),
        GradientKind::Sweep(s) => SweepGradient {
            cx: s.center.x as f32,
            cy: s.center.y as f32,
            start_angle: s.start_angle.to_degrees(),
            end_angle: s.end_angle.to_degrees(),
            transform,
            spread_method,
            stops,
            anti_alias: true,
        }
        .into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_masks_are_straight_alpha_and_limited_to_the_page() {
        // A 50% black shadow: full coverage well inside the shape keeps
        // alpha 128 over color 0 (straight alpha, nothing premultiplied).
        let rect = Rect::new(0.0, 0.0, 400.0, 400.0);
        let (img, area) = shadow_mask(rect, 0.0, 4.0, [10, 20, 30, 128], Rect::new(-1e9, -1e9, 1e9, 1e9)).unwrap();
        let (w, h) = img.size;
        let center = (h / 2 * w + w / 2) as usize;
        assert_eq!(img.alpha[center], 128);
        assert_eq!(&img.rgb[center * 3..center * 3 + 3], &[10, 20, 30]);
        assert_eq!(img.alpha[0], 0, "transparent past three sigma");
        assert_eq!(area, Rect::new(-12.0, -12.0, 412.0, 412.0));
        // Limited to a page: only that part is sampled.
        let (_, part) = shadow_mask(rect, 0.0, 4.0, [0, 0, 0, 255], Rect::new(0.0, 200.0, 1000.0, 1000.0)).unwrap();
        assert_eq!((part.y0, part.y1), (200.0, 412.0));
    }

    #[test]
    fn axis_values_normalize_to_the_coordinates_they_are_found_for() {
        use skrifa::MetadataProvider;
        // Inter: `opsz` 14 to 32 (default 14) and `wght` 100 to 900 (default
        // 400), whose `avar` table bends the weights above 400.
        let font = skrifa::FontRef::new(include_bytes!("../tests/fonts/Inter-variable-subset.ttf")).unwrap();
        let axes = font.axes();
        let coords = |settings: &[(skrifa::Tag, f32)]| -> Vec<i16> {
            axes.location(settings).coords().iter().map(|c| c.to_bits()).collect()
        };
        let [opsz, wght] = [b"opsz", b"wght"].map(skrifa::Tag::new);
        for size in [14.0, 14.5, 17.0, 24.0, 31.99, 32.0] {
            for weight in [100.0, 133.3, 250.0, 399.0, 400.0, 401.0, 550.0, 700.0, 900.0] {
                let at = coords(&[(opsz, size), (wght, weight)]);
                let values = axis_values(&font, &at);
                assert_eq!(coords(&values), at, "optical size {size}, weight {weight}: {values:?}");
                // Within the step of a normalized coordinate.
                assert_eq!(values.iter().map(|v| v.0).collect::<Vec<_>>(), [opsz, wght]);
                assert!((values[0].1 - size).abs() < 0.01 && (values[1].1 - weight).abs() < 0.1, "{values:?}");
            }
        }
        // Every coordinate of an axis has a value: none is skipped.
        for coord in (-16384..=16384).step_by(97) {
            let values = axis_values(&font, &[0, coord]);
            assert_eq!(coords(&values), [0, coord], "{values:?}");
        }
        // The default instance: the default values themselves.
        assert_eq!(axis_values(&font, &[]), [(opsz, 14.0), (wght, 400.0)]);
    }
}
