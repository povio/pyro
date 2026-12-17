//! Tagged images are drawn in their colour space (CSS Color 4, "Color spaces of tagged
//! images"): a raster image's embedded ICC profile converts its pixels to sRGB when it is
//! decoded, as Chromium does for an sRGB display. An untagged image is sRGB already.

use std::sync::{Arc, LazyLock, RwLock};

use moxcms::{
    ColorProfile, DataColorSpace, InPlaceTransformExecutor, Layout, RenderingIntent, TransformExecutor,
    TransformOptions,
};
use rustc_hash::FxHashMap;

pub(crate) type Transform = Arc<dyn TransformExecutor<u8> + Send + Sync>;
pub(crate) type InPlaceTransform = Arc<dyn InPlaceTransformExecutor<u8> + Send + Sync>;
pub(crate) type TransformF32 = Arc<dyn TransformExecutor<f32> + Send + Sync>;

pub(crate) enum Rgba8Transform {
    InPlace(InPlaceTransform),
    Copy(Transform),
}

impl Clone for Rgba8Transform {
    fn clone(&self) -> Self {
        match self {
            Self::InPlace(t) => Self::InPlace(t.clone()),
            Self::Copy(t) => Self::Copy(t.clone()),
        }
    }
}

/// Built-in PNG `cICP` wide-gamut colour spaces we convert directly via cached static transforms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CicpSpace {
    DisplayP3,
    Bt2020,
}

static CICP_P3_TO_SRGB: LazyLock<Option<Rgba8Transform>> = LazyLock::new(|| {
    let p3 = ColorProfile::new_display_p3();
    let srgb = ColorProfile::new_srgb();
    p3.create_in_place_transform_8bit(Layout::Rgba, &srgb, TransformOptions::default())
        .ok()
        .map(Rgba8Transform::InPlace)
        .or_else(|| {
            p3.create_transform_8bit(Layout::Rgba, &srgb, Layout::Rgba, TransformOptions::default())
                .ok()
                .map(Rgba8Transform::Copy)
        })
});

static CICP_BT2020_TO_SRGB: LazyLock<Option<Rgba8Transform>> = LazyLock::new(|| {
    let bt2020 = ColorProfile::new_bt2020();
    let srgb = ColorProfile::new_srgb();
    bt2020
        .create_in_place_transform_8bit(Layout::Rgba, &srgb, TransformOptions::default())
        .ok()
        .map(Rgba8Transform::InPlace)
        .or_else(|| {
            bt2020
                .create_transform_8bit(Layout::Rgba, &srgb, Layout::Rgba, TransformOptions::default())
                .ok()
                .map(Rgba8Transform::Copy)
        })
});

static CICP_P3_TO_SRGB_16: LazyLock<Option<Transform16>> = LazyLock::new(|| {
    let p3 = ColorProfile::new_display_p3();
    let srgb = ColorProfile::new_srgb();
    p3.create_transform_16bit(Layout::Rgba, &srgb, Layout::Rgba, TransformOptions::default()).ok()
});

static CICP_BT2020_TO_SRGB_16: LazyLock<Option<Transform16>> = LazyLock::new(|| {
    let bt2020 = ColorProfile::new_bt2020();
    let srgb = ColorProfile::new_srgb();
    bt2020.create_transform_16bit(Layout::Rgba, &srgb, Layout::Rgba, TransformOptions::default()).ok()
});

#[inline]
pub(crate) fn cicp_transform_to_srgb(space: CicpSpace) -> Option<Rgba8Transform> {
    match space {
        CicpSpace::DisplayP3 => CICP_P3_TO_SRGB.clone(),
        CicpSpace::Bt2020 => CICP_BT2020_TO_SRGB.clone(),
    }
}

#[inline]
pub(crate) fn cicp_to_srgb_16(space: CicpSpace, rgba16: &[u16]) -> Option<Vec<u8>> {
    let transform = match space {
        CicpSpace::DisplayP3 => CICP_P3_TO_SRGB_16.as_ref()?,
        CicpSpace::Bt2020 => CICP_BT2020_TO_SRGB_16.as_ref()?,
    };
    apply_16bit_to_u8(transform.as_ref(), rgba16)
}

#[inline]
pub(crate) fn parse_cicp_chunk(data: &[u8]) -> Option<CicpSpace> {
    let &[primaries, transfer, matrix, range] = data else { return None };
    if matrix != 0 || range != 1 {
        return None;
    }
    match (primaries, transfer) {
        (12, 13 | 1 | 6) => Some(CicpSpace::DisplayP3),
        (9, 1 | 6 | 14 | 15) => Some(CicpSpace::Bt2020),
        _ => None,
    }
}

/// Compiled ICC-to-sRGB `f32` transform for CSS Color 5 `@color-profile` / `color(--name ...)`.
#[derive(Clone)]
pub struct SrgbProfileTransform {
    channels: usize,
    transform: Arc<dyn TransformExecutor<f32> + Send + Sync>,
}

/// CSS Color 5 `@color-profile` `rendering-intent`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum IccRenderingIntent {
    RelativeColorimetric = 0,
    AbsoluteColorimetric = 1,
    Perceptual = 2,
    Saturation = 3,
}

impl SrgbProfileTransform {
    /// Parses `icc` and builds a `f32` transform to linear/encoded sRGB under `intent`.
    pub fn new(icc: &[u8], intent: IccRenderingIntent) -> Option<Self> {
        let profile = ColorProfile::new_from_slice(icc).ok()?;
        let (src_layout, channels) = match profile.color_space {
            DataColorSpace::Rgb | DataColorSpace::Lab | DataColorSpace::Xyz => (Layout::Rgb, 3),
            DataColorSpace::Cmyk => (Layout::Rgba, 4),
            DataColorSpace::Gray => (Layout::Gray, 1),
            _ => return None,
        };
        let srgb = ColorProfile::new_srgb();
        let opts = TransformOptions {
            rendering_intent: match intent {
                IccRenderingIntent::RelativeColorimetric => RenderingIntent::RelativeColorimetric,
                IccRenderingIntent::AbsoluteColorimetric => RenderingIntent::AbsoluteColorimetric,
                IccRenderingIntent::Perceptual => RenderingIntent::Perceptual,
                IccRenderingIntent::Saturation => RenderingIntent::Saturation,
            },
            ..Default::default()
        };
        let transform = profile.create_transform_f32(src_layout, &srgb, Layout::Rgb, opts).ok()?;
        Some(Self { channels, transform })
    }

    /// Converts profile channels to sRGB `[r, g, b]` in `0.0..=1.0`.
    pub fn to_srgb(&self, input: &[f32]) -> Option<[f32; 3]> {
        if input.len() < self.channels {
            return None;
        }
        let mut dst = [0.0f32; 3];
        self.transform.transform(&input[..self.channels], &mut dst).ok()?;
        Some(dst)
    }
}

fn apply_16bit_to_u8(transform: &dyn TransformExecutor<u16>, rgba16: &[u16]) -> Option<Vec<u8>> {
    // Process in 16384-u16 (4096-pixel, 32 KiB L1-resident) chunks instead of allocating a
    // full-image `Vec<u16>` (64 MiB for 8 MP).
    let mut out: Vec<u8> = Vec::with_capacity(rgba16.len());
    let mut chunk_dst = [0u16; 16384];
    let mut out_offset = 0usize;
    for in_chunk in rgba16.chunks(chunk_dst.len()) {
        let len = in_chunk.len();
        let dst_slice = &mut chunk_dst[..len];
        transform.transform(in_chunk, dst_slice).ok()?;
        // SAFETY: `out` has capacity `rgba16.len()` and `out_offset + len <= rgba16.len()`.
        unsafe {
            let dst_ptr = out.as_mut_ptr().add(out_offset);
            #[cfg(target_arch = "aarch64")]
            {
                use std::arch::aarch64::*;
                // Exact u16->u8 rounding: `(v * 255 + 32895) >> 16`.
                let v255 = vdupq_n_u32(255);
                let vbias = vdupq_n_u32(32895);
                let src_ptr = dst_slice.as_ptr();
                let mut i = 0usize;
                while i + 8 <= len {
                    let v = vld1q_u16(src_ptr.add(i));
                    let lo = vshrq_n_u32(vmlaq_u32(vbias, vmovl_u16(vget_low_u16(v)), v255), 16);
                    let hi = vshrq_n_u32(vmlaq_u32(vbias, vmovl_u16(vget_high_u16(v)), v255), 16);
                    let packed16 = vcombine_u16(vmovn_u32(lo), vmovn_u32(hi));
                    vst1_u8(dst_ptr.add(i), vmovn_u16(packed16));
                    i += 8;
                }
                while i < len {
                    *dst_ptr.add(i) = ((u32::from(*src_ptr.add(i)) * 255 + 32895) >> 16) as u8;
                    i += 1;
                }
            }
            #[cfg(not(target_arch = "aarch64"))]
            {
                for (i, &v) in dst_slice.iter().enumerate() {
                    *dst_ptr.add(i) = ((u32::from(v) * 255 + 32895) >> 16) as u8;
                }
            }
        }
        out_offset += len;
    }
    // SAFETY: all `rgba16.len()` bytes were written above.
    unsafe { out.set_len(out_offset) };
    Some(out)
}

/// Converts `rgba16` (RGBA16, unpremultiplied) from the colour space of the ICC profile `icc`
/// directly to RGBA8 sRGB, preserving 16-bit shadow precision (e.g. for linear-light 16-bit PNGs).
/// Returns `None` when the profile is not a convertible RGB profile or is already sRGB.
pub fn to_srgb_16(icc: &[u8], rgba16: &[u16]) -> Option<Vec<u8>> {
    let key = (xxhash_rust::xxh3::xxh3_64(icc), icc.len());
    let cached = {
        let cache = ICC16_CACHE.read().unwrap_or_else(|e| e.into_inner());
        cache.get(&key).filter(|entry| entry.icc.as_ref() == icc).map(|entry| entry.transform.clone())
    };
    let transform = match cached {
        Some(hit) => hit,
        None => {
            // Check non-identity via the 8-bit probe first so sRGB profiles stay untouched.
            let built = if transform_to_srgb(icc).is_some() {
                ColorProfile::new_from_slice(icc).ok().and_then(|profile| {
                    let srgb = ColorProfile::new_srgb();
                    profile
                        .create_transform_16bit(Layout::Rgba, &srgb, Layout::Rgba, TransformOptions::default())
                        .ok()
                })
            } else {
                None
            };
            let mut cache = ICC16_CACHE.write().unwrap_or_else(|e| e.into_inner());
            if cache.len() >= MAX_ICC_CACHE {
                cache.clear();
            }
            cache.insert(key, CachedTransform16 { icc: icc.into(), transform: built.clone() });
            built
        }
    }?;
    apply_16bit_to_u8(transform.as_ref(), rgba16)
}

const PROBE_LEN: usize = 52 * 4 * 4;

static PROBE: [u8; PROBE_LEN] = {
    let mut buf = [0u8; PROBE_LEN];
    let mut i = 0;
    let mut v = 0u16;
    while v <= 255 {
        let b = v as u8;
        buf[i] = b;     buf[i + 1] = 0; buf[i + 2] = 0; buf[i + 3] = 255;
        buf[i + 4] = 0; buf[i + 5] = b; buf[i + 6] = 0; buf[i + 7] = 255;
        buf[i + 8] = 0; buf[i + 9] = 0; buf[i + 10] = b; buf[i + 11] = 255;
        buf[i + 12] = b; buf[i + 13] = b; buf[i + 14] = b; buf[i + 15] = 255;
        i += 16;
        v += 5;
    }
    buf
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum TransformKind {
    RgbToSrgb,
    RgbToDisplayP3,
    CmykToSrgb,
    CmykToDisplayP3,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum F32TransformKind {
    GrayAlphaToRgbaPerceptual,
    RgbaToRgbaPerceptual,
    CmykToRgbPerceptual,
}

const MAX_ICC_CACHE: usize = 64;

struct CachedTransform {
    icc: Box<[u8]>,
    transform: Option<Transform>,
}

struct CachedInPlaceTransform {
    icc: Box<[u8]>,
    transform: Option<Rgba8Transform>,
}

type Transform16 = Arc<dyn TransformExecutor<u16> + Send + Sync>;

struct CachedTransform16 {
    icc: Box<[u8]>,
    transform: Option<Transform16>,
}

struct CachedTransformF32 {
    icc: Box<[u8]>,
    transform: Option<TransformF32>,
}

static ICC_CACHE: LazyLock<RwLock<FxHashMap<(u64, usize, TransformKind), CachedTransform>>> =
    LazyLock::new(|| RwLock::new(FxHashMap::default()));

static ICC_INPLACE_CACHE: LazyLock<RwLock<FxHashMap<(u64, usize, TransformKind), CachedInPlaceTransform>>> =
    LazyLock::new(|| RwLock::new(FxHashMap::default()));

static ICC16_CACHE: LazyLock<RwLock<FxHashMap<(u64, usize), CachedTransform16>>> =
    LazyLock::new(|| RwLock::new(FxHashMap::default()));

static ICC_F32_CACHE: LazyLock<RwLock<FxHashMap<(u64, usize, F32TransformKind), CachedTransformF32>>> =
    LazyLock::new(|| RwLock::new(FxHashMap::default()));

fn cached_transform(
    icc: &[u8],
    kind: TransformKind,
    build: impl FnOnce(&[u8]) -> Option<Transform>,
) -> Option<Transform> {
    let key = (xxhash_rust::xxh3::xxh3_64(icc), icc.len(), kind);
    {
        let cache = ICC_CACHE.read().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cache.get(&key) {
            if entry.icc.as_ref() == icc {
                return entry.transform.clone();
            }
        }
    }
    let transform = build(icc);
    let mut cache = ICC_CACHE.write().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= MAX_ICC_CACHE {
        cache.clear();
    }
    cache.insert(key, CachedTransform { icc: icc.into(), transform: transform.clone() });
    transform
}

fn cached_rgba8_transform(
    icc: &[u8],
    kind: TransformKind,
    build: impl FnOnce(&[u8]) -> Option<Rgba8Transform>,
) -> Option<Rgba8Transform> {
    let key = (xxhash_rust::xxh3::xxh3_64(icc), icc.len(), kind);
    {
        let cache = ICC_INPLACE_CACHE.read().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cache.get(&key) {
            if entry.icc.as_ref() == icc {
                return entry.transform.clone();
            }
        }
    }
    let transform = build(icc);
    let mut cache = ICC_INPLACE_CACHE.write().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= MAX_ICC_CACHE {
        cache.clear();
    }
    cache.insert(key, CachedInPlaceTransform { icc: icc.into(), transform: transform.clone() });
    transform
}

pub(crate) fn cached_f32_transform(
    icc: &[u8],
    kind: F32TransformKind,
    build: impl FnOnce(&[u8]) -> Option<TransformF32>,
) -> Option<TransformF32> {
    let key = (xxhash_rust::xxh3::xxh3_64(icc), icc.len(), kind);
    {
        let cache = ICC_F32_CACHE.read().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cache.get(&key) {
            if entry.icc.as_ref() == icc {
                return entry.transform.clone();
            }
        }
    }
    let transform = build(icc);
    let mut cache = ICC_F32_CACHE.write().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= MAX_ICC_CACHE {
        cache.clear();
    }
    cache.insert(key, CachedTransformF32 { icc: icc.into(), transform: transform.clone() });
    transform
}

#[inline]
pub(crate) fn apply_srgb_transform(transform: &Rgba8Transform, rgba: &mut [u8]) {
    match transform {
        Rgba8Transform::InPlace(t) => {
            let _ = t.transform(rgba);
        }
        Rgba8Transform::Copy(t) => {
            let mut source = [0u8; 4096];
            for chunk in rgba.chunks_mut(source.len()) {
                source[..chunk.len()].copy_from_slice(chunk);
                let _ = t.transform(&source[..chunk.len()], chunk);
            }
        }
    }
}

/// Applies `transform` from `src` into `dst` (for separate buffers like APNG canvas -> frame snapshot).
#[inline]
pub(crate) fn apply_srgb_transform_copy(transform: &Rgba8Transform, src: &[u8], dst: &mut [u8]) {
    match transform {
        Rgba8Transform::InPlace(t) => {
            dst.copy_from_slice(src);
            let _ = t.transform(dst);
        }
        Rgba8Transform::Copy(t) => {
            let _ = t.transform(src, dst);
        }
    }
}

/// Converts `rgba` (RGBA8, unpremultiplied) from the colour space of the ICC profile `icc` to sRGB.
/// False when there was nothing to convert (see [`transform_to_srgb`]): the pixels are untouched.
pub fn to_srgb(icc: &[u8], rgba: &mut [u8]) -> bool {
    let transform = transform_to_srgb(icc);
    if let Some(transform) = &transform {
        apply_srgb_transform(transform, rgba);
    }
    transform.is_some()
}

fn build_rgba8_transform(icc: &[u8], dst: &ColorProfile) -> Option<Rgba8Transform> {
    let profile = ColorProfile::new_from_slice(icc).ok()?;
    if profile.color_space != DataColorSpace::Rgb {
        return None;
    }
    // Try fast SIMD in-place transform first (zero scratch copy), falling back to copy transform
    // for LUT-based profiles that moxcms doesn't handle in-place.
    if let Ok(ip) = profile.create_in_place_transform_8bit(Layout::Rgba, dst, TransformOptions::default()) {
        let mut mapped = PROBE;
        ip.transform(&mut mapped).ok()?;
        let identity = PROBE.iter().zip(&mapped).all(|(a, b)| a.abs_diff(*b) <= 1);
        return (!identity).then_some(Rgba8Transform::InPlace(ip));
    }
    let transform =
        profile.create_transform_8bit(Layout::Rgba, dst, Layout::Rgba, TransformOptions::default()).ok()?;
    let mut mapped = [0u8; PROBE_LEN];
    transform.transform(&PROBE, &mut mapped).ok()?;
    let identity = PROBE.iter().zip(&mapped).all(|(a, b)| a.abs_diff(*b) <= 1);
    (!identity).then_some(Rgba8Transform::Copy(transform))
}

/// The transform from `icc`'s colour space to sRGB, `None` when there is nothing to convert:
/// the profile is not an RGB one moxcms reads, or it maps every probe colour to itself within a
/// level (an sRGB profile, which Skia also leaves alone), so that its images stay exact.
pub(crate) fn transform_to_srgb(icc: &[u8]) -> Option<Rgba8Transform> {
    cached_rgba8_transform(icc, TransformKind::RgbToSrgb, |icc| {
        let srgb = ColorProfile::new_srgb();
        build_rgba8_transform(icc, &srgb)
    })
}

/// Whether `icc` is an RGB ICC profile that differs from sRGB.
pub fn is_non_srgb_rgb(icc: &[u8]) -> bool {
    transform_to_srgb(icc).is_some()
}

/// Whether `icc` is a CMYK ICC profile `moxcms` reads (checks `ICC_CACHE` first to avoid
/// re-parsing the profile on repeated CMYK JPEGs).
pub fn is_cmyk(icc: &[u8]) -> bool {
    if icc.get(16..20) != Some(b"CMYK") {
        return false;
    }
    let key = (xxhash_rust::xxh3::xxh3_64(icc), icc.len(), TransformKind::CmykToSrgb);
    {
        let cache = ICC_CACHE.read().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cache.get(&key) {
            if entry.icc.as_ref() == icc {
                return entry.transform.is_some();
            }
        }
    }
    ColorProfile::new_from_slice(icc).is_ok_and(|p| p.color_space == DataColorSpace::Cmyk)
}

/// Bitwise-inverts `src` into `dst` (Adobe CMYK -> ICC CMYK), using NEON `vmvnq_u8` on aarch64.
#[inline]
fn invert_bytes(src: &[u8], dst: &mut [u8]) {
    debug_assert_eq!(src.len(), dst.len());
    let len = src.len();
    let mut i = 0usize;
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let sp = src.as_ptr();
        let dp = dst.as_mut_ptr();
        while i + 16 <= len {
            vst1q_u8(dp.add(i), vmvnq_u8(vld1q_u8(sp.add(i))));
            i += 16;
        }
    }
    while i < len {
        dst[i] = !src[i];
        i += 1;
    }
}

/// Sets every 4th byte (alpha channel) of `rgba` to 255, using NEON `vorrq_u8` on aarch64.
#[inline]
fn fill_opaque_alpha(rgba: &mut [u8]) {
    let len = rgba.len();
    let mut i = 0usize;
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let dp = rgba.as_mut_ptr();
        let mask = vreinterpretq_u8_u32(vdupq_n_u32(0xff00_0000));
        while i + 16 <= len {
            let v = vld1q_u8(dp.add(i));
            vst1q_u8(dp.add(i), vorrq_u8(v, mask));
            i += 16;
        }
    }
    for px in rgba[i..].chunks_exact_mut(4) {
        px[3] = 255;
    }
}

fn cmyk_transform(icc: &[u8], kind: TransformKind, dst_profile: fn() -> ColorProfile, cmyk: &[u8]) -> Option<Vec<u8>> {
    let transform = cached_transform(icc, kind, |icc| {
        let profile = ColorProfile::new_from_slice(icc).ok()?;
        if profile.color_space != DataColorSpace::Cmyk {
            return None;
        }
        let dst = dst_profile();
        profile.create_transform_8bit(Layout::Rgba, &dst, Layout::Rgba, TransformOptions::default()).ok()
    })?;
    let mut out = vec![0u8; cmyk.len()];
    let mut src = [0u8; 4096];
    for (in_chunk, out_chunk) in cmyk.chunks(src.len()).zip(out.chunks_mut(src.len())) {
        // JPEG/libjpeg stores CMYK channels inverted (255 = 0% ink, 0 = 100% ink);
        // ICC CMYK expects 0 = 0% ink, 255 = 100% ink.
        invert_bytes(in_chunk, &mut src[..in_chunk.len()]);
        transform.transform(&src[..in_chunk.len()], out_chunk).ok()?;
        fill_opaque_alpha(out_chunk);
    }
    Some(out)
}

/// Converts Adobe-inverted 4-byte CMYK JPEG samples in-place to RGBA8 sRGB using `icc`.
pub(crate) fn cmyk_to_srgb_in_place(icc: &[u8], buf: &mut [u8]) -> bool {
    let Some(transform) = cached_transform(icc, TransformKind::CmykToSrgb, |icc| {
        let profile = ColorProfile::new_from_slice(icc).ok()?;
        if profile.color_space != DataColorSpace::Cmyk {
            return None;
        }
        let dst = ColorProfile::new_srgb();
        profile.create_transform_8bit(Layout::Rgba, &dst, Layout::Rgba, TransformOptions::default()).ok()
    }) else {
        return false;
    };
    let mut src = [0u8; 4096];
    for chunk in buf.chunks_mut(src.len()) {
        invert_bytes(chunk, &mut src[..chunk.len()]);
        if transform.transform(&src[..chunk.len()], chunk).is_err() {
            return false;
        }
        fill_opaque_alpha(chunk);
    }
    true
}

/// Converts Adobe-inverted 4-byte CMYK JPEG samples to RGBA8 sRGB using `icc`.
pub fn cmyk_to_srgb(icc: &[u8], cmyk: &[u8]) -> Option<Vec<u8>> {
    cmyk_transform(icc, TransformKind::CmykToSrgb, ColorProfile::new_srgb, cmyk)
}

/// Converts Adobe-inverted 4-byte CMYK JPEG samples to RGBA8 Display P3 using `icc`.
pub fn cmyk_to_display_p3(icc: &[u8], cmyk: &[u8]) -> Option<Vec<u8>> {
    cmyk_transform(icc, TransformKind::CmykToDisplayP3, ColorProfile::new_display_p3, cmyk)
}

/// Converts `rgba` (RGBA8, unpremultiplied) from `icc`'s RGB colour space to Display P3.
/// Returns `None` when `icc` is not a convertible non-sRGB RGB profile, `Some(false)` when
/// `icc` is already Display P3 (pixels left untouched), or `Some(true)` after converting.
pub fn to_display_p3(icc: &[u8], rgba: &mut [u8]) -> Option<bool> {
    transform_to_srgb(icc)?;
    let transform = cached_rgba8_transform(icc, TransformKind::RgbToDisplayP3, |icc| {
        let p3 = ColorProfile::new_display_p3();
        build_rgba8_transform(icc, &p3)
    });
    let Some(transform) = transform else {
        return Some(false);
    };
    apply_srgb_transform(&transform, rgba);
    Some(true)
}

/// Cached encoded ICC profiles for standard cICP colour spaces so `cicp_profile` /
/// `png_cicp_profile` avoid re-encoding a `ColorProfile` on every PNG.
static DISPLAY_P3_ICC: LazyLock<Option<Vec<u8>>> =
    LazyLock::new(|| ColorProfile::new_display_p3().encode().ok());
static BT2020_ICC: LazyLock<Option<Vec<u8>>> =
    LazyLock::new(|| ColorProfile::new_bt2020().encode().ok());

/// Parses a PNG's `cICP` chunk before the first `IDAT` without allocating or encoding an ICC profile.
pub(crate) fn png_cicp_space(png: &[u8]) -> Option<CicpSpace> {
    let mut rest = png.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    while rest.len() >= 12 {
        let length = u32::from_be_bytes(rest[..4].try_into().ok()?) as usize;
        let kind = &rest[4..8];
        if kind == b"IDAT" {
            return None;
        }
        let data = rest.get(8..8usize.checked_add(length)?)?;
        if kind == b"cICP" {
            return parse_cicp_chunk(data);
        }
        rest = rest.get(12usize.checked_add(length)?..)?;
    }
    None
}

/// The ICC profile standing for a PNG's `cICP` chunk (PNG 3rd ed. § 11.3.2.5), `None` when the file has none or
/// its colour space is sRGB already or one this does not convert. cICP takes precedence over `iCCP`. Only the
/// RGB, full-range forms are read (matrix coefficients 0, full range 1): Display P3 (primaries 12) and
/// BT.2020 (primaries 9) with an sRGB / BT.709-family transfer.
pub fn png_cicp_profile(png: &[u8]) -> Option<Vec<u8>> {
    match png_cicp_space(png)? {
        CicpSpace::DisplayP3 => DISPLAY_P3_ICC.clone(),
        CicpSpace::Bt2020 => BT2020_ICC.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An sRGB profile changes nothing; one with red and green swapped swaps them.
    #[test]
    fn profiles_convert_to_srgb() {
        let srgb = ColorProfile::new_srgb().encode().unwrap();
        let mut pixels = vec![0x99, 0, 0, 255, 10, 200, 30, 128];
        let original = pixels.clone();
        to_srgb(&srgb, &mut pixels);
        assert_eq!(pixels, original);

        let mut swapped = ColorProfile::new_srgb();
        std::mem::swap(&mut swapped.red_colorant, &mut swapped.green_colorant);
        let swapped = swapped.encode().unwrap();
        let mut pixels = vec![0x99, 0, 0, 255];
        to_srgb(&swapped, &mut pixels);
        assert!(pixels[0] <= 1 && pixels[1].abs_diff(0x99) <= 1 && pixels[2] <= 1, "{pixels:?}");
        assert_eq!(pixels[3], 255, "alpha stays");

        let xform = SrgbProfileTransform::new(&swapped, IccRenderingIntent::RelativeColorimetric).unwrap();
        let [r, g, b] = xform.to_srgb(&[0.6, 0.0, 0.0]).unwrap();
        assert!(r.abs() <= 0.01 && (g - 0.6).abs() <= 0.01 && b.abs() <= 0.01, "{r} {g} {b}");

        // A PNG with a cICP chunk (Display P3, full range) converts like the P3 profile; another colour space,
        // a missing chunk or a chunk after the image data does not.
        let chunk = |kind: &[u8; 4], data: &[u8]| {
            let mut out = (data.len() as u32).to_be_bytes().to_vec();
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            out.extend_from_slice(&[0; 4]);
            out
        };
        let png = |chunks: Vec<Vec<u8>>| [b"\x89PNG\r\n\x1a\n".to_vec(), chunks.concat()].concat();
        assert!(png_cicp_profile(&png(vec![chunk(b"IHDR", &[0; 13]), chunk(b"cICP", &[12, 13, 0, 1])])).is_some());
        assert!(png_cicp_profile(&png(vec![chunk(b"cICP", &[1, 13, 0, 1])])).is_none());
        assert!(png_cicp_profile(&png(vec![chunk(b"IDAT", &[0]), chunk(b"cICP", &[12, 13, 0, 1])])).is_none());
        assert!(png_cicp_profile(b"not a png").is_none());

        // Not a profile: the pixels stay.
        let mut pixels = original.clone();
        to_srgb(b"not a profile", &mut pixels);
        assert_eq!(pixels, original);
    }
}
