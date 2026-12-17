mod apng;
pub use apng::{AnimatedFrame, AnimatedRaster};
pub mod capture;
mod gif;
pub mod icc;
mod jpeg_source;
mod jxl;
pub use jpeg_source::jpeg_source;
pub use jxl::{
    JxlTrack, avif_supported, avif_track, decode_avif_frame, decode_jxl_frame, is_avif, is_imageio_format, is_jxl,
    jxl_dimensions, jxl_geometry, jxl_track,
};
pub use icc::to_srgb as apply_icc_to_srgb;
mod webp;

use image::{metadata::Orientation, ImageDecoder, ImageError, ImageResult, Limits};
use rustc_hash::{FxHashMap, FxHashSet};
use std::{
    collections::BTreeMap,
    io::Cursor,
    sync::{Arc, Mutex, Weak, atomic::{AtomicUsize, Ordering}},
};

pub const BYTE_BUDGET: usize = 256 << 20;

fn limit() -> ImageError {
    ImageError::Limits(image::error::LimitError::from_kind(image::error::LimitErrorKind::InsufficientMemory))
}

/// Runs a decoder's pixel decode; a panic in it (a decoder bug on a malformed file) becomes a
/// decoding error rather than unwinding through the caller. The checks before decoding are what
/// keep malformed files away from decoders; this is the last line only.
fn contained<T>(format: image::ImageFormat, decode: impl FnOnce() -> ImageResult<T>) -> ImageResult<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(decode)).unwrap_or_else(|_| {
        Err(ImageError::Decoding(image::error::DecodingError::new(format.into(), "the decoder failed on this file")))
    })
}

fn rgba_bytes(width: u64, height: u64) -> ImageResult<usize> {
    let size = width.checked_mul(height).and_then(|n| n.checked_mul(4)).ok_or_else(limit)?;
    Limits::default().reserve(size)?;
    usize::try_from(size).map_err(|_| limit())
}

#[cfg(any(test, feature = "test-budgets"))]
thread_local! { static PIXEL_DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

#[cfg(feature = "test-budgets")]
thread_local! { static TEST_BUDGET: std::cell::Cell<usize> = const { std::cell::Cell::new(BYTE_BUDGET) }; }

#[cfg(feature = "test-budgets")]
pub fn with_test_budget<T>(bytes: usize, run: impl FnOnce() -> T) -> (T, usize) {
    struct Restore(usize);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_BUDGET.set(self.0);
        }
    }
    let _restore = Restore(TEST_BUDGET.replace(bytes.min(BYTE_BUDGET)));
    let before = PIXEL_DECODES.get();
    (run(), PIXEL_DECODES.get() - before)
}

pub fn decode_jpeg(bytes: &[u8]) -> ImageResult<(image::DynamicImage, Orientation)> {
    decode_jpeg_with_budget(bytes, usize::MAX, true)
}

/// Decodes a CMYK/YCCK JPEG with an embedded CMYK ICC profile into direct `(sRGB, Display P3)`
/// `DynamicImage`s (pre-orientation) and its EXIF `Orientation`, avoiding intermediate sRGB clamping.
pub fn decode_jpeg_cmyk_srgb_and_p3(bytes: &[u8]) -> Option<(image::DynamicImage, image::DynamicImage, Orientation)> {
    use libjpeg_turbo_rs::{DecodeLimits, Decoder, PixelFormat};
    let limits = DecodeLimits { max_memory: Limits::default().max_alloc, ..Default::default() };
    let decoder = Decoder::new_with_limits(bytes, limits).ok()?;
    let (width, height) = (u32::from(decoder.header().width), u32::from(decoder.header().height));
    if decoder.header().components.len() != 4 {
        return None;
    }
    let icc = decoder.icc_profile().ok()??;
    if !icc::is_cmyk(&icc) {
        return None;
    }
    if !capture::surface(width.into(), height.into(), 5) {
        return None;
    }
    let expected_bytes = rgba_bytes(width.into(), height.into()).ok()?;
    let decoder = decoder.with_output_format(PixelFormat::Cmyk);
    if decoder.output_buffer_size().ok()? != expected_bytes {
        return None;
    }
    let decoded = contained(image::ImageFormat::Jpeg, || {
        decoder.decode_image().map_err(|err| {
            ImageError::Decoding(image::error::DecodingError::new(image::ImageFormat::Jpeg.into(), err))
        })
    })
    .ok()?;
    if (decoded.width as u64, decoded.height as u64) != (u64::from(width), u64::from(height)) {
        return None;
    }
    let orientation = decoded.exif_orientation().and_then(Orientation::from_exif).unwrap_or(Orientation::NoTransforms);
    let srgb = icc::cmyk_to_srgb(&icc, &decoded.data)?;
    let p3 = icc::cmyk_to_display_p3(&icc, &decoded.data)?;
    let srgb_img = image::RgbaImage::from_raw(width, height, srgb)?;
    let p3_img = image::RgbaImage::from_raw(width, height, p3)?;
    Some((srgb_img.into(), p3_img.into(), orientation))
}

pub fn jpeg_geometry(bytes: &[u8]) -> ImageResult<(u32, u32, u8)> {
    let limits = libjpeg_turbo_rs::DecodeLimits { max_memory: Limits::default().max_alloc, ..Default::default() };
    let decoder = libjpeg_turbo_rs::Decoder::new_header_only(bytes, limits).map_err(|error| {
        ImageError::Decoding(image::error::DecodingError::new(image::ImageFormat::Jpeg.into(), error))
    })?;
    let (width, height) = (u32::from(decoder.header().width), u32::from(decoder.header().height));
    rgba_bytes(width.into(), height.into())?;
    Ok((width, height, decoder.exif_orientation().unwrap_or(1)))
}

pub fn unturn(orientation: u8, width: u32, height: u32) -> [f64; 6] {
    let (width, height) = (f64::from(width), f64::from(height));
    match orientation {
        2 => [-1., 0., 0., 1., width, 0.],
        3 => [-1., 0., 0., -1., width, height],
        4 => [1., 0., 0., -1., 0., height],
        5 => [0., 1., 1., 0., 0., 0.],
        6 => [0., -1., 1., 0., 0., height],
        7 => [0., -1., -1., 0., width, height],
        8 => [0., 1., -1., 0., width, 0.],
        _ => [1., 0., 0., 1., 0., 0.],
    }
}

/// Decode stored JPEG pixels within the caller's scratch budget. Orientation
/// is returned separately; color conversion can be disabled by WebCodecs.
pub fn decode_jpeg_with_budget(bytes: &[u8], available: usize, color_convert: bool) -> ImageResult<(image::DynamicImage, Orientation)> {
    decode_jpeg_noting(bytes, available, color_convert, None).map(|(image, orientation, _)| (image, orientation))
}

/// Decode an 8-bit 4:2:0 YCbCr JPEG to packed I420 YUV bytes within `available`,
/// returning `Ok(None)` if the image is not 4:2:0 or has an ICC profile.
pub fn decode_jpeg_yuv420_with_budget(
    bytes: &[u8],
    available: usize,
) -> ImageResult<Option<(Vec<u8>, u32, u32, Orientation)>> {
    use libjpeg_turbo_rs::{DecodeLimits, Decoder, Subsampling};
    let limits = DecodeLimits {
        max_memory: Some((available as u64).min(Limits::default().max_alloc.unwrap_or(u64::MAX))),
        ..Default::default()
    };
    let error = |err: libjpeg_turbo_rs::JpegError| {
        if matches!(err, libjpeg_turbo_rs::JpegError::LimitExceeded { .. }) {
            limit()
        } else {
            ImageError::Decoding(image::error::DecodingError::new(image::ImageFormat::Jpeg.into(), err))
        }
    };
    let decoder = Decoder::new_with_limits(bytes, limits).map_err(error)?;
    let header = decoder.header();
    let (width, height) = (u32::from(header.width), u32::from(header.height));
    let is_420 = header.precision == 8
        && header.components.len() == 3
        && header.components[0].horizontal_sampling == 2
        && header.components[0].vertical_sampling == 2
        && header.components[1].horizontal_sampling == 1
        && header.components[1].vertical_sampling == 1
        && header.components[2].horizontal_sampling == 1
        && header.components[2].vertical_sampling == 1;
    if !is_420 || decoder.icc_profile().ok().flatten().is_some() {
        return Ok(None);
    }
    if !capture::surface(width.into(), height.into(), 5) || rgba_bytes(width.into(), height.into())? > available {
        return Err(limit());
    }
    let orientation = decoder.exif_orientation().and_then(Orientation::from_exif).unwrap_or(Orientation::NoTransforms);
    #[cfg(any(test, feature = "test-budgets"))]
    PIXEL_DECODES.update(|count| count + 1);
    let (packed, yuv_w, yuv_h, subsampling) = libjpeg_turbo_rs::yuv::decompress_to_yuv(bytes).map_err(error)?;
    if subsampling != Subsampling::S420 || yuv_w != width as usize || yuv_h != height as usize {
        return Ok(None);
    }
    let y_len = yuv_w * yuv_h;
    let uv_len = yuv_w.div_ceil(2) * yuv_h.div_ceil(2);
    if packed.len() != y_len + 2 * uv_len {
        return Ok(None);
    }
    Ok(Some((packed, width, height, orientation)))
}

/// [`decode_jpeg_with_budget`], and whether the pixels are the file's own: decoded without a
/// warning (a truncated or damaged file decodes to what a lenient decoder makes of it) and not
/// converted from another colour space by an embedded profile.
fn decode_jpeg_noting(
    bytes: &[u8],
    available: usize,
    color_convert: bool,
    known_dims: Option<(u32, u32)>,
) -> ImageResult<(image::DynamicImage, Orientation, bool)> {
    use libjpeg_turbo_rs::{DecodeLimits, Decoder, PixelFormat};
    let limits = DecodeLimits { max_memory: Some((available as u64).min(Limits::default().max_alloc.unwrap_or(u64::MAX))), ..Default::default() };
    let error = |err: libjpeg_turbo_rs::JpegError| {
        if matches!(err, libjpeg_turbo_rs::JpegError::LimitExceeded { .. }) {
            limit()
        } else {
            ImageError::Decoding(image::error::DecodingError::new(image::ImageFormat::Jpeg.into(), err))
        }
    };
    if let Some((width, height)) = known_dims {
        if !capture::surface(width.into(), height.into(), 5) { return Err(limit()); }
        if rgba_bytes(width.into(), height.into())? > available {
            return Err(limit());
        }
    }
    let decoder = Decoder::new_with_limits(bytes, limits).map_err(error)?;
    let (width, height) = (u32::from(decoder.header().width), u32::from(decoder.header().height));
    let cmyk_icc = color_convert
        && decoder.header().components.len() == 4
        && decoder.icc_profile().ok().flatten().is_some_and(|p| icc::is_cmyk(&p));
    let decoder = decoder.with_output_format(if cmyk_icc { PixelFormat::Cmyk } else { PixelFormat::Rgba });
    if let Some((kw, kh)) = known_dims {
        if (width, height) != (kw, kh) {
            return Err(limit());
        }
    } else {
        if !capture::surface(width.into(), height.into(), 5) { return Err(limit()); }
        if rgba_bytes(width.into(), height.into())? > available {
            return Err(limit());
        }
    }
    let expected_bytes = rgba_bytes(width.into(), height.into())?;
    if decoder.output_buffer_size().map_err(error)? != expected_bytes { return Err(limit()); }
    #[cfg(any(test, feature = "test-budgets"))]
    PIXEL_DECODES.update(|count| count + 1);
    let decoded = contained(image::ImageFormat::Jpeg, || decoder.decode_image().map_err(error))?;
    // The pixels are the size the header said (what the budget admitted).
    if (decoded.width as u64, decoded.height as u64) != (u64::from(width), u64::from(height)) {
        return Err(error(libjpeg_turbo_rs::JpegError::CorruptData("decoded size differs from the header".into())));
    }
    let orientation = decoded.exif_orientation().and_then(Orientation::from_exif).unwrap_or(Orientation::NoTransforms);
    let mut own = decoded.warnings.is_empty();
    let pixels_data = if cmyk_icc {
        let mut data = decoded.data;
        let ok = decoded.icc_profile.as_deref().is_some_and(|p| icc::cmyk_to_srgb_in_place(p, &mut data));
        if ok {
            own = false;
            data
        } else {
            // Unexpected CMYK transform failure: re-decode as RGBA rather than treating CMYK as RGBA.
            let fallback = Decoder::new_with_limits(bytes, limits)
                .map_err(error)?
                .with_output_format(PixelFormat::Rgba)
                .decode_image()
                .map_err(error)?;
            fallback.data
        }
    } else {
        decoded.data
    };
    let mut pixels =
        image::RgbaImage::from_raw(decoded.width as u32, decoded.height as u32, pixels_data).ok_or_else(limit)?;
    if color_convert && !cmyk_icc {
        if let Some(profile) = decoded.icc_profile {
            own &= !icc::to_srgb(&profile, &mut pixels);
        }
    }
    Ok((pixels.into(), orientation, own))
}

#[derive(Clone, Debug)]
pub struct Raster {
    pub width: u32,
    pub height: u32,
    pub blob: linebender_resource_handle::Blob<u8>,
    pub orientation: u8,
    pub animation: Option<Arc<AnimatedRaster>>,
    /// EXIF density-corrected pixel density `(density_x, density_y)` in post-orientation axes
    /// (default `(1.0, 1.0)`). Dividing pixel dimensions by density gives CSS intrinsic size.
    pub density: (f32, f32),
}

/// Parses EXIF resolution tags (`XResolution`, `YResolution`, `ResolutionUnit`,
/// `PixelXDimension`, `PixelYDimension`) from a JPEG APP1 segment and returns the
/// post-orientation density `(density_x, density_y)` when consistent with the image's
/// decoded dimensions, or `(1.0, 1.0)` otherwise.
pub fn jpeg_exif_density(bytes: &[u8]) -> (f32, f32) {
    let (dx, dy) = jpeg_exif_density_f64(bytes);
    (dx as f32, dy as f32)
}

/// [`jpeg_exif_density`] without narrowing the density ratio to `f32`.
pub fn jpeg_exif_density_f64(bytes: &[u8]) -> (f64, f64) {
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return (1.0, 1.0);
    }
    let Ok((w, h, orientation)) = jpeg_geometry(bytes) else {
        return (1.0, 1.0);
    };
    exif_density_for_dims(bytes, w, h, orientation)
}

fn exif_density_for_dims(bytes: &[u8], raw_w: u32, raw_h: u32, orientation: u8) -> (f64, f64) {
    let Some(tiff) = find_jpeg_exif_tiff(bytes) else {
        return (1.0, 1.0);
    };
    if tiff.len() < 8 {
        return (1.0, 1.0);
    }
    let le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return (1.0, 1.0),
    };
    let u16_at = |off: usize| -> Option<u16> {
        let b: [u8; 2] = tiff.get(off..off + 2)?.try_into().ok()?;
        Some(if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    };
    let u32_at = |off: usize| -> Option<u32> {
        let b: [u8; 4] = tiff.get(off..off + 4)?.try_into().ok()?;
        Some(if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    };
    if u16_at(2) != Some(42) {
        return (1.0, 1.0);
    }
    let Some(ifd0) = u32_at(4).map(|o| o as usize) else {
        return (1.0, 1.0);
    };
    let mut x_res: Option<f64> = None;
    let mut y_res: Option<f64> = None;
    let mut res_unit: Option<u16> = None;
    let mut exif_ifd: Option<usize> = None;
    if let Some(count) = u16_at(ifd0) {
        for i in 0..usize::from(count) {
            let p = ifd0.saturating_add(2 + i * 12);
            let (Some(tag), Some(typ), Some(val_raw)) = (u16_at(p), u16_at(p + 2), u32_at(p + 8)) else {
                break;
            };
            match tag {
                0x011a | 0x011b if typ == 5 => {
                    let off = val_raw as usize;
                    if let (Some(num), Some(den)) = (u32_at(off), u32_at(off + 4)) {
                        if den > 0 && num > 0 {
                            let v = f64::from(num) / f64::from(den);
                            if tag == 0x011a {
                                x_res = Some(v);
                            } else {
                                y_res = Some(v);
                            }
                        }
                    }
                }
                0x0128 if typ == 3 => {
                    res_unit = u16_at(p + 8);
                }
                0x8769 if typ == 4 => {
                    exif_ifd = Some(val_raw as usize);
                }
                _ => {}
            }
        }
    }
    let (Some(xr), Some(yr), Some(unit), Some(sub)) = (x_res, y_res, res_unit, exif_ifd) else {
        return (1.0, 1.0);
    };
    let scale = match unit {
        2 => 1.0,  // inches
        3 => 2.54, // centimeters -> inches
        _ => return (1.0, 1.0),
    };
    let mut px_w: Option<u32> = None;
    let mut px_h: Option<u32> = None;
    if let Some(count) = u16_at(sub) {
        for i in 0..usize::from(count) {
            let p = sub.saturating_add(2 + i * 12);
            let (Some(tag), Some(typ)) = (u16_at(p), u16_at(p + 2)) else {
                break;
            };
            let val = match typ {
                3 => u16_at(p + 8).map(u32::from),
                4 => u32_at(p + 8),
                _ => None,
            };
            match tag {
                0xa002 => px_w = val,
                0xa003 => px_h = val,
                _ => {}
            }
        }
    }
    let (Some(pw), Some(ph)) = (px_w, px_h) else {
        return (1.0, 1.0);
    };
    if pw == 0 || ph == 0 {
        return (1.0, 1.0);
    }
    let dx = (xr * scale) / 72.0;
    let dy = (yr * scale) / 72.0;
    if !(dx.is_finite() && dy.is_finite() && dx > 0.0 && dy > 0.0) {
        return (1.0, 1.0);
    }
    let expected_w = (f64::from(raw_w) / dx).round() as u32;
    let expected_h = (f64::from(raw_h) / dy).round() as u32;
    if expected_w != pw || expected_h != ph {
        return (1.0, 1.0);
    }
    if (5..=8).contains(&orientation) { (dy, dx) } else { (dx, dy) }
}

fn find_jpeg_exif_tiff(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return None;
    }
    let mut pos = 2;
    while pos + 4 <= bytes.len() {
        while pos < bytes.len() && bytes[pos] == 0xff {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;
        if marker == 0xd9 || marker == 0xda {
            break;
        }
        if (0xd0..=0xd7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if pos + 2 > bytes.len() {
            break;
        }
        let seg_len = usize::from(u16::from_be_bytes([bytes[pos], bytes[pos + 1]]));
        if seg_len < 2 || pos + seg_len > bytes.len() {
            break;
        }
        let payload = &bytes[pos + 2..pos + seg_len];
        if marker == 0xe1 && payload.starts_with(b"Exif\0\0") {
            return Some(&payload[6..]);
        }
        pos += seg_len;
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct CacheKey {
    hash: u64,
    len: usize,
}

impl CacheKey {
    #[inline]
    pub(crate) fn of(bytes: &[u8]) -> Self {
        Self { hash: xxhash_rust::xxh3::xxh3_64(bytes), len: bytes.len() }
    }
}

const LRU_NONE: usize = usize::MAX;
const MAX_CACHE_ENTRIES: usize = 4096;

#[derive(Debug)]
struct LruNode {
    entry: Option<Entry>,
    prev: usize,
    next: usize,
}

#[derive(Debug)]
struct RasterCache {
    index: FxHashMap<CacheKey, usize>,
    nodes: Vec<LruNode>,
    free: Vec<usize>,
    /// Least recently used (front).
    head: usize,
    /// Most recently used (back).
    tail: usize,
    max_entries: usize,
}

impl Default for RasterCache {
    fn default() -> Self {
        Self {
            index: FxHashMap::default(),
            nodes: Vec::new(),
            free: Vec::new(),
            head: LRU_NONE,
            tail: LRU_NONE,
            max_entries: MAX_CACHE_ENTRIES,
        }
    }
}

impl RasterCache {
    #[inline]
    fn len(&self) -> usize {
        self.index.len()
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.index.clear();
        self.nodes.clear();
        self.free.clear();
        self.head = LRU_NONE;
        self.tail = LRU_NONE;
    }

    #[inline]
    fn contains(&self, key: &CacheKey) -> bool {
        self.index.contains_key(key)
    }

    #[inline]
    fn move_to_back(&mut self, idx: usize) {
        if idx == self.tail {
            return;
        }
        let prev = self.nodes[idx].prev;
        let next = self.nodes[idx].next;
        if prev != LRU_NONE {
            self.nodes[prev].next = next;
        } else {
            self.head = next;
        }
        if next != LRU_NONE {
            self.nodes[next].prev = prev;
        } else {
            self.tail = prev;
        }
        self.nodes[idx].prev = self.tail;
        self.nodes[idx].next = LRU_NONE;
        if self.tail != LRU_NONE {
            self.nodes[self.tail].next = idx;
        } else {
            self.head = idx;
        }
        self.tail = idx;
    }

    #[inline]
    fn get(&mut self, key: &CacheKey) -> Option<Raster> {
        let &idx = self.index.get(key)?;
        self.move_to_back(idx);
        self.nodes[idx].entry.as_ref().map(|entry| entry.2.clone())
    }

    fn pop_front(&mut self) -> Option<Entry> {
        if self.head == LRU_NONE {
            return None;
        }
        let idx = self.head;
        let next = self.nodes[idx].next;
        self.head = next;
        if next != LRU_NONE {
            self.nodes[next].prev = LRU_NONE;
        } else {
            self.tail = LRU_NONE;
        }
        self.nodes[idx].prev = LRU_NONE;
        self.nodes[idx].next = LRU_NONE;
        let entry = self.nodes[idx].entry.take().unwrap();
        self.index.remove(&entry.0);
        self.free.push(idx);
        Some(entry)
    }

    fn insert(&mut self, key: CacheKey, charge: Reservation, raster: Raster) {
        if let Some(&idx) = self.index.get(&key) {
            self.nodes[idx].entry = Some((key, charge, raster));
            self.move_to_back(idx);
            return;
        }
        let idx = if let Some(slot) = self.free.pop() {
            self.nodes[slot] = LruNode { entry: Some((key, charge, raster)), prev: self.tail, next: LRU_NONE };
            slot
        } else {
            let slot = self.nodes.len();
            self.nodes.push(LruNode { entry: Some((key, charge, raster)), prev: self.tail, next: LRU_NONE });
            slot
        };
        if self.tail != LRU_NONE {
            self.nodes[self.tail].next = idx;
        } else {
            self.head = idx;
        }
        self.tail = idx;
        self.index.insert(key, idx);
    }
}

#[derive(Clone, Default, Debug)]
pub struct PageRasters {
    used: Arc<AtomicUsize>,
    cache: Arc<Mutex<RasterCache>>,
    sources: Arc<SourceRegistry>,
    /// The files being decoded ahead ([`PageRasters::admit`]), by digest: one decode each.
    ahead: Arc<Mutex<FxHashSet<CacheKey>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RasterFormat {
    Image(image::ImageFormat),
    Jxl,
}

fn guess_raster_format(bytes: &[u8]) -> ImageResult<RasterFormat> {
    if jxl::is_imageio_format(bytes) {
        return Ok(RasterFormat::Jxl);
    }
    image::guess_format(bytes).map(RasterFormat::Image)
}

/// A file admitted for decoding ahead of its turn ([`PageRasters::admit`]): its pixels and
/// scratch are reserved, so [`Admitted::decode`] takes nothing from the page and can run on
/// any thread.
pub struct Admitted {
    format: RasterFormat,
    jpeg_dims: Option<(u32, u32)>,
    charge: Reservation,
    scratch: Reservation,
    ahead: Ahead,
}

/// What [`Admitted::decode`] made, for [`PageRasters::decode_prepared`].
pub struct Prepared {
    result: ImageResult<Raster>,
    ahead: Ahead,
}

/// A digest's place among the files being decoded ahead, given up when dropped.
struct Ahead(Arc<Mutex<FxHashSet<CacheKey>>>, CacheKey);

impl Drop for Ahead {
    fn drop(&mut self) {
        let mut ahead = self.0.lock().unwrap_or_else(|err| err.into_inner());
        ahead.remove(&self.1);
    }
}

impl Admitted {
    /// The file's pixels, as [`PageRasters::decode`] decodes them. `bytes` is the file admitted.
    pub fn decode(self, bytes: &[u8]) -> Prepared {
        let Admitted { format, jpeg_dims, charge, scratch, ahead } = self;
        Prepared { result: decode_reserved(format, bytes, charge, &scratch, jpeg_dims), ahead }
    }
}

type SourceRegistry = Mutex<BTreeMap<usize, Weak<SourceLease>>>;

#[derive(Debug)]
pub struct SourceLease {
    bytes: Arc<Vec<u8>>,
    registry: Weak<SourceRegistry>,
    reservation: Reservation,
    digest: std::sync::OnceLock<CacheKey>,
}

impl SourceLease {
    pub fn belongs_to(&self, page: &PageRasters) -> bool { self.reservation.belongs_to(page) }
    pub fn bytes(&self) -> &Arc<Vec<u8>> { &self.bytes }
    #[inline]
    fn digest(&self) -> CacheKey {
        *self.digest.get_or_init(|| CacheKey::of(&self.bytes))
    }
}

impl PartialEq for SourceLease {
    fn eq(&self, other: &Self) -> bool { std::ptr::eq(self, other) }
}
impl Eq for SourceLease {}

impl Drop for SourceLease {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            let mut registry = registry.lock().unwrap_or_else(|err| err.into_inner());
            let key = Arc::as_ptr(&self.bytes) as usize;
            if registry.get(&key).is_some_and(|lease| std::ptr::eq(lease.as_ptr(), self)) {
                registry.remove(&key);
            }
        }
    }
}

#[derive(Debug)]
pub struct Reservation(Arc<AtomicUsize>, usize);

impl PartialEq for PageRasters {
    fn eq(&self, other: &Self) -> bool { self.same_page(other) }
}

impl Reservation {
    pub(crate) fn reserve_more(&self, size: usize) -> ImageResult<Reservation> {
        PageRasters { used: self.0.clone(), ..Default::default() }.reserve(size)
    }
    pub fn belongs_to(&self, page: &PageRasters) -> bool { Arc::ptr_eq(&self.0, &page.used) }
    pub fn grow_to(&mut self, page: &PageRasters, size: usize) -> ImageResult<()> {
        if !self.belongs_to(page) { return Err(limit()); }
        if size > self.1 {
            let mut extra = page.reserve(size - self.1)?;
            self.1 = size;
            extra.1 = 0;
        }
        Ok(())
    }
}

impl Drop for Reservation {
    fn drop(&mut self) { self.0.fetch_sub(self.1, Ordering::AcqRel); }
}

/// A decoded image's pixels and their charge; the third field is the blob id its JPEG source is
/// kept under ([`jpeg_source`]), which goes with the pixels.
struct Pixels(Vec<u8>, #[allow(dead_code)] Reservation, std::sync::OnceLock<u64>);

impl Drop for Pixels {
    fn drop(&mut self) {
        if let Some(id) = self.2.get() {
            jpeg_source::forget(*id);
        }
    }
}

impl AsRef<[u8]> for Pixels {
    fn as_ref(&self) -> &[u8] { &self.0 }
}

type Entry = (CacheKey, Reservation, Raster);

impl PageRasters {
    pub fn retain_source(&self, bytes: Arc<Vec<u8>>) -> ImageResult<Arc<SourceLease>> {
        let mut registry = self.sources.lock().unwrap_or_else(|err| err.into_inner());
        let key = Arc::as_ptr(&bytes) as usize;
        if let Some(lease) = registry.get(&key).and_then(Weak::upgrade) { return Ok(lease); }
        let reservation = self.reserve(bytes.capacity().checked_add(std::mem::size_of::<SourceLease>()).ok_or_else(limit)?)?;
        let lease = Arc::new(SourceLease {
            bytes,
            reservation,
            registry: Arc::downgrade(&self.sources),
            digest: std::sync::OnceLock::new(),
        });
        registry.insert(key, Arc::downgrade(&lease));
        Ok(lease)
    }
    pub fn same_page(&self, other: &Self) -> bool { Arc::ptr_eq(&self.used, &other.used) }
    pub fn used(&self) -> usize { self.used.load(Ordering::Acquire) }

    pub fn reserve(&self, bytes: usize) -> ImageResult<Reservation> {
        let maximum = BYTE_BUDGET;
        #[cfg(feature = "test-budgets")]
        let maximum = maximum.min(TEST_BUDGET.get());
        self.used.try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
            used.checked_add(bytes).filter(|next| *next <= maximum)
        }).map_err(|_| limit())?;
        Ok(Reservation(self.used.clone(), bytes))
    }

    pub fn decode(&self, bytes: &[u8]) -> ImageResult<Raster> {
        self.decode_prepared(bytes, None)
    }

    /// Decodes a retained [`SourceLease`], reusing its cached `xxh3_64` digest to avoid
    /// re-hashing the compressed file on every cache hit.
    pub fn decode_lease(&self, lease: &SourceLease) -> ImageResult<Raster> {
        let bytes = lease.bytes();
        if !capture::charge(bytes.len().div_ceil(64).saturating_mul(64)) {
            return Err(limit());
        }
        let digest = lease.digest();
        {
            let mut cache = self.cache.lock().unwrap_or_else(|err| err.into_inner());
            if let Some(result) = cache.get(&digest) {
                return Ok(result);
            }
        }
        self.decode_with_digest(bytes, digest, None)
    }

    /// Reserves what decoding `bytes` takes, for a decode ahead of the file's turn on another
    /// thread: a page of photos decodes them on several. `None` when the file is not decoded
    /// ahead: it is in the cache or already being decoded ahead, the page has no room for it
    /// without evicting (its turn then decides, as ever), or this thread's work is charged to
    /// a capture budget, which another thread's would not be.
    ///
    /// Files are admitted in the order of their turns, on the thread that takes them. A file's
    /// turn ([`Self::decode_prepared`]) gives the result its decode there would have given.
    pub fn admit(&self, bytes: &[u8]) -> Option<Admitted> {
        if capture::active() {
            return None;
        }
        let format = guess_raster_format(bytes).ok()?;
        let digest = CacheKey::of(bytes);
        {
            let cache = self.cache.lock().unwrap_or_else(|err| err.into_inner());
            if cache.contains(&digest) {
                return None;
            }
        }
        let mut ahead = self.ahead.lock().unwrap_or_else(|err| err.into_inner());
        if ahead.contains(&digest) {
            return None;
        }
        let Demand { size, scratch_size, jpeg_dims } = demand(format, bytes).ok()?;
        let charge = self.reserve(size).ok()?;
        let scratch = self.reserve(scratch_size).ok()?;
        ahead.insert(digest);
        Some(Admitted { format, jpeg_dims, charge, scratch, ahead: Ahead(self.ahead.clone(), digest) })
    }

    /// [`Self::decode`], with the pixels decoded ahead when `prepared` has them.
    pub fn decode_prepared(&self, bytes: &[u8], prepared: Option<Prepared>) -> ImageResult<Raster> {
        // (A capture budget charges the decode it sees: one made ahead is made again.)
        let prepared = prepared.filter(|_| !capture::active());
        if !capture::charge(bytes.len().div_ceil(64).saturating_mul(64)) { return Err(limit()); }
        let digest = match &prepared {
            Some(prepared) => prepared.ahead.1,
            None => CacheKey::of(bytes),
        };
        {
            let mut cache = self.cache.lock().unwrap_or_else(|err| err.into_inner());
            if let Some(result) = cache.get(&digest) {
                return Ok(result);
            }
        }
        self.decode_with_digest(bytes, digest, prepared)
    }

    fn decode_with_digest(&self, bytes: &[u8], digest: CacheKey, prepared: Option<Prepared>) -> ImageResult<Raster> {
        let format = guess_raster_format(bytes)?;
        if let Some(prepared) = prepared {
            let raster = prepared.result?;
            let mut cache = self.cache.lock().unwrap_or_else(|err| err.into_inner());
            if !cache.contains(&digest) {
                while cache.len() >= cache.max_entries { cache.pop_front(); }
                if let Ok(key) = self.reserve(std::mem::size_of::<Entry>()) {
                    cache.insert(digest, key, raster.clone());
                }
            }
            return Ok(raster);
        }
        let Demand { size, scratch_size, jpeg_dims } = demand(format, bytes)?;
        if !capture::charge(size.saturating_add(scratch_size).div_ceil(256)) { return Err(limit()); }
        let (charge, scratch) = match self.reserve(size).and_then(|pixels| self.reserve(scratch_size).map(|scratch| (pixels, scratch))) {
            Ok(charges) => charges,
            Err(_) => {
                let mut cache = self.cache.lock().unwrap_or_else(|err| err.into_inner());
                loop {
                    match self.reserve(size).and_then(|pixels| self.reserve(scratch_size).map(|scratch| (pixels, scratch))) {
                        Ok(charges) => break charges,
                        Err(_) if cache.pop_front().is_some() => continue,
                        Err(error) => return Err(error),
                    }
                }
            }
        };
        // Cache lock is NOT held during pixel decoding so parallel decodes never serialize.
        let raster = decode_reserved(format, bytes, charge, &scratch, jpeg_dims)?;
        drop(scratch);
        let mut cache = self.cache.lock().unwrap_or_else(|err| err.into_inner());
        if !cache.contains(&digest) {
            while cache.len() >= cache.max_entries { cache.pop_front(); }
            if let Ok(key) = self.reserve(std::mem::size_of::<Entry>()) {
                cache.insert(digest, key, raster.clone());
            }
        }
        Ok(raster)
    }
}

/// Returns `true` when `bytes` is a multi-frame animated raster image (GIF, APNG, or WebP).
pub fn is_animated_image(bytes: &[u8]) -> bool {
    if gif::is_animated(bytes) {
        return true;
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && apng::is_apng(bytes) {
        return true;
    }
    if bytes.len() >= 21 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" && &bytes[12..16] == b"VP8X" {
        return (bytes[20] & 0x02) != 0;
    }
    if jxl::is_animated_jxl(bytes) || jxl::is_animated_avif(bytes) {
        return true;
    }
    false
}

struct Demand {
    size: usize,
    scratch_size: usize,
    jpeg_dims: Option<(u32, u32)>,
}

/// The bytes of `bytes`' decoded pixels and of the scratch its decode may take.
fn demand(format: RasterFormat, bytes: &[u8]) -> ImageResult<Demand> {
    if format == RasterFormat::Jxl {
        let (width, height, _) = jxl::jxl_geometry(bytes)?;
        let size = rgba_bytes(width.into(), height.into())?;
        let scratch_size = size
            .checked_mul(4)
            .and_then(|scratch| scratch.checked_add(64 << 10))
            .ok_or_else(limit)?;
        return Ok(Demand { size, scratch_size, jpeg_dims: None });
    }
    if bytes.starts_with(&[0xff, 0xd8]) {
        let limits = libjpeg_turbo_rs::DecodeLimits { max_memory: Limits::default().max_alloc, ..Default::default() };
        let header = libjpeg_turbo_rs::Decoder::new_header_only(bytes, limits).map_err(|_| limit())?;
        let (width, height) = (u32::from(header.header().width), u32::from(header.header().height));
        let size = rgba_bytes(width.into(), height.into())?;
        let scratch_size = size
            .checked_mul(if header.header().is_progressive { 4 } else { 1 })
            .and_then(|scratch| scratch.checked_add(64 << 10))
            .ok_or_else(limit)?;
        return Ok(Demand { size, scratch_size, jpeg_dims: Some((width, height)) });
    }
    let dimensions = imagesize::blob_size(bytes).map_err(|_| limit())?;
    let size = rgba_bytes(dimensions.width as u64, dimensions.height as u64)?;
    let scratch_size = size
        .checked_mul(4)
        .and_then(|scratch| scratch.checked_add(64 << 10))
        .ok_or_else(limit)?;
    let scratch_size = match format {
        RasterFormat::Image(image::ImageFormat::WebP) => scratch_size.max(webp::check(bytes)?),
        RasterFormat::Image(image::ImageFormat::Gif) => scratch_size.max(gif::scratch(bytes)),
        _ => scratch_size,
    };
    Ok(Demand { size, scratch_size, jpeg_dims: None })
}

fn decode_reserved(
    format: RasterFormat,
    bytes: &[u8],
    charge: Reservation,
    scratch: &Reservation,
    jpeg_dims: Option<(u32, u32)>,
) -> ImageResult<Raster> {
    let mut charge_slot = Some(charge);
    if format == RasterFormat::Image(image::ImageFormat::Png) && apng::is_apng(bytes) {
        #[cfg(any(test, feature = "test-budgets"))]
        PIXEL_DECODES.update(|count| count + 1);
        if let Ok(Some(raster)) = contained(image::ImageFormat::Png, || apng::decode_apng(bytes, &mut charge_slot)) {
            return Ok(raster);
        }
    }
    if format == RasterFormat::Image(image::ImageFormat::Gif) && gif::is_animated(bytes) {
        #[cfg(any(test, feature = "test-budgets"))]
        PIXEL_DECODES.update(|count| count + 1);
        if let Ok(Some(raster)) = contained(image::ImageFormat::Gif, || gif::decode_animated_gif(bytes, &mut charge_slot)) {
            return Ok(raster);
        }
    }
    if format == RasterFormat::Image(image::ImageFormat::WebP) && is_animated_image(bytes) {
        #[cfg(any(test, feature = "test-budgets"))]
        PIXEL_DECODES.update(|count| count + 1);
        if let Ok(Some(raster)) = contained(image::ImageFormat::WebP, || webp::decode_animated_webp(bytes, &mut charge_slot)) {
            return Ok(raster);
        }
    }
    let mut source = None;
    let mut already_oriented = false;
    let (mut image, profile, orientation) = if format == RasterFormat::Jxl {
        #[cfg(any(test, feature = "test-budgets"))]
        PIXEL_DECODES.update(|count| count + 1);
        let max_alloc = charge_slot.as_ref().ok_or_else(limit)?.1;
        match jxl::decode_imageio(bytes, &mut charge_slot, max_alloc)? {
            jxl::ImageIoDecoded::Animated(raster) => return Ok(raster),
            jxl::ImageIoDecoded::Still { width, height, exif_orientation, oriented, rgba } => {
                already_oriented = oriented;
                if rgba_bytes(width.into(), height.into())? != max_alloc {
                    return Err(limit());
                }
                let pixels = image::RgbaImage::from_raw(width, height, rgba).ok_or_else(limit)?;
                let orientation = Orientation::from_exif(exif_orientation).unwrap_or(Orientation::NoTransforms);
                (image::DynamicImage::ImageRgba8(pixels), None, orientation)
            }
        }
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        let available = charge_slot.as_ref().ok_or_else(limit)?.1;
        let (image, orientation, own) = decode_jpeg_noting(bytes, available + scratch.1, true, jpeg_dims)?;
        if rgba_bytes(image.width().into(), image.height().into())? != available { return Err(limit()); }
        if own && orientation == Orientation::NoTransforms {
            source = jpeg_source::embeddable(bytes, image.width(), image.height());
        }
        (image, None, orientation)
    } else if format == RasterFormat::Image(image::ImageFormat::WebP) {
        let available = charge_slot.as_ref().ok_or_else(limit)?.1;
        if let Some((w, h, exif_o, rgba)) = jxl::decode_webp_imageio(bytes, available) {
            #[cfg(any(test, feature = "test-budgets"))]
            PIXEL_DECODES.update(|count| count + 1);
            if rgba_bytes(w.into(), h.into())? != available {
                return Err(limit());
            }
            let pixels = image::RgbaImage::from_raw(w, h, rgba).ok_or_else(limit)?;
            let orientation = Orientation::from_exif(exif_o).unwrap_or(Orientation::NoTransforms);
            (image::DynamicImage::ImageRgba8(pixels), None, orientation)
        } else {
            let mut reader = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::WebP);
            let mut limits = Limits::default();
            limits.max_alloc = Some(scratch.1 as u64);
            reader.limits(limits);
            let mut decoder = reader.into_decoder()?;
            let (width, height) = decoder.dimensions();
            if decoder.total_bytes() > scratch.1 as u64 || rgba_bytes(width.into(), height.into())? != available {
                return Err(limit());
            }
            Limits::default().reserve(decoder.total_bytes())?;
            let profile = decoder.icc_profile().ok().flatten().map(ColorProfileInput::Icc);
            let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
            #[cfg(any(test, feature = "test-budgets"))]
            PIXEL_DECODES.update(|count| count + 1);
            let decoded = contained(image::ImageFormat::WebP, || image::DynamicImage::from_decoder(decoder))?;
            (decoded, profile, orientation)
        }
    } else if format == RasterFormat::Image(image::ImageFormat::Png) {
        let available = charge_slot.as_ref().ok_or_else(limit)?.1;
        let (decoded, profile, orientation) = decode_png_direct(bytes, available, scratch.1)?;
        (decoded, profile, orientation)
    } else {
        let available = charge_slot.as_ref().ok_or_else(limit)?.1;
        let img_format = match format {
            RasterFormat::Image(f) => f,
            RasterFormat::Jxl => unreachable!(),
        };
        let mut reader = image::ImageReader::with_format(Cursor::new(bytes), img_format);
        let mut limits = Limits::default();
        limits.max_alloc = Some(scratch.1 as u64);
        reader.limits(limits);
        let mut decoder = reader.into_decoder()?;
        let (width, height) = decoder.dimensions();
        if decoder.total_bytes() > scratch.1 as u64 || rgba_bytes(width.into(), height.into())? != available {
            return Err(limit());
        }
        Limits::default().reserve(decoder.total_bytes())?;
        let profile = decoder.icc_profile().ok().flatten().map(ColorProfileInput::Icc);
        let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
        #[cfg(any(test, feature = "test-budgets"))]
        PIXEL_DECODES.update(|count| count + 1);
        let decoded = contained(img_format, || image::DynamicImage::from_decoder(decoder))?;
        (decoded, profile, orientation)
    };
    let raw_dims = (image.width(), image.height());
    let density = if format == RasterFormat::Image(image::ImageFormat::Jpeg) {
        let (dx, dy) = exif_density_for_dims(bytes, raw_dims.0, raw_dims.1, orientation.to_exif());
        (dx as f32, dy as f32)
    } else {
        (1.0, 1.0)
    };
    let (width, height, pixels) = if let Some(profile) = profile.as_ref() {
        let converted16 = matches!(
            image,
            image::DynamicImage::ImageRgb16(_) | image::DynamicImage::ImageRgba16(_)
        )
        .then(|| {
            if !already_oriented {
                image.apply_orientation(orientation);
            }
            let (w, h) = (image.width(), image.height());
            let rgba16 = image.to_rgba16();
            match profile {
                ColorProfileInput::Cicp(space) => icc::cicp_to_srgb_16(*space, rgba16.as_raw()),
                ColorProfileInput::Icc(icc) => icc::to_srgb_16(icc, rgba16.as_raw()),
            }
            .map(|px| (w, h, px))
        })
        .flatten();
        match converted16 {
            Some(res) => res,
            None => {
                let (w, h, pixels) = dynamic_image_into_rgba8(image);
                let (w, h, mut pixels) = if already_oriented {
                    (w, h, pixels)
                } else {
                    orient_rgba8(pixels, w, h, orientation)
                };
                match profile {
                    ColorProfileInput::Cicp(space) => {
                        if let Some(xform) = icc::cicp_transform_to_srgb(*space) {
                            icc::apply_srgb_transform(&xform, &mut pixels);
                        }
                    }
                    ColorProfileInput::Icc(icc) => {
                        icc::to_srgb(icc, &mut pixels);
                    }
                }
                (w, h, pixels)
            }
        }
    } else {
        let (w, h, pixels) = dynamic_image_into_rgba8(image);
        if already_oriented {
            (w, h, pixels)
        } else {
            orient_rgba8(pixels, w, h, orientation)
        }
    };
    let charge = charge_slot.ok_or_else(limit)?;
    if pixels.capacity() != charge.1 { return Err(limit()); }
    // The source is charged to the page the pixels are (it is freed with them); a page with no
    // room for it prints the pixels.
    let source = source.and_then(|source| {
        let page = PageRasters { used: charge.0.clone(), ..Default::default() };
        Some((page.reserve(source.capacity()).ok()?, source))
    });
    let pixels = Arc::new(Pixels(pixels, charge, Default::default()));
    let blob = linebender_resource_handle::Blob::new(pixels.clone());
    if let Some((charge, source)) = source {
        let _ = pixels.2.set(blob.id());
        jpeg_source::keep(blob.id(), source, charge);
    }
    Ok(Raster { width, height, blob, orientation: orientation.to_exif(), animation: None, density })
}

enum ColorProfileInput {
    Cicp(icc::CicpSpace),
    Icc(Vec<u8>),
}

/// Decodes a still PNG directly via `png::Decoder`, emitting `Rgba8` in a single allocation for
/// 8-bit / sub-8-bit / indexed / 16-bit-without-ICC images, while keeping 16-bit RGB/RGBA intact
/// when a non-sRGB ICC/cICP profile is present (for `icc::to_srgb_16` / `icc::cicp_to_srgb_16`).
fn decode_png_direct(
    bytes: &[u8],
    available: usize,
    max_alloc: usize,
) -> ImageResult<(image::DynamicImage, Option<ColorProfileInput>, Orientation)> {
    let png_err = |e: png::DecodingError| -> ImageError {
        match e {
            png::DecodingError::LimitsExceeded => limit(),
            other => ImageError::Decoding(image::error::DecodingError::new(
                image::ImageFormat::Png.into(),
                other,
            )),
        }
    };

    // Pass 1: inspect header & metadata with EXPAND only (so RGB8 doesn't pay png's scalar
    // expand_trns_line; we expand RGB8->RGBA8 with NEON below).
    let mut dec = png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: max_alloc });
    dec.set_transformations(png::Transformations::EXPAND);
    let mut reader = dec.read_info().map_err(png_err)?;
    let (width, height, bit_depth, raw_color_type, has_trns, cicp_space, icc_profile, raw_exif, has_ztxt) = {
        let info = reader.info();
        let cicp = info.coding_independent_code_points.and_then(|c| {
            icc::parse_cicp_chunk(&[
                c.color_primaries,
                c.transfer_function,
                c.matrix_coefficients,
                u8::from(c.is_video_full_range_image),
            ])
        });
        let icc = if cicp.is_none() {
            info.icc_profile.as_deref().map(|b| b.to_vec())
        } else {
            None
        };
        let exif = info.exif_metadata.as_deref().map(|b| b.to_vec());
        let has_ztxt = !info.compressed_latin1_text.is_empty();
        (info.width, info.height, info.bit_depth, info.color_type, info.trns.is_some(), cicp, icc, exif, has_ztxt)
    };

    if rgba_bytes(width.into(), height.into())? != available {
        return Err(limit());
    }

    let profile = cicp_space
        .map(ColorProfileInput::Cicp)
        .or_else(|| icc_profile.map(ColorProfileInput::Icc));

    // For Indexed without tRNS, enable ALPHA so `png`'s palette lookup writes RGBA8 directly in one pass.
    // Note: we do NOT use `STRIP_16` because `png::STRIP_16` truncates (`v >> 8`) whereas
    // `image::into_rgba8` rounds (`(v * 255 + 32895) >> 16`); instead we convert 16-bit BE directly
    // to rounded 8-bit in one pass below when no non-sRGB ICC profile is present.
    if raw_color_type == png::ColorType::Indexed && !has_trns {
        let mut dec2 = png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: max_alloc });
        dec2.set_ignore_text_chunk(true);
        dec2.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
        reader = dec2.read_info().map_err(png_err)?;
    }

    let (out_color, out_depth) = reader.output_color_type();
    let out_bytes = reader.output_buffer_size().ok_or_else(limit)?;
    if out_bytes > max_alloc {
        return Err(limit());
    }
    Limits::default().reserve(out_bytes as u64)?;

    // EXIF orientation from pre-IDAT `eXIf` (ignoring late post-IDAT `eXIf`), falling back to
    // pre-IDAT `zTXt` "Raw profile type exif" only when `compressed_latin1_text` is non-empty.
    let mut orientation = raw_exif
        .as_deref()
        .and_then(tiff_orientation)
        .and_then(Orientation::from_exif)
        .unwrap_or(Orientation::NoTransforms);
    if orientation != Orientation::NoTransforms && png_has_late_exif(bytes) {
        orientation = Orientation::NoTransforms;
    } else if orientation == Orientation::NoTransforms && has_ztxt {
        orientation = png_ztxt_exif_orientation(bytes).unwrap_or(orientation);
    }

    let keep_16 = bit_depth == png::BitDepth::Sixteen
        && matches!(raw_color_type, png::ColorType::Rgb | png::ColorType::Rgba)
        && match profile.as_ref() {
            Some(ColorProfileInput::Cicp(_)) => true,
            Some(ColorProfileInput::Icc(icc)) => icc::is_non_srgb_rgb(icc),
            None => false,
        };

    #[cfg(any(test, feature = "test-budgets"))]
    PIXEL_DECODES.update(|count| count + 1);

    // Decode directly into the final RGBA8 buffer for Rgba/Rgb/Gray/GrayAlpha (expanding
    // Rgb/Gray/GrayAlpha in-place backwards into the single `available`-byte allocation, avoiding
    // a second allocation and avoiding `png`'s slow per-pixel `expand_trns_line`).
    let decoded = match (out_color, out_depth) {
        (png::ColorType::Rgba, png::BitDepth::Eight) => {
            if out_bytes != available {
                return Err(limit());
            }
            let mut buf = vec![0u8; available];
            match contained(image::ImageFormat::Png, || reader.next_frame(&mut buf).map_err(png_err)) {
                Ok(_) => image::RgbaImage::from_raw(width, height, buf)
                    .map(image::DynamicImage::ImageRgba8)
                    .ok_or_else(limit)?,
                Err(err) => decode_png_progressive(bytes, width, height, max_alloc).ok_or(err)?,
            }
        }
        (png::ColorType::Rgb, png::BitDepth::Eight) => {
            let mut buf = vec![0u8; available];
            match contained(image::ImageFormat::Png, || {
                reader.next_frame(&mut buf[..out_bytes]).map_err(png_err)
            }) {
                Ok(_) => {
                    expand_rgb8_to_rgba8_in_place(&mut buf, out_bytes / 3);
                    image::RgbaImage::from_raw(width, height, buf)
                        .map(image::DynamicImage::ImageRgba8)
                        .ok_or_else(limit)?
                }
                Err(err) => decode_png_progressive(bytes, width, height, max_alloc).ok_or(err)?,
            }
        }
        (png::ColorType::GrayscaleAlpha, png::BitDepth::Eight) => {
            let mut buf = vec![0u8; available];
            match contained(image::ImageFormat::Png, || {
                reader.next_frame(&mut buf[..out_bytes]).map_err(png_err)
            }) {
                Ok(_) => {
                    expand_ga8_to_rgba8_in_place(&mut buf, out_bytes / 2);
                    image::RgbaImage::from_raw(width, height, buf)
                        .map(image::DynamicImage::ImageRgba8)
                        .ok_or_else(limit)?
                }
                Err(err) => decode_png_progressive(bytes, width, height, max_alloc).ok_or(err)?,
            }
        }
        (png::ColorType::Grayscale, png::BitDepth::Eight) => {
            let mut buf = vec![0u8; available];
            match contained(image::ImageFormat::Png, || {
                reader.next_frame(&mut buf[..out_bytes]).map_err(png_err)
            }) {
                Ok(_) => {
                    expand_luma8_to_rgba8_in_place(&mut buf, out_bytes);
                    image::RgbaImage::from_raw(width, height, buf)
                        .map(image::DynamicImage::ImageRgba8)
                        .ok_or_else(limit)?
                }
                Err(err) => decode_png_progressive(bytes, width, height, max_alloc).ok_or(err)?,
            }
        }
        (png::ColorType::Rgba | png::ColorType::Rgb | png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha, png::BitDepth::Sixteen) => {
            let mut buf = vec![0u8; out_bytes];
            match contained(image::ImageFormat::Png, || reader.next_frame(&mut buf).map_err(png_err)) {
                Ok(_) => {
                    if keep_16 {
                        let samples: Vec<u16> = buf
                            .chunks_exact(2)
                            .map(|b| u16::from_be_bytes([b[0], b[1]]))
                            .collect();
                        if out_color == png::ColorType::Rgba {
                            image::ImageBuffer::<image::Rgba<u16>, Vec<u16>>::from_raw(width, height, samples)
                                .map(image::DynamicImage::ImageRgba16)
                                .ok_or_else(limit)?
                        } else {
                            image::ImageBuffer::<image::Rgb<u16>, Vec<u16>>::from_raw(width, height, samples)
                                .map(image::DynamicImage::ImageRgb16)
                                .ok_or_else(limit)?
                        }
                    } else {
                        // Single-pass BE u16 -> rounded u8 RGBA (exact match with `image::into_rgba8`,
                        // avoiding intermediate Vec<u16> allocation + endian-swap pass).
                        #[inline(always)]
                        fn u16be_to_u8(hi: u8, lo: u8) -> u8 {
                            let v = u32::from(u16::from_be_bytes([hi, lo]));
                            ((v * 255 + 32895) >> 16) as u8
                        }
                        let mut rgba: Vec<u8> = Vec::with_capacity(available);
                        match out_color {
                            png::ColorType::Rgba => {
                                let count = buf.len() / 2;
                                debug_assert_eq!(count, available);
                                // SAFETY: `rgba` has capacity `available == count`, every byte written below.
                                unsafe {
                                    let src_ptr = buf.as_ptr();
                                    let dst_ptr = rgba.as_mut_ptr();
                                    #[cfg(target_arch = "aarch64")]
                                    {
                                        use std::arch::aarch64::*;
                                        let v255 = vdupq_n_u32(255);
                                        let vbias = vdupq_n_u32(32895);
                                        let mut i = 0usize;
                                        while i + 8 <= count {
                                            let raw = vld1q_u8(src_ptr.add(i * 2));
                                            let swapped = vreinterpretq_u16_u8(vrev16q_u8(raw));
                                            let lo = vshrq_n_u32(vmlaq_u32(vbias, vmovl_u16(vget_low_u16(swapped)), v255), 16);
                                            let hi = vshrq_n_u32(vmlaq_u32(vbias, vmovl_u16(vget_high_u16(swapped)), v255), 16);
                                            let packed = vcombine_u16(vmovn_u32(lo), vmovn_u32(hi));
                                            vst1_u8(dst_ptr.add(i), vmovn_u16(packed));
                                            i += 8;
                                        }
                                        while i < count {
                                            *dst_ptr.add(i) = u16be_to_u8(*src_ptr.add(i * 2), *src_ptr.add(i * 2 + 1));
                                            i += 1;
                                        }
                                    }
                                    #[cfg(not(target_arch = "aarch64"))]
                                    {
                                        for i in 0..count {
                                            *dst_ptr.add(i) = u16be_to_u8(*src_ptr.add(i * 2), *src_ptr.add(i * 2 + 1));
                                        }
                                    }
                                    rgba.set_len(count);
                                }
                            }
                            png::ColorType::Rgb => {
                                let pixels = buf.len() / 6;
                                debug_assert_eq!(pixels * 4, available);
                                // SAFETY: `rgba` has capacity `available == pixels * 4`, every byte written below.
                                unsafe {
                                    let src_ptr = buf.as_ptr();
                                    let dst_ptr = rgba.as_mut_ptr();
                                    let mut i = 0usize;
                                    #[cfg(target_arch = "aarch64")]
                                    {
                                        use std::arch::aarch64::*;
                                        #[inline(always)]
                                        unsafe fn be16x8_to_u8(raw: uint16x8_t, v255: uint32x4_t, vbias: uint32x4_t) -> uint8x8_t {
                                            unsafe {
                                                let swapped = vreinterpretq_u16_u8(vrev16q_u8(vreinterpretq_u8_u16(raw)));
                                                let lo = vshrq_n_u32(vmlaq_u32(vbias, vmovl_u16(vget_low_u16(swapped)), v255), 16);
                                                let hi = vshrq_n_u32(vmlaq_u32(vbias, vmovl_u16(vget_high_u16(swapped)), v255), 16);
                                                vmovn_u16(vcombine_u16(vmovn_u32(lo), vmovn_u32(hi)))
                                            }
                                        }
                                        let v255 = vdupq_n_u32(255);
                                        let vbias = vdupq_n_u32(32895);
                                        let alpha = vdup_n_u8(255);
                                        while i + 8 <= pixels {
                                            let rgb16 = vld3q_u16(src_ptr.add(i * 6).cast());
                                            let r = be16x8_to_u8(rgb16.0, v255, vbias);
                                            let g = be16x8_to_u8(rgb16.1, v255, vbias);
                                            let b = be16x8_to_u8(rgb16.2, v255, vbias);
                                            vst4_u8(dst_ptr.add(i * 4), uint8x8x4_t(r, g, b, alpha));
                                            i += 8;
                                        }
                                    }
                                    while i < pixels {
                                        let s = src_ptr.add(i * 6);
                                        let d = dst_ptr.add(i * 4);
                                        *d = u16be_to_u8(*s, *s.add(1));
                                        *d.add(1) = u16be_to_u8(*s.add(2), *s.add(3));
                                        *d.add(2) = u16be_to_u8(*s.add(4), *s.add(5));
                                        *d.add(3) = 255;
                                        i += 1;
                                    }
                                    rgba.set_len(pixels * 4);
                                }
                            }
                            png::ColorType::GrayscaleAlpha => {
                                let pixels = buf.len() / 4;
                                debug_assert_eq!(pixels * 4, available);
                                unsafe {
                                    let src_ptr = buf.as_ptr();
                                    let dst_ptr = rgba.as_mut_ptr();
                                    let mut i = 0usize;
                                    #[cfg(target_arch = "aarch64")]
                                    {
                                        use std::arch::aarch64::*;
                                        #[inline(always)]
                                        unsafe fn be16x8_to_u8(raw: uint16x8_t, v255: uint32x4_t, vbias: uint32x4_t) -> uint8x8_t {
                                            unsafe {
                                                let swapped = vreinterpretq_u16_u8(vrev16q_u8(vreinterpretq_u8_u16(raw)));
                                                let lo = vshrq_n_u32(vmlaq_u32(vbias, vmovl_u16(vget_low_u16(swapped)), v255), 16);
                                                let hi = vshrq_n_u32(vmlaq_u32(vbias, vmovl_u16(vget_high_u16(swapped)), v255), 16);
                                                vmovn_u16(vcombine_u16(vmovn_u32(lo), vmovn_u32(hi)))
                                            }
                                        }
                                        let v255 = vdupq_n_u32(255);
                                        let vbias = vdupq_n_u32(32895);
                                        while i + 8 <= pixels {
                                            let ga16 = vld2q_u16(src_ptr.add(i * 4).cast());
                                            let g = be16x8_to_u8(ga16.0, v255, vbias);
                                            let a = be16x8_to_u8(ga16.1, v255, vbias);
                                            vst4_u8(dst_ptr.add(i * 4), uint8x8x4_t(g, g, g, a));
                                            i += 8;
                                        }
                                    }
                                    while i < pixels {
                                        let s = src_ptr.add(i * 4);
                                        let d = dst_ptr.add(i * 4);
                                        let g = u16be_to_u8(*s, *s.add(1));
                                        let a = u16be_to_u8(*s.add(2), *s.add(3));
                                        *d = g;
                                        *d.add(1) = g;
                                        *d.add(2) = g;
                                        *d.add(3) = a;
                                        i += 1;
                                    }
                                    rgba.set_len(pixels * 4);
                                }
                            }
                            png::ColorType::Grayscale => {
                                let pixels = buf.len() / 2;
                                debug_assert_eq!(pixels * 4, available);
                                unsafe {
                                    let src_ptr = buf.as_ptr();
                                    let dst_ptr = rgba.as_mut_ptr();
                                    let mut i = 0usize;
                                    #[cfg(target_arch = "aarch64")]
                                    {
                                        use std::arch::aarch64::*;
                                        let v255 = vdupq_n_u32(255);
                                        let vbias = vdupq_n_u32(32895);
                                        let alpha = vdup_n_u8(255);
                                        while i + 8 <= pixels {
                                            let raw = vld1q_u8(src_ptr.add(i * 2));
                                            let swapped = vreinterpretq_u16_u8(vrev16q_u8(raw));
                                            let lo = vshrq_n_u32(vmlaq_u32(vbias, vmovl_u16(vget_low_u16(swapped)), v255), 16);
                                            let hi = vshrq_n_u32(vmlaq_u32(vbias, vmovl_u16(vget_high_u16(swapped)), v255), 16);
                                            let g = vmovn_u16(vcombine_u16(vmovn_u32(lo), vmovn_u32(hi)));
                                            vst4_u8(dst_ptr.add(i * 4), uint8x8x4_t(g, g, g, alpha));
                                            i += 8;
                                        }
                                    }
                                    while i < pixels {
                                        let s = src_ptr.add(i * 2);
                                        let d = dst_ptr.add(i * 4);
                                        let g = u16be_to_u8(*s, *s.add(1));
                                        *d = g;
                                        *d.add(1) = g;
                                        *d.add(2) = g;
                                        *d.add(3) = 255;
                                        i += 1;
                                    }
                                    rgba.set_len(pixels * 4);
                                }
                            }
                            png::ColorType::Indexed => unreachable!(),
                        }
                        image::RgbaImage::from_raw(width, height, rgba)
                            .map(image::DynamicImage::ImageRgba8)
                            .ok_or_else(limit)?
                    }
                }
                Err(err) => decode_png_progressive(bytes, width, height, max_alloc).ok_or(err)?,
            }
        }
        _ => return Err(limit()),
    };

    Ok((decoded, profile, orientation))
}

/// Expands `pixel_count` RGB8 pixels stored in `buf[..pixel_count * 3]` to RGBA8 in
/// `buf[..pixel_count * 4]` in-place by walking backwards (using NEON `vld3q_u8`+`vst4q_u8`).
#[inline]
fn expand_rgb8_to_rgba8_in_place(buf: &mut [u8], pixel_count: usize) {
    debug_assert!(buf.len() >= pixel_count * 4);
    let mut i = pixel_count;
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let ptr = buf.as_mut_ptr();
        let alpha = vdupq_n_u8(255);
        while i >= 16 {
            i -= 16;
            // Safe because `(i + 16) * 3 <= (i + 16) * 4`, and for `i >= 48` ranges don't overlap;
            // even when overlapping (`i < 48`), `vld3q_u8` loads all 48 bytes into registers BEFORE `vst4q_u8` stores.
            let rgb = vld3q_u8(ptr.add(i * 3));
            let rgba = uint8x16x4_t(rgb.0, rgb.1, rgb.2, alpha);
            vst4q_u8(ptr.add(i * 4), rgba);
        }
    }
    while i > 0 {
        i -= 1;
        let r = buf[i * 3];
        let g = buf[i * 3 + 1];
        let b = buf[i * 3 + 2];
        let d = i * 4;
        buf[d] = r;
        buf[d + 1] = g;
        buf[d + 2] = b;
        buf[d + 3] = 255;
    }
}

/// Expands `pixel_count` Grayscale8 pixels stored in `buf[..pixel_count]` to RGBA8 in
/// `buf[..pixel_count * 4]` in-place by walking backwards.
#[inline]
fn expand_luma8_to_rgba8_in_place(buf: &mut [u8], pixel_count: usize) {
    debug_assert!(buf.len() >= pixel_count * 4);
    let mut i = pixel_count;
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let ptr = buf.as_mut_ptr();
        let alpha = vdupq_n_u8(255);
        while i >= 16 {
            i -= 16;
            let g = vld1q_u8(ptr.add(i));
            let rgba = uint8x16x4_t(g, g, g, alpha);
            vst4q_u8(ptr.add(i * 4), rgba);
        }
    }
    while i > 0 {
        i -= 1;
        let g = buf[i];
        let d = i * 4;
        buf[d] = g;
        buf[d + 1] = g;
        buf[d + 2] = g;
        buf[d + 3] = 255;
    }
}

/// Expands `pixel_count` Grayscale+Alpha8 pixels stored in `buf[..pixel_count * 2]` to RGBA8 in
/// `buf[..pixel_count * 4]` in-place by walking backwards.
#[inline]
fn expand_ga8_to_rgba8_in_place(buf: &mut [u8], pixel_count: usize) {
    debug_assert!(buf.len() >= pixel_count * 4);
    let mut i = pixel_count;
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let ptr = buf.as_mut_ptr();
        while i >= 16 {
            i -= 16;
            let ga = vld2q_u8(ptr.add(i * 2));
            let rgba = uint8x16x4_t(ga.0, ga.0, ga.0, ga.1);
            vst4q_u8(ptr.add(i * 4), rgba);
        }
    }
    while i > 0 {
        i -= 1;
        let g = buf[i * 2];
        let a = buf[i * 2 + 1];
        let d = i * 4;
        buf[d] = g;
        buf[d + 1] = g;
        buf[d + 2] = g;
        buf[d + 3] = a;
    }
}

/// Converts a `DynamicImage` into tightly packed RGBA8 `(width, height, Vec<u8>)` with fast
/// SIMD / chunked paths for `Rgb8`, `Luma8`, and `LumaA8`.
pub(crate) fn dynamic_image_into_rgba8(image: image::DynamicImage) -> (u32, u32, Vec<u8>) {
    match image {
        image::DynamicImage::ImageRgba8(img) => {
            let (w, h) = img.dimensions();
            (w, h, img.into_raw())
        }
        image::DynamicImage::ImageRgb8(img) => {
            let (w, h) = img.dimensions();
            let raw = img.into_raw();
            (w, h, rgb8_to_rgba8(&raw))
        }
        image::DynamicImage::ImageLuma8(img) => {
            let (w, h) = img.dimensions();
            let raw = img.into_raw();
            (w, h, luma8_to_rgba8(&raw))
        }
        image::DynamicImage::ImageLumaA8(img) => {
            let (w, h) = img.dimensions();
            let raw = img.into_raw();
            (w, h, luma_a8_to_rgba8(&raw))
        }
        other => {
            let rgba = other.into_rgba8();
            let (w, h) = rgba.dimensions();
            (w, h, rgba.into_raw())
        }
    }
}

#[inline]
fn rgb8_to_rgba8(src: &[u8]) -> Vec<u8> {
    let pixels = src.len() / 3;
    let out_len = pixels * 4;
    let mut dst = Vec::with_capacity(out_len);
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let dst_ptr: *mut u8 = dst.as_mut_ptr();
        let src_ptr: *const u8 = src.as_ptr();
        let alpha = vdupq_n_u8(255);
        let mut i = 0usize;
        while i + 16 <= pixels {
            let rgb = vld3q_u8(src_ptr.add(i * 3));
            let rgba = uint8x16x4_t(rgb.0, rgb.1, rgb.2, alpha);
            vst4q_u8(dst_ptr.add(i * 4), rgba);
            i += 16;
        }
        while i < pixels {
            let s = src_ptr.add(i * 3);
            let d = dst_ptr.add(i * 4);
            *d = *s;
            *d.add(1) = *s.add(1);
            *d.add(2) = *s.add(2);
            *d.add(3) = 255;
            i += 1;
        }
        dst.set_len(out_len);
        return dst;
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        dst.resize(out_len, 255);
        for (s, d) in src.chunks_exact(3).zip(dst.chunks_exact_mut(4)) {
            d[0] = s[0];
            d[1] = s[1];
            d[2] = s[2];
            d[3] = 255;
        }
        dst
    }
}

#[inline]
fn luma8_to_rgba8(src: &[u8]) -> Vec<u8> {
    let pixels = src.len();
    let out_len = pixels * 4;
    let mut dst = Vec::with_capacity(out_len);
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let dst_ptr: *mut u8 = dst.as_mut_ptr();
        let src_ptr: *const u8 = src.as_ptr();
        let alpha = vdupq_n_u8(255);
        let mut i = 0usize;
        while i + 16 <= pixels {
            let g = vld1q_u8(src_ptr.add(i));
            let rgba = uint8x16x4_t(g, g, g, alpha);
            vst4q_u8(dst_ptr.add(i * 4), rgba);
            i += 16;
        }
        while i < pixels {
            let g = *src_ptr.add(i);
            let d = dst_ptr.add(i * 4);
            *d = g;
            *d.add(1) = g;
            *d.add(2) = g;
            *d.add(3) = 255;
            i += 1;
        }
        dst.set_len(out_len);
        return dst;
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        dst.resize(out_len, 255);
        for (&g, d) in src.iter().zip(dst.chunks_exact_mut(4)) {
            d[0] = g;
            d[1] = g;
            d[2] = g;
            d[3] = 255;
        }
        dst
    }
}

#[inline]
fn luma_a8_to_rgba8(src: &[u8]) -> Vec<u8> {
    let pixels = src.len() / 2;
    let out_len = pixels * 4;
    let mut dst = Vec::with_capacity(out_len);
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let dst_ptr: *mut u8 = dst.as_mut_ptr();
        let src_ptr: *const u8 = src.as_ptr();
        let mut i = 0usize;
        while i + 16 <= pixels {
            let ga = vld2q_u8(src_ptr.add(i * 2));
            let rgba = uint8x16x4_t(ga.0, ga.0, ga.0, ga.1);
            vst4q_u8(dst_ptr.add(i * 4), rgba);
            i += 16;
        }
        while i < pixels {
            let g = *src_ptr.add(i * 2);
            let a = *src_ptr.add(i * 2 + 1);
            let d = dst_ptr.add(i * 4);
            *d = g;
            *d.add(1) = g;
            *d.add(2) = g;
            *d.add(3) = a;
            i += 1;
        }
        dst.set_len(out_len);
        return dst;
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        dst.resize(out_len, 0);
        for (s, d) in src.chunks_exact(2).zip(dst.chunks_exact_mut(4)) {
            d[0] = s[0];
            d[1] = s[0];
            d[2] = s[0];
            d[3] = s[1];
        }
        dst
    }
}

/// Applies EXIF `orientation` to tightly packed RGBA8 pixels `(w, h)` using NEON 4x4 in-register
/// transpose inside 16x16 tiles for 90°/270° rotations (fusing flips for orientations 5 & 7) and
/// in-place `u32` ops for flips / 180° rotations.
pub(crate) fn orient_rgba8(mut pixels: Vec<u8>, w: u32, h: u32, orientation: Orientation) -> (u32, u32, Vec<u8>) {
    if orientation == Orientation::NoTransforms || w == 0 || h == 0 {
        return (w, h, pixels);
    }
    let w_us = w as usize;
    let h_us = h as usize;
    debug_assert_eq!(pixels.len(), w_us * h_us * 4);

    // View as `[u8; 4]` (alignment 1, zero-cost, compiles to 32-bit loads/stores).
    let (px, rem) = pixels.as_chunks_mut::<4>();
    debug_assert!(rem.is_empty());

    match orientation {
        Orientation::NoTransforms => (w, h, pixels),
        Orientation::FlipHorizontal => {
            for row in px.chunks_exact_mut(w_us) {
                row.reverse();
            }
            (w, h, pixels)
        }
        Orientation::Rotate180 => {
            px.reverse();
            (w, h, pixels)
        }
        Orientation::FlipVertical => {
            for y in 0..h_us / 2 {
                let top = y * w_us;
                let bot = (h_us - 1 - y) * w_us;
                let (head, tail) = px.split_at_mut(bot);
                head[top..top + w_us].swap_with_slice(&mut tail[..w_us]);
            }
            (w, h, pixels)
        }
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => {
            let len = pixels.len();
            let mut out: Vec<u8> = Vec::with_capacity(len);
            let src_ptr = pixels.as_ptr().cast::<u32>();
            let dst_ptr = out.as_mut_ptr().cast::<u32>();

            // Fast 4x4 NEON transpose kernel on aarch64: transposes 4x4 u32 blocks directly in
            // registers and writes contiguous 16-byte rows to `dst` (zero scratch array, zero
            // scalar element-by-element scatter).
            #[cfg(target_arch = "aarch64")]
            unsafe {
                use std::arch::aarch64::*;
                #[inline(always)]
                unsafe fn transpose_4x4(r0: uint32x4_t, r1: uint32x4_t, r2: uint32x4_t, r3: uint32x4_t) -> [uint32x4_t; 4] {
                    unsafe {
                        let t0 = vtrn1q_u32(r0, r1);
                        let t1 = vtrn2q_u32(r0, r1);
                        let t2 = vtrn1q_u32(r2, r3);
                        let t3 = vtrn2q_u32(r2, r3);
                        let c0 = vreinterpretq_u32_u64(vtrn1q_u64(vreinterpretq_u64_u32(t0), vreinterpretq_u64_u32(t2)));
                        let c1 = vreinterpretq_u32_u64(vtrn1q_u64(vreinterpretq_u64_u32(t1), vreinterpretq_u64_u32(t3)));
                        let c2 = vreinterpretq_u32_u64(vtrn2q_u64(vreinterpretq_u64_u32(t0), vreinterpretq_u64_u32(t2)));
                        let c3 = vreinterpretq_u32_u64(vtrn2q_u64(vreinterpretq_u64_u32(t1), vreinterpretq_u64_u32(t3)));
                        [c0, c1, c2, c3]
                    }
                }

                const TILE: usize = 32;
                let w4 = w_us & !3;
                let h4 = h_us & !3;
                match orientation {
                    Orientation::Rotate90 => {
                        for y0 in (0..h4).step_by(TILE) {
                            let y_end = (y0 + TILE).min(h4);
                            for x0 in (0..w4).step_by(TILE) {
                                let x_end = (x0 + TILE).min(w4);
                                let mut y = y0;
                                while y < y_end {
                                    let dst_col = h_us - y - 4;
                                    let mut x = x0;
                                    while x < x_end {
                                        // Load rows in reverse y order so transposed rows have [y+3, y+2, y+1, y].
                                        let r0 = vld1q_u32(src_ptr.add((y + 3) * w_us + x));
                                        let r1 = vld1q_u32(src_ptr.add((y + 2) * w_us + x));
                                        let r2 = vld1q_u32(src_ptr.add((y + 1) * w_us + x));
                                        let r3 = vld1q_u32(src_ptr.add(y * w_us + x));
                                        let c = transpose_4x4(r0, r1, r2, r3);
                                        vst1q_u32(dst_ptr.add(x * h_us + dst_col), c[0]);
                                        vst1q_u32(dst_ptr.add((x + 1) * h_us + dst_col), c[1]);
                                        vst1q_u32(dst_ptr.add((x + 2) * h_us + dst_col), c[2]);
                                        vst1q_u32(dst_ptr.add((x + 3) * h_us + dst_col), c[3]);
                                        x += 4;
                                    }
                                    y += 4;
                                }
                            }
                        }
                        // Edge remainders
                        for y in 0..h_us {
                            let dc = h_us - 1 - y;
                            for x in w4..w_us {
                                *dst_ptr.add(x * h_us + dc) = *src_ptr.add(y * w_us + x);
                            }
                        }
                        for y in h4..h_us {
                            let dc = h_us - 1 - y;
                            for x in 0..w4 {
                                *dst_ptr.add(x * h_us + dc) = *src_ptr.add(y * w_us + x);
                            }
                        }
                    }
                    Orientation::Rotate270 => {
                        for y0 in (0..h4).step_by(TILE) {
                            let y_end = (y0 + TILE).min(h4);
                            for x0 in (0..w4).step_by(TILE) {
                                let x_end = (x0 + TILE).min(w4);
                                let mut y = y0;
                                while y < y_end {
                                    let mut x = x0;
                                    while x < x_end {
                                        let r0 = vld1q_u32(src_ptr.add(y * w_us + x));
                                        let r1 = vld1q_u32(src_ptr.add((y + 1) * w_us + x));
                                        let r2 = vld1q_u32(src_ptr.add((y + 2) * w_us + x));
                                        let r3 = vld1q_u32(src_ptr.add((y + 3) * w_us + x));
                                        let c = transpose_4x4(r0, r1, r2, r3);
                                        let base = w_us - 1 - x;
                                        vst1q_u32(dst_ptr.add(base * h_us + y), c[0]);
                                        vst1q_u32(dst_ptr.add((base - 1) * h_us + y), c[1]);
                                        vst1q_u32(dst_ptr.add((base - 2) * h_us + y), c[2]);
                                        vst1q_u32(dst_ptr.add((base - 3) * h_us + y), c[3]);
                                        x += 4;
                                    }
                                    y += 4;
                                }
                            }
                        }
                        for y in 0..h_us {
                            for x in w4..w_us {
                                *dst_ptr.add((w_us - 1 - x) * h_us + y) = *src_ptr.add(y * w_us + x);
                            }
                        }
                        for y in h4..h_us {
                            for x in 0..w4 {
                                *dst_ptr.add((w_us - 1 - x) * h_us + y) = *src_ptr.add(y * w_us + x);
                            }
                        }
                    }
                    Orientation::Rotate90FlipH => {
                        for y0 in (0..h4).step_by(TILE) {
                            let y_end = (y0 + TILE).min(h4);
                            for x0 in (0..w4).step_by(TILE) {
                                let x_end = (x0 + TILE).min(w4);
                                let mut y = y0;
                                while y < y_end {
                                    let mut x = x0;
                                    while x < x_end {
                                        let r0 = vld1q_u32(src_ptr.add(y * w_us + x));
                                        let r1 = vld1q_u32(src_ptr.add((y + 1) * w_us + x));
                                        let r2 = vld1q_u32(src_ptr.add((y + 2) * w_us + x));
                                        let r3 = vld1q_u32(src_ptr.add((y + 3) * w_us + x));
                                        let c = transpose_4x4(r0, r1, r2, r3);
                                        vst1q_u32(dst_ptr.add(x * h_us + y), c[0]);
                                        vst1q_u32(dst_ptr.add((x + 1) * h_us + y), c[1]);
                                        vst1q_u32(dst_ptr.add((x + 2) * h_us + y), c[2]);
                                        vst1q_u32(dst_ptr.add((x + 3) * h_us + y), c[3]);
                                        x += 4;
                                    }
                                    y += 4;
                                }
                            }
                        }
                        for y in 0..h_us {
                            for x in w4..w_us {
                                *dst_ptr.add(x * h_us + y) = *src_ptr.add(y * w_us + x);
                            }
                        }
                        for y in h4..h_us {
                            for x in 0..w4 {
                                *dst_ptr.add(x * h_us + y) = *src_ptr.add(y * w_us + x);
                            }
                        }
                    }
                    Orientation::Rotate270FlipH => {
                        for y0 in (0..h4).step_by(TILE) {
                            let y_end = (y0 + TILE).min(h4);
                            for x0 in (0..w4).step_by(TILE) {
                                let x_end = (x0 + TILE).min(w4);
                                let mut y = y0;
                                while y < y_end {
                                    let dst_col = h_us - y - 4;
                                    let mut x = x0;
                                    while x < x_end {
                                        let r0 = vld1q_u32(src_ptr.add((y + 3) * w_us + x));
                                        let r1 = vld1q_u32(src_ptr.add((y + 2) * w_us + x));
                                        let r2 = vld1q_u32(src_ptr.add((y + 1) * w_us + x));
                                        let r3 = vld1q_u32(src_ptr.add(y * w_us + x));
                                        let c = transpose_4x4(r0, r1, r2, r3);
                                        let base = w_us - 1 - x;
                                        vst1q_u32(dst_ptr.add(base * h_us + dst_col), c[0]);
                                        vst1q_u32(dst_ptr.add((base - 1) * h_us + dst_col), c[1]);
                                        vst1q_u32(dst_ptr.add((base - 2) * h_us + dst_col), c[2]);
                                        vst1q_u32(dst_ptr.add((base - 3) * h_us + dst_col), c[3]);
                                        x += 4;
                                    }
                                    y += 4;
                                }
                            }
                        }
                        for y in 0..h_us {
                            let dc = h_us - 1 - y;
                            for x in w4..w_us {
                                *dst_ptr.add((w_us - 1 - x) * h_us + dc) = *src_ptr.add(y * w_us + x);
                            }
                        }
                        for y in h4..h_us {
                            let dc = h_us - 1 - y;
                            for x in 0..w4 {
                                *dst_ptr.add((w_us - 1 - x) * h_us + dc) = *src_ptr.add(y * w_us + x);
                            }
                        }
                    }
                    _ => unreachable!(),
                }
                out.set_len(len);
                return (h, w, out);
            }

            #[cfg(not(target_arch = "aarch64"))]
            {
                let (src, srem) = pixels.as_chunks::<4>();
                debug_assert!(srem.is_empty());
                let dst_u32: &mut [std::mem::MaybeUninit<[u8; 4]>] = unsafe {
                    std::slice::from_raw_parts_mut(out.as_mut_ptr().cast(), w_us * h_us)
                };
                const TILE: usize = 32;
                for y0 in (0..h_us).step_by(TILE) {
                    let y_end = (y0 + TILE).min(h_us);
                    for x0 in (0..w_us).step_by(TILE) {
                        let x_end = (x0 + TILE).min(w_us);
                        for y in y0..y_end {
                            let s_row = &src[y * w_us..];
                            for x in x0..x_end {
                                let (dx, dy) = match orientation {
                                    Orientation::Rotate90 => (h_us - 1 - y, x),
                                    Orientation::Rotate270 => (y, w_us - 1 - x),
                                    Orientation::Rotate90FlipH => (y, x),
                                    Orientation::Rotate270FlipH => (h_us - 1 - y, w_us - 1 - x),
                                    _ => unreachable!(),
                                };
                                dst_u32[dy * h_us + dx].write(s_row[x]);
                            }
                        }
                    }
                }
                unsafe { out.set_len(len) };
                (h, w, out)
            }
        }
    }
}

/// Progressive fallback for truncated Adam7-interlaced PNGs (PNG 3rd ed. § 13 "Progressive
/// display"): when the stream ends mid-IDAT after at least one interlaced row has been decoded,
/// return the pixels received so far in their final positions so masks/progressive rendering work.
fn decode_png_progressive(
    bytes: &[u8],
    expected_width: u32,
    expected_height: u32,
    max_alloc: usize,
) -> Option<image::DynamicImage> {
    let mut dec = png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: max_alloc });
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = dec.read_info().ok()?;
    let info = reader.info();
    if !info.interlaced || info.width != expected_width || info.height != expected_height {
        return None;
    }
    let (color_type, bit_depth) = reader.output_color_type();
    let sample_bytes = match bit_depth {
        png::BitDepth::Eight => 1usize,
        png::BitDepth::Sixteen => 2,
        _ => return None,
    };
    let channels = match color_type {
        png::ColorType::Rgba => 4usize,
        png::ColorType::GrayscaleAlpha => 2,
        _ => return None,
    };
    let bpp = channels * sample_bytes;
    let row_stride = (expected_width as usize).checked_mul(bpp)?;
    let total = row_stride.checked_mul(expected_height as usize)?;
    if total > max_alloc {
        return None;
    }
    let mut buf = vec![0u8; total];
    let bits_per_pixel = (bpp * 8) as u8;
    let mut any_row = false;
    loop {
        match reader.next_interlaced_row() {
            Ok(Some(row)) => {
                if let png::InterlaceInfo::Adam7(adam7) = row.interlace() {
                    png::expand_interlaced_row(&mut buf, row_stride, row.data(), &adam7, bits_per_pixel);
                    any_row = true;
                }
            }
            Ok(None) => break,
            Err(png::DecodingError::IoError(err)) if err.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(_) => return None,
        }
    }
    if !any_row {
        return None;
    }
    match (color_type, bit_depth) {
        (png::ColorType::Rgba, png::BitDepth::Eight) => {
            image::RgbaImage::from_raw(expected_width, expected_height, buf).map(image::DynamicImage::ImageRgba8)
        }
        (png::ColorType::GrayscaleAlpha, png::BitDepth::Eight) => {
            let rgba = buf.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect();
            image::RgbaImage::from_raw(expected_width, expected_height, rgba).map(image::DynamicImage::ImageRgba8)
        }
        (png::ColorType::Rgba, png::BitDepth::Sixteen) => {
            let samples: Vec<u16> = buf.chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]])).collect();
            image::ImageBuffer::<image::Rgba<u16>, Vec<u16>>::from_raw(expected_width, expected_height, samples)
                .map(image::DynamicImage::ImageRgba16)
        }
        (png::ColorType::GrayscaleAlpha, png::BitDepth::Sixteen) => {
            let samples: Vec<u16> = buf.chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]])).collect();
            image::ImageBuffer::<image::LumaA<u16>, Vec<u16>>::from_raw(expected_width, expected_height, samples)
                .map(image::DynamicImage::ImageLumaA16)
        }
        _ => None,
    }
}

/// Returns `true` if `png` has an `eXIf` chunk after its first `IDAT` (and none before).
fn png_has_late_exif(png: &[u8]) -> bool {
    let Some(mut rest) = png.strip_prefix(b"\x89PNG\r\n\x1a\n") else {
        return false;
    };
    let mut seen_idat = false;
    while rest.len() >= 12 {
        let Ok(len_bytes) = rest[..4].try_into() else {
            break;
        };
        let length = u32::from_be_bytes(len_bytes) as usize;
        let kind = &rest[4..8];
        if kind == b"IDAT" {
            seen_idat = true;
        } else if kind == b"eXIf" {
            return seen_idat;
        }
        let Some(next) = 12usize.checked_add(length).and_then(|n| rest.get(n..)) else {
            break;
        };
        rest = next;
    }
    false
}

/// Parses an ImageMagick `zTXt` `"Raw profile type exif"` chunk before the first `IDAT`.
fn png_ztxt_exif_orientation(png: &[u8]) -> Option<Orientation> {
    let mut rest = png.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    while rest.len() >= 12 {
        let length = u32::from_be_bytes(rest[..4].try_into().ok()?) as usize;
        let kind = &rest[4..8];
        if kind == b"IDAT" {
            return None;
        }
        let body = rest.get(8..8usize.checked_add(length)?)?;
        if kind == b"zTXt" {
            if let Some(nul) = body.iter().position(|&b| b == 0) {
                if &body[..nul] == b"Raw profile type exif" && body.get(nul + 1) == Some(&0) {
                    let compressed = &body[nul + 2..];
                    let decompressed = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(compressed, 256 * 1024).ok()?;
                    let text = std::str::from_utf8(&decompressed).ok()?;
                    let mut lines = text.trim_start().lines();
                    let _profile_name = lines.next()?;
                    let _byte_len = lines.next()?;
                    let mut raw = Vec::new();
                    for line in lines {
                        let line = line.trim();
                        let iter = line.as_bytes().chunks_exact(2);
                        for pair in iter {
                            let hi = (pair[0] as char).to_digit(16)? as u8;
                            let lo = (pair[1] as char).to_digit(16)? as u8;
                            raw.push((hi << 4) | lo);
                        }
                    }
                    let tiff = raw.strip_prefix(b"Exif\0\0").unwrap_or(&raw);
                    return tiff_orientation(tiff).and_then(Orientation::from_exif);
                }
            }
        }
        rest = rest.get(12usize.checked_add(length)?..)?;
    }
    None
}

/// Reads the TIFF IFD0 Orientation tag (`0x0112`) from a TIFF header.
fn tiff_orientation(tiff: &[u8]) -> Option<u8> {
    let little = match tiff.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let u16_at = |off: usize| -> Option<u16> {
        let b: [u8; 2] = tiff.get(off..off + 2)?.try_into().ok()?;
        Some(if little { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    };
    let u32_at = |off: usize| -> Option<u32> {
        let b: [u8; 4] = tiff.get(off..off + 4)?.try_into().ok()?;
        Some(if little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    };
    let ifd0 = u32_at(4)? as usize;
    let count = u16_at(ifd0)? as usize;
    for i in 0..count {
        let entry = ifd0.checked_add(2 + i * 12)?;
        if u16_at(entry)? == 0x0112 {
            // SHORT (type 3), count 1: value is in the first 2 bytes of the value/offset field.
            if u16_at(entry + 2)? == 3 && u32_at(entry + 4)? == 1 {
                let val = u16_at(entry + 8)?;
                return u8::try_from(val).ok();
            }
        }
    }
    None
}

#[inline]
fn find_ascii_ci(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let len = needle.len();
    if len == 0 || haystack.len() < len {
        return None;
    }
    let first_lower = needle[0].to_ascii_lowercase();
    let first_upper = needle[0].to_ascii_uppercase();
    let limit = haystack.len() - len + 1;
    let mut i = 0usize;

    #[cfg(target_arch = "aarch64")]
    if first_lower != first_upper {
        // ASCII letter: `(b | 0x20) == first_lower` matches both cases in 1 NEON op (16 bytes/iter).
        unsafe {
            use std::arch::aarch64::*;
            let ptr = haystack.as_ptr();
            let vmask = vdupq_n_u8(0x20);
            let vtarget = vdupq_n_u8(first_lower);
            while i + 16 <= limit {
                let chunk = vld1q_u8(ptr.add(i));
                let eq = vceqq_u8(vorrq_u8(chunk, vmask), vtarget);
                if vmaxvq_u8(eq) != 0 {
                    for j in i..i + 16 {
                        let b = *ptr.add(j);
                        if (b | 0x20) == first_lower && haystack[j..j + len].eq_ignore_ascii_case(needle) {
                            return Some(j);
                        }
                    }
                }
                i += 16;
            }
        }
    }

    while i < limit {
        let b = haystack[i];
        if (b == first_lower || b == first_upper) && haystack[i..i + len].eq_ignore_ascii_case(needle) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Rewrites CSS Color 4 `color(display-p3 r g b [/ a])` in an SVG document to `rgb(...)` /
/// `rgba(...)` in sRGB (`to_srgb = true`) or Display-P3 (`to_srgb = false`) for `usvg`.
pub fn rewrite_svg_display_p3(source: &[u8], to_srgb: bool) -> Option<Vec<u8>> {
    use std::fmt::Write as _;
    // First check `display-p3` existence; remember its position so we can skip straight to nearby
    // `color(` without rescanning any prefix before the first `display-p3` (only up to 16 bytes
    // before `display-p3` can hold `color(` + whitespace).
    let first_p3 = find_ascii_ci(source, b"display-p3")?;
    let text = std::str::from_utf8(source).ok()?;
    let text_bytes = text.as_bytes();
    let parse_chan = |tok: &str| -> Option<f64> {
        if tok.eq_ignore_ascii_case("none") {
            return Some(0.0);
        }
        if let Some(pct) = tok.strip_suffix('%') {
            pct.parse::<f64>().ok().filter(|v| v.is_finite()).map(|v| v / 100.0)
        } else {
            tok.parse::<f64>().ok().filter(|v| v.is_finite())
        }
    };
    let srgb_to_lin = |c: f64| {
        let a = c.abs();
        if a <= 0.04045 { c / 12.92 } else { c.signum() * ((a + 0.055) / 1.055).powf(2.4) }
    };
    let lin_to_u8 = |l: f64| {
        let l = l.clamp(0.0, 1.0);
        let s = if l <= 0.0031308 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
        (s * 255.0).round().clamp(0.0, 255.0) as u8
    };
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    // Walk back across ASCII whitespace before `first_p3` to find any preceding `color(`.
    let mut search_from = first_p3;
    while search_from > 0 && text_bytes[search_from - 1].is_ascii_whitespace() {
        search_from -= 1;
    }
    search_from = search_from.saturating_sub(6);
    while search_from > 0 && !text.is_char_boundary(search_from) {
        search_from -= 1;
    }
    let mut changed = false;
    while let Some(rel) = find_ascii_ci(&text_bytes[search_from..], b"color(") {
        let start = search_from + rel;
        let Some(end_rel) = text[start + 6..].find(')') else { break };
        let end = start + 6 + end_rel;
        let inner = text[start + 6..end].trim();
        let (rgb_part, alpha_part) = match inner.split_once('/') {
            Some((l, a)) => (l.trim(), Some(a.trim())),
            None => (inner, None),
        };
        let mut parts = rgb_part.split_whitespace();
        let parsed = match (parts.next(), parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(cs), Some(rs), Some(gs), Some(bs), None) if cs.eq_ignore_ascii_case("display-p3") => {
                if let (Some(r), Some(g), Some(b)) = (parse_chan(rs), parse_chan(gs), parse_chan(bs)) {
                    let (ro, go, bo) = if to_srgb {
                        let (rl, gl, bl) = (srgb_to_lin(r), srgb_to_lin(g), srgb_to_lin(b));
                        (
                            lin_to_u8(1.2249401 * rl - 0.2249402 * gl),
                            lin_to_u8(-0.0420569 * rl + 1.0420571 * gl),
                            lin_to_u8(-0.0196376 * rl - 0.0786361 * gl + 1.0982736 * bl),
                        )
                    } else {
                        (
                            (r.clamp(0.0, 1.0) * 255.0).round() as u8,
                            (g.clamp(0.0, 1.0) * 255.0).round() as u8,
                            (b.clamp(0.0, 1.0) * 255.0).round() as u8,
                        )
                    };
                    if let Some(a_str) = alpha_part {
                        parse_chan(a_str).map(|a| (ro, go, bo, Some(a.clamp(0.0, 1.0))))
                    } else {
                        Some((ro, go, bo, None))
                    }
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some((ro, go, bo, alpha)) = parsed {
            out.push_str(&text[pos..start]);
            if let Some(a) = alpha {
                let _ = write!(out, "rgba({ro}, {go}, {bo}, {a})");
            } else {
                let _ = write!(out, "rgb({ro}, {go}, {bo})");
            }
            pos = end + 1;
            search_from = pos;
            changed = true;
        } else {
            out.push_str(&text[pos..start + 6]);
            pos = start + 6;
            search_from = pos;
        }
    }
    if !changed {
        return None;
    }
    out.push_str(&text[pos..]);
    Some(out.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_decoder_panic_is_a_decoding_error() {
        let result: ImageResult<()> = contained(image::ImageFormat::WebP, || panic!("decoder bug"));
        assert!(matches!(result, Err(ImageError::Decoding(_))));
    }

    #[test]
    fn scene_blob_holds_page_charge_after_eviction() {
        let page = PageRasters::default();
        let mut encoded = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(32, 32).write_to(&mut encoded, image::ImageFormat::Png).unwrap();
        let blob = page.decode(encoded.get_ref()).unwrap().blob;
        page.cache.lock().unwrap().clear();
        assert_eq!(page.used(), 32 * 32 * 4);
        drop(blob);
        assert_eq!(page.used(), 0);
    }

    #[test]
    fn shared_source_owners_charge_capacity_once_until_last_drop() {
        let page = PageRasters::default();
        let bytes = Arc::new(Vec::with_capacity(4096));
        let first = page.retain_source(bytes.clone()).unwrap();
        let cost = page.used();
        assert!(cost >= bytes.capacity());
        let second = page.retain_source(bytes).unwrap();
        assert_eq!(page.used(), cost);
        drop(first);
        assert_eq!(page.used(), cost);
        drop(second);
        assert_eq!(page.used(), 0);
        assert!(page.sources.lock().unwrap().is_empty());
    }

    fn photo(seed: u8) -> Vec<u8> {
        let mut output = Cursor::new(Vec::new());
        let pixels = image::RgbImage::from_fn(64, 48, |x, y| image::Rgb([x as u8 ^ seed, y as u8, seed]));
        pixels.write_to(&mut output, image::ImageFormat::Jpeg).unwrap();
        output.into_inner()
    }

    #[test]
    fn a_decode_ahead_on_another_thread_is_the_decode_in_turn() {
        let files: Vec<Vec<u8>> = (0..12).map(photo).collect();
        let serial = PageRasters::default();
        let expected: Vec<Raster> = files.iter().map(|file| serial.decode(file).unwrap()).collect();

        let page = PageRasters::default();
        let admitted: Vec<Admitted> = files.iter().map(|file| page.admit(file).expect("room for it")).collect();
        // Being decoded ahead already: a second request for the same file waits for its turn.
        assert!(page.admit(&files[0]).is_none());
        let prepared: Vec<Prepared> = std::thread::scope(|scope| {
            let jobs: Vec<_> = admitted.into_iter().zip(&files).map(|(job, file)| scope.spawn(move || job.decode(file))).collect();
            jobs.into_iter().map(|job| job.join().unwrap()).collect()
        });
        for ((file, prepared), expected) in files.iter().zip(prepared).zip(&expected) {
            let raster = page.decode_prepared(file, Some(prepared)).unwrap();
            assert_eq!((raster.width, raster.height, raster.orientation), (expected.width, expected.height, expected.orientation));
            assert_eq!(raster.blob.data(), expected.blob.data());
            assert_eq!(jpeg_source(raster.blob.id()), jpeg_source(expected.blob.id()));
            // In the cache, as after a decode in turn; and not decoded ahead again.
            assert_eq!(page.decode(file).unwrap().blob.id(), raster.blob.id());
            assert!(page.admit(file).is_none());
        }
        assert_eq!(page.used(), serial.used());
        assert!(page.ahead.lock().unwrap().is_empty());
    }

    #[test]
    fn a_decode_ahead_takes_no_more_than_the_page_has() {
        let file = photo(1);
        let page = PageRasters::default();
        // Room for the pixels, not for the scratch beside them: its turn decides.
        let occupied = page.reserve(BYTE_BUDGET - 64 * 48 * 4).unwrap();
        assert!(page.admit(&file).is_none());
        assert_eq!(page.used(), BYTE_BUDGET - 64 * 48 * 4);
        drop(occupied);
        // Given up without its turn: nothing stays reserved, and the file can be admitted again.
        drop(page.admit(&file).unwrap());
        assert_eq!(page.used(), 0);
        drop(page.admit(&file).unwrap().decode(&file));
        assert_eq!(page.used(), 0);
        assert!(page.admit(&file).is_some());
        // Not a file a decoder takes.
        assert!(page.admit(b"not an image").is_none());
    }

    #[test]
    fn eviction_charges_decoded_storage_and_key() {
        let page = PageRasters::default();
        let _occupied = page.reserve(BYTE_BUDGET - (5 << 20) - (64 << 10)).unwrap();
        for index in 0..12 {
            let mut output = Cursor::new(Vec::new());
            image::RgbaImage::from_pixel(512, 512, image::Rgba([index; 4])).write_to(&mut output, image::ImageFormat::Png).unwrap();
            let raster = page.decode(output.get_ref()).unwrap();
            assert_eq!(page.cache.lock().unwrap().len(), 1);
            assert_eq!(raster.blob.data()[0], index);
            assert!(page.used() <= BYTE_BUDGET);
        }
    }

    #[test]
    fn header_budget_precedes_every_pixel_decode() {
        for format in
            [image::ImageFormat::Jpeg, image::ImageFormat::Png, image::ImageFormat::Gif, image::ImageFormat::WebP]
        {
            let mut output = Cursor::new(Vec::new());
            image::DynamicImage::new_rgb8(17, 19).write_to(&mut output, format).unwrap();
            let before = PIXEL_DECODES.get();
            let page = PageRasters::default();
            let _occupied = page.reserve(BYTE_BUDGET - (17 * 19 * 4 - 1)).unwrap();
            assert!(matches!(page.decode(output.get_ref()), Err(ImageError::Limits(_))), "{format:?}");
            assert_eq!(PIXEL_DECODES.get(), before);
        }
    }

    #[test]
    fn repeated_photo_uses_one_decode_and_one_pixel_buffer() {
        let mut output = Cursor::new(Vec::new());
        image::DynamicImage::new_luma8(6000, 4000).write_to(&mut output, image::ImageFormat::Jpeg).unwrap();
        let data = Arc::new(output.into_inner());
        let before = PIXEL_DECODES.get();
        let budget = PageRasters::default();
        let expected = budget.decode(&data).unwrap();
        for _ in 0..32 {
            let actual = budget.decode(&data).unwrap();
            assert_eq!(actual.blob.id(), expected.blob.id());
        }
        assert_eq!(PIXEL_DECODES.get() - before, 1);
        // The pixels, the file they print as in a PDF, and the cache's key.
        let source = jpeg_source(expected.blob.id()).unwrap().capacity();
        assert_eq!(budget.used(), expected.blob.len() + source + std::mem::size_of::<Entry>());
    }

    #[test]
    fn lru_cache_evicts_least_recently_used_and_handles_parallel_decodes() {
        let page = PageRasters::default();
        page.cache.lock().unwrap().max_entries = 64;
        let files: Vec<Vec<u8>> = (0..66).map(photo).collect();
        // Decode 0..64, then touch 0 so 1 becomes the LRU entry.
        let r0 = page.decode(&files[0]).unwrap();
        for f in &files[1..64] {
            page.decode(f).unwrap();
        }
        assert_eq!(page.decode(&files[0]).unwrap().blob.id(), r0.blob.id());
        // Inserting #64 evicts #1 (not #0).
        page.decode(&files[64]).unwrap();
        assert_eq!(page.cache.lock().unwrap().len(), 64);
        assert!(page.cache.lock().unwrap().contains(&CacheKey::of(&files[0])));
        assert!(!page.cache.lock().unwrap().contains(&CacheKey::of(&files[1])));

        // Parallel synchronous decodes on the same PageRasters succeed and populate cache cleanly.
        let parallel_page = PageRasters::default();
        let results: Vec<Raster> = std::thread::scope(|s| {
            let handles: Vec<_> = files[..8]
                .iter()
                .map(|f| {
                    let p = parallel_page.clone();
                    s.spawn(move || p.decode(f).unwrap())
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(results.len(), 8);
        assert_eq!(parallel_page.cache.lock().unwrap().len(), 8);
    }

    #[test]
    fn decode_lease_reuses_cached_digest_and_matches_decode() {
        let page = PageRasters::default();
        let file = Arc::new(photo(7));
        let lease = page.retain_source(file.clone()).unwrap();
        let r1 = page.decode_lease(&lease).unwrap();
        let r2 = page.decode_lease(&lease).unwrap();
        let r3 = page.decode(&file).unwrap();
        assert_eq!(r1.blob.id(), r2.blob.id());
        assert_eq!(r1.blob.id(), r3.blob.id());
    }

    #[test]
    fn u16_to_u8_rounding_is_exact_for_all_values() {
        for v in 0u32..=65535 {
            let exact = ((v * 255 + 32768) / 65535) as u8;
            let fast = ((v * 255 + 32895) >> 16) as u8;
            assert_eq!(fast, exact, "mismatch at v={v}");
        }
    }

    #[test]
    fn orient_rgba8_matches_image_crate_all_orientations() {
        for (w, h) in [(16u32, 12u32), (17u32, 13u32), (35u32, 33u32), (1u32, 5u32)] {
            let base = image::RgbaImage::from_fn(w, h, |x, y| {
                image::Rgba([(x * 11 + 3) as u8, (y * 17 + 7) as u8, ((x ^ y) * 5) as u8, 255 - (x as u8)])
            });
            for orient in [
                Orientation::NoTransforms,
                Orientation::FlipHorizontal,
                Orientation::Rotate180,
                Orientation::FlipVertical,
                Orientation::Rotate90FlipH,
                Orientation::Rotate90,
                Orientation::Rotate270FlipH,
                Orientation::Rotate270,
            ] {
                let mut expected = image::DynamicImage::ImageRgba8(base.clone());
                expected.apply_orientation(orient);
                let (ew, eh) = (expected.width(), expected.height());
                let (aw, ah, actual) = orient_rgba8(base.as_raw().clone(), w, h, orient);
                assert_eq!((aw, ah), (ew, eh), "dims mismatch for {w}x{h} {orient:?}");
                assert_eq!(actual, expected.into_rgba8().into_raw(), "pixels mismatch for {w}x{h} {orient:?}");
            }
        }
    }

    #[test]
    fn direct_png_decode_and_expansion_match_image_crate() {
        for (w, h) in [(17u32, 13u32), (64u32, 32u32)] {
            // RGB8
            let rgb = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x * 9) as u8, (y * 13) as u8, (x + y) as u8]));
            let mut bytes = Cursor::new(Vec::new());
            rgb.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
            let raster = PageRasters::default().decode(bytes.get_ref()).unwrap();
            assert_eq!(raster.blob.data(), image::DynamicImage::ImageRgb8(rgb).into_rgba8().as_raw());

            // Luma8
            let gray = image::GrayImage::from_fn(w, h, |x, y| image::Luma([((x * 7 + y * 3) & 0xff) as u8]));
            let mut bytes = Cursor::new(Vec::new());
            gray.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
            let raster = PageRasters::default().decode(bytes.get_ref()).unwrap();
            assert_eq!(raster.blob.data(), image::DynamicImage::ImageLuma8(gray).into_rgba8().as_raw());

            // LumaA8
            let ga = image::GrayAlphaImage::from_fn(w, h, |x, y| image::LumaA([(x * 5) as u8, (y * 11) as u8]));
            let mut bytes = Cursor::new(Vec::new());
            ga.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
            let raster = PageRasters::default().decode(bytes.get_ref()).unwrap();
            assert_eq!(raster.blob.data(), image::DynamicImage::ImageLumaA8(ga).into_rgba8().as_raw());

            // RGBA16
            let rgba16 = image::ImageBuffer::<image::Rgba<u16>, Vec<u16>>::from_fn(w, h, |x, y| {
                image::Rgba([(x * 1000) as u16, (y * 1500) as u16, ((x + y) * 700) as u16, 65535])
            });
            let mut bytes = Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba16(rgba16.clone()).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
            let raster = PageRasters::default().decode(bytes.get_ref()).unwrap();
            assert_eq!(raster.blob.data(), image::DynamicImage::ImageRgba16(rgba16).into_rgba8().as_raw());

            // RGB16
            let rgb16 = image::ImageBuffer::<image::Rgb<u16>, Vec<u16>>::from_fn(w, h, |x, y| {
                image::Rgb([(x * 1000) as u16, (y * 1500) as u16, ((x + y) * 700) as u16])
            });
            let mut bytes = Cursor::new(Vec::new());
            image::DynamicImage::ImageRgb16(rgb16.clone()).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
            let raster = PageRasters::default().decode(bytes.get_ref()).unwrap();
            assert_eq!(raster.blob.data(), image::DynamicImage::ImageRgb16(rgb16).into_rgba8().as_raw());

            // Luma16
            let luma16 = image::ImageBuffer::<image::Luma<u16>, Vec<u16>>::from_fn(w, h, |x, y| {
                image::Luma([((x * 1300 + y * 900) & 0xffff) as u16])
            });
            let mut bytes = Cursor::new(Vec::new());
            image::DynamicImage::ImageLuma16(luma16.clone()).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
            let raster = PageRasters::default().decode(bytes.get_ref()).unwrap();
            assert_eq!(raster.blob.data(), image::DynamicImage::ImageLuma16(luma16).into_rgba8().as_raw());

            // LumaA16
            let lumaa16 = image::ImageBuffer::<image::LumaA<u16>, Vec<u16>>::from_fn(w, h, |x, y| {
                image::LumaA([((x * 1300) & 0xffff) as u16, ((y * 1700) & 0xffff) as u16])
            });
            let mut bytes = Cursor::new(Vec::new());
            image::DynamicImage::ImageLumaA16(lumaa16.clone()).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
            let raster = PageRasters::default().decode(bytes.get_ref()).unwrap();
            assert_eq!(raster.blob.data(), image::DynamicImage::ImageLumaA16(lumaa16).into_rgba8().as_raw());
        }
    }

    #[test]
    fn apng_neon_blend_matches_scalar_reference() {
        for (w, h) in [(17u32, 5u32), (64u32, 16u32)] {
            let n = (w * h * 4) as usize;
            let src: Vec<u8> = (0..n)
                .map(|i| {
                    let px = i / 4;
                    if i % 4 == 3 {
                        match (px / 8) % 5 {
                            0 => 0,
                            1 => 255,
                            2 => 128,
                            3 => ((px * 37) & 0xff) as u8,
                            _ => 64,
                        }
                    } else {
                        ((i * 19 + 7) & 0xff) as u8
                    }
                })
                .collect();
            for dst_alpha_mode in [0u8, 255, 180] {
                let mut dst_neon: Vec<u8> = (0..n)
                    .map(|i| if i % 4 == 3 { dst_alpha_mode } else { ((i * 11 + 3) & 0xff) as u8 })
                    .collect();
                let mut dst_ref = dst_neon.clone();
                apng::test_blend_over_rgba_row(&src, &mut dst_neon);
                apng::test_blend_over_rgba_row_scalar(&src, &mut dst_ref);
                assert_eq!(dst_neon, dst_ref, "APNG blend mismatch for {w}x{h} dst_a={dst_alpha_mode}");
            }
        }
    }

    #[test]
    fn rewrite_svg_display_p3_handles_negative_and_positive() {
        let plain = b"<svg><rect width='100' height='100' fill='rgb(1,2,3)'/></svg>";
        assert!(rewrite_svg_display_p3(plain, true).is_none());
        let p3 = b"<svg><rect fill='color(display-p3 1 0 0)'/><circle fill='COLOR(DISPLAY-P3 0 1 0 / 0.5)'/></svg>";
        let out = String::from_utf8(rewrite_svg_display_p3(p3, false).unwrap()).unwrap();
        assert_eq!(out, "<svg><rect fill='rgb(255, 0, 0)'/><circle fill='rgba(0, 255, 0, 0.5)'/></svg>");
    }

    #[test]
    fn pq_neon_matches_scalar_within_1_lsb() {
        let buf: Vec<f32> = (0..4096 * 4).map(|i| ((i * 17) % 1009) as f32 / 1009.0).collect();
        let (old_out, new_out) = jxl::test_pq_neon_vs_scalar(&buf, 4096 * 4);
        assert_eq!(old_out.len(), new_out.len());
        let max_diff = old_out.iter().zip(&new_out).map(|(&a, &b)| a.abs_diff(b)).max().unwrap_or(0);
        assert!(max_diff <= 1, "PQ NEON max_diff={max_diff}");
    }
}
