//! Tagged images are drawn in their colour space (CSS Color 4, "Color spaces of tagged
//! images"): a raster image's embedded ICC profile converts its pixels to sRGB when it is
//! decoded, as Chromium does for an sRGB display. An untagged image is sRGB already.

use std::sync::{Arc, LazyLock, Mutex};

use moxcms::{ColorProfile, DataColorSpace, Layout, RenderingIntent, TransformExecutor, TransformOptions};
use rustc_hash::FxHashMap;

pub(crate) type Transform = Arc<dyn TransformExecutor<u8> + Send + Sync>;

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

/// Converts `rgba16` (RGBA16, unpremultiplied) from the colour space of the ICC profile `icc`
/// directly to RGBA8 sRGB, preserving 16-bit shadow precision (e.g. for linear-light 16-bit PNGs).
/// Returns `None` when the profile is not a convertible RGB profile or is already sRGB.
pub fn to_srgb_16(icc: &[u8], rgba16: &[u16]) -> Option<Vec<u8>> {
    let key = (xxhash_rust::xxh3::xxh3_64(icc), icc.len());
    let cached = {
        let cache = ICC16_CACHE.lock().unwrap_or_else(|e| e.into_inner());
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
            let mut cache = ICC16_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if cache.len() >= MAX_ICC_CACHE {
                cache.clear();
            }
            cache.insert(key, CachedTransform16 { icc: icc.into(), transform: built.clone() });
            built
        }
    }?;
    let mut dst = vec![0u16; rgba16.len()];
    transform.transform(rgba16, &mut dst).ok()?;
    Some(dst.into_iter().map(|v| ((u32::from(v) * 255 + 32768) / 65535) as u8).collect())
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

const MAX_ICC_CACHE: usize = 64;

struct CachedTransform {
    icc: Box<[u8]>,
    transform: Option<Transform>,
}

type Transform16 = Arc<dyn TransformExecutor<u16> + Send + Sync>;

struct CachedTransform16 {
    icc: Box<[u8]>,
    transform: Option<Transform16>,
}

static ICC_CACHE: LazyLock<Mutex<FxHashMap<(u64, usize, TransformKind), CachedTransform>>> =
    LazyLock::new(|| Mutex::new(FxHashMap::default()));

static ICC16_CACHE: LazyLock<Mutex<FxHashMap<(u64, usize), CachedTransform16>>> =
    LazyLock::new(|| Mutex::new(FxHashMap::default()));

fn cached_transform(
    icc: &[u8],
    kind: TransformKind,
    build: impl FnOnce(&[u8]) -> Option<Transform>,
) -> Option<Transform> {
    let key = (xxhash_rust::xxh3::xxh3_64(icc), icc.len(), kind);
    {
        let cache = ICC_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cache.get(&key) {
            if entry.icc.as_ref() == icc {
                return entry.transform.clone();
            }
        }
    }
    let transform = build(icc);
    let mut cache = ICC_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= MAX_ICC_CACHE {
        cache.clear();
    }
    cache.insert(key, CachedTransform { icc: icc.into(), transform: transform.clone() });
    transform
}

#[inline]
pub(crate) fn apply_srgb_transform(transform: &dyn TransformExecutor<u8>, rgba: &mut [u8]) {
    let mut source = [0u8; 4096];
    for chunk in rgba.chunks_mut(source.len()) {
        source[..chunk.len()].copy_from_slice(chunk);
        let _ = transform.transform(&source[..chunk.len()], chunk);
    }
}

/// Converts `rgba` (RGBA8, unpremultiplied) from the colour space of the ICC profile `icc` to sRGB.
/// False when there was nothing to convert (see [`transform_to_srgb`]): the pixels are untouched.
pub fn to_srgb(icc: &[u8], rgba: &mut [u8]) -> bool {
    let transform = transform_to_srgb(icc);
    if let Some(transform) = &transform {
        apply_srgb_transform(transform.as_ref(), rgba);
    }
    transform.is_some()
}

/// The transform from `icc`'s colour space to sRGB, `None` when there is nothing to convert:
/// the profile is not an RGB one moxcms reads, or it maps every probe colour to itself within a
/// level (an sRGB profile, which Skia also leaves alone), so that its images stay exact.
pub(crate) fn transform_to_srgb(icc: &[u8]) -> Option<Transform> {
    cached_transform(icc, TransformKind::RgbToSrgb, |icc| {
        let profile = ColorProfile::new_from_slice(icc).ok()?;
        if profile.color_space != DataColorSpace::Rgb {
            return None;
        }
        let srgb = ColorProfile::new_srgb();
        let transform =
            profile.create_transform_8bit(Layout::Rgba, &srgb, Layout::Rgba, TransformOptions::default()).ok()?;
        let mut mapped = [0u8; PROBE_LEN];
        transform.transform(&PROBE, &mut mapped).ok()?;
        let identity = PROBE.iter().zip(&mapped).all(|(a, b)| a.abs_diff(*b) <= 1);
        (!identity).then_some(transform)
    })
}

/// Whether `icc` is an RGB ICC profile that differs from sRGB.
pub fn is_non_srgb_rgb(icc: &[u8]) -> bool {
    transform_to_srgb(icc).is_some()
}

/// Whether `icc` is a CMYK ICC profile `moxcms` reads.
pub fn is_cmyk(icc: &[u8]) -> bool {
    icc.get(16..20) == Some(b"CMYK")
        && ColorProfile::new_from_slice(icc).is_ok_and(|p| p.color_space == DataColorSpace::Cmyk)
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
        for (dst_b, &src_b) in src[..in_chunk.len()].iter_mut().zip(in_chunk) {
            // JPEG/libjpeg stores CMYK channels inverted (255 = 0% ink, 0 = 100% ink);
            // ICC CMYK expects 0 = 0% ink, 255 = 100% ink.
            *dst_b = !src_b;
        }
        transform.transform(&src[..in_chunk.len()], out_chunk).ok()?;
        for px in out_chunk.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
    Some(out)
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
    let transform = cached_transform(icc, TransformKind::RgbToDisplayP3, |icc| {
        let profile = ColorProfile::new_from_slice(icc).ok()?;
        let p3 = ColorProfile::new_display_p3();
        let transform =
            profile.create_transform_8bit(Layout::Rgba, &p3, Layout::Rgba, TransformOptions::default()).ok()?;
        let mut mapped = [0u8; PROBE_LEN];
        transform.transform(&PROBE, &mut mapped).ok()?;
        let identity = PROBE.iter().zip(&mapped).all(|(a, b)| a.abs_diff(*b) <= 1);
        (!identity).then_some(transform)
    });
    let Some(transform) = transform else {
        return Some(false);
    };
    apply_srgb_transform(transform.as_ref(), rgba);
    Some(true)
}

/// The ICC profile standing for a PNG's `cICP` chunk (PNG 3rd ed. § 11.3.2.5), `None` when the file has none or
/// its colour space is sRGB already or one this does not convert. cICP takes precedence over `iCCP`. Only the
/// RGB, full-range forms are read (matrix coefficients 0, full range 1): Display P3 (primaries 12) and
/// BT.2020 (primaries 9) with an sRGB / BT.709-family transfer.
pub fn png_cicp_profile(png: &[u8]) -> Option<Vec<u8>> {
    let mut rest = png.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    // The chunk must come before the first IDAT.
    while rest.len() >= 12 {
        let length = u32::from_be_bytes(rest[..4].try_into().ok()?) as usize;
        let kind = &rest[4..8];
        if kind == b"IDAT" {
            return None;
        }
        let data = rest.get(8..8usize.checked_add(length)?)?;
        if kind == b"cICP" {
            let &[primaries, transfer, matrix, range] = data else { return None };
            if matrix != 0 || range != 1 {
                return None;
            }
            let profile = match (primaries, transfer) {
                (12, 13 | 1 | 6) => ColorProfile::new_display_p3(),
                (9, 1 | 6 | 14 | 15) => ColorProfile::new_bt2020(),
                _ => return None,
            };
            return profile.encode().ok();
        }
        rest = rest.get(12usize.checked_add(length)?..)?;
    }
    None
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
