//! JPEG XL detection, header geometry, and pixel decoding.
//!
//! On macOS, decoding delegates to the system `ImageIO` and `CoreGraphics`
//! frameworks, which natively support JPEG XL (codestream and ISOBMFF
//! container), bit depths up to 16-bit / HDR, wide-gamut color spaces (Display
//! P3, Adobe RGB, ProPhoto RGB, Rec. 2020, ICC, CICP), CMYK, grayscale,
//! premultiplied/non-premultiplied alpha, orientation metadata, and progressive
//! prefixes. Pixels are rendered into a 32-bit float sRGB premultiplied
//! `CGBitmapContext` and unpremultiplied back to straight RGBA8 so wide-gamut
//! and semi-transparent pixels convert cleanly without intermediate 8-bit
//! quantization loss.

#[cfg(not(target_os = "macos"))]
use image::ImageError;
use image::ImageResult;

use crate::{Raster, Reservation};

/// Bare JPEG XL codestream signature (`0xFF 0x0A`).
const JXL_CODESTREAM_SIG: [u8; 2] = [0xff, 0x0a];

/// ISOBMFF JPEG XL container signature box (`00 00 00 0C 'J' 'X' 'L' ' ' 0D 0A 87 0A`).
const JXL_CONTAINER_SIG: [u8; 12] = [
    0x00, 0x00, 0x00, 0x0c, b'J', b'X', b'L', b' ', 0x0d, 0x0a, 0x87, 0x0a,
];

/// Returns `true` when `bytes` begins with a JPEG XL bare codestream or ISOBMFF container signature.
#[inline]
pub fn is_jxl(bytes: &[u8]) -> bool {
    bytes.starts_with(&JXL_CODESTREAM_SIG) || bytes.starts_with(&JXL_CONTAINER_SIG)
}

/// Returns `true` when `bytes` begins with an ISO-BMFF `ftyp` box with an AVIF major brand.
#[inline]
pub fn is_avif(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[4..8] == b"ftyp" && matches!(&bytes[8..12], b"avif" | b"avis")
}

/// Returns `true` when `bytes` is a format decoded via macOS ImageIO (JPEG XL or AVIF).
#[inline]
pub fn is_imageio_format(bytes: &[u8]) -> bool {
    is_jxl(bytes) || is_avif(bytes)
}

/// Returns the display `(width, height)` of a JPEG XL or AVIF image (with EXIF/codestream
/// orientation 5..=8 swapping width and height), or `None` if `bytes` is not valid/supported.
pub fn jxl_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if !is_imageio_format(bytes) {
        return None;
    }
    let (w, h, orientation) = jxl_geometry(bytes).ok()?;
    let dims = if matches!(orientation, 5..=8) { (h, w) } else { (w, h) };
    (dims.0 > 0 && dims.1 > 0).then_some(dims)
}

pub fn jxl_geometry(bytes: &[u8]) -> ImageResult<(u32, u32, u8)> {
    #[cfg(target_os = "macos")]
    {
        if is_jxl(bytes) {
            return jxl_rs::geometry(bytes).or_else(|_| macos::geometry(bytes));
        }
        return macos::geometry(bytes);
    }
    #[cfg(not(target_os = "macos"))]
    {
        if is_jxl(bytes) {
            return jxl_rs::geometry(bytes);
        }
        Err(unsupported())
    }
}

pub(crate) enum ImageIoDecoded {
    Animated(Raster),
    Still {
        width: u32,
        height: u32,
        exif_orientation: u8,
        oriented: bool,
        rgba: Vec<u8>,
    },
}

pub(crate) fn decode_imageio(
    bytes: &[u8],
    charge_slot: &mut Option<Reservation>,
    max_alloc: usize,
) -> ImageResult<ImageIoDecoded> {
    if is_jxl(bytes) {
        return jxl_rs::decode_jxl(bytes, charge_slot, max_alloc);
    }
    if is_avif(bytes) {
        #[cfg(target_os = "macos")]
        {
            return macos::decode_avif(bytes, charge_slot, max_alloc);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (charge_slot, max_alloc);
            return Err(unsupported());
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (charge_slot, max_alloc);
        Err(macos::decode_err("not a JPEG XL or AVIF image"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (charge_slot, max_alloc);
        Err(unsupported())
    }
}

pub(crate) fn is_animated_jxl(bytes: &[u8]) -> bool {
    is_jxl(bytes) && jxl_rs::is_animated(bytes)
}

pub(crate) fn is_animated_avif(bytes: &[u8]) -> bool {
    #[cfg(target_os = "macos")]
    {
        return is_avif(bytes) && macos::is_animated(bytes);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = bytes;
        false
    }
}

pub struct JxlTrack {
    pub width: u32,
    pub height: u32,
    pub orientation: u8,
    pub animated: bool,
    pub repetition_count: f64,
    pub frames: Vec<(i64, Option<u64>)>,
}

pub fn jxl_track(bytes: &[u8], finished: bool) -> Result<Option<JxlTrack>, String> {
    if bytes.len() < 2 {
        return if finished { Err("incomplete image data".into()) } else { Ok(None) };
    }
    let container_prefix_ok = JXL_CONTAINER_SIG.starts_with(&bytes[..bytes.len().min(JXL_CONTAINER_SIG.len())]);
    if !bytes.starts_with(&JXL_CODESTREAM_SIG) && !container_prefix_ok {
        return Err("image data does not match its declared type".into());
    }
    if !finished && !bytes.starts_with(&JXL_CODESTREAM_SIG) && bytes.len() < JXL_CONTAINER_SIG.len() {
        return Ok(None);
    }
    jxl_rs::track_info(bytes, finished)
}

pub fn decode_jxl_frame(bytes: &[u8], index: u32, max_alloc: usize) -> ImageResult<(u32, u32, u8, Vec<u8>)> {
    jxl_rs::decode_frame(bytes, index, max_alloc)
}

#[inline]
pub fn avif_supported() -> bool {
    cfg!(target_os = "macos")
}

pub fn avif_track(bytes: &[u8], finished: bool) -> Result<Option<JxlTrack>, String> {
    if bytes.len() < 8 {
        return if finished { Err("incomplete image data".into()) } else { Ok(None) };
    }
    if &bytes[4..8] != b"ftyp" {
        return Err("image data does not match its declared type".into());
    }
    if bytes.len() < 12 {
        return if finished { Err("incomplete image data".into()) } else { Ok(None) };
    }
    if !is_avif(bytes) {
        return Err("image data does not match its declared type".into());
    }
    #[cfg(target_os = "macos")]
    {
        return macos::avif_track(bytes, finished);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = finished;
        Err("AVIF decoding is not supported".into())
    }
}

pub fn decode_avif_frame(bytes: &[u8], index: u32, max_alloc: usize) -> ImageResult<(u32, u32, u8, Vec<u8>)> {
    #[cfg(target_os = "macos")]
    {
        return macos::decode_rgba_at(bytes, index as usize, max_alloc);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (bytes, index, max_alloc);
        Err(unsupported())
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn decode_animated_gif_imageio(
    bytes: &[u8],
    max_frames: usize,
) -> Option<(u32, u32, Vec<(Vec<u8>, u32)>)> {
    macos::decode_animated_gif(bytes, max_frames)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn decode_animated_gif_imageio(
    _bytes: &[u8],
    _max_frames: usize,
) -> Option<(u32, u32, Vec<(Vec<u8>, u32)>)> {
    None
}

/// Decodes a still WebP image using macOS ImageIO (Apple's NEON-accelerated libwebp),
/// returning `(width, height, exif_orientation, rgba8)`. Returns `None` on non-macOS or if
/// ImageIO declines the file (caller falls back to `image-webp`).
#[cfg(target_os = "macos")]
pub(crate) fn decode_webp_imageio(bytes: &[u8], max_alloc: usize) -> Option<(u32, u32, u8, Vec<u8>)> {
    macos::decode_webp(bytes, max_alloc).ok()
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn decode_webp_imageio(_bytes: &[u8], _max_alloc: usize) -> Option<(u32, u32, u8, Vec<u8>)> {
    None
}

#[cfg(not(target_os = "macos"))]
fn unsupported() -> ImageError {
    ImageError::Unsupported(image::error::UnsupportedError::from_format_and_kind(
        image::error::ImageFormatHint::Name("JPEG XL".into()),
        image::error::UnsupportedErrorKind::Format(image::error::ImageFormatHint::Name("JPEG XL".into())),
    ))
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::{Arc, LazyLock, Mutex, OnceLock};

    use image::{ImageError, ImageResult};

    use crate::apng::LazyFrameSource;
    use crate::{AnimatedRaster, CacheKey, PageRasters, Pixels, capture, limit, rgba_bytes};

    type CFAllocatorRef = *const c_void;
    type CFTypeRef = *const c_void;
    type CFDataRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFNumberRef = *const c_void;
    type CGImageSourceRef = *const c_void;
    type CGImageRef = *const c_void;
    type CGColorSpaceRef = *const c_void;
    type CGContextRef = *const c_void;

    const K_CF_NUMBER_SINT32_TYPE: isize = 3;
    const K_CF_NUMBER_FLOAT64_TYPE: isize = 6;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    // CoreGraphics bitmap flags (CGImageAlphaInfo + CGBitmapInfo).
    const K_CG_IMAGE_ALPHA_NONE: u32 = 0;
    const K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST: u32 = 1;
    const K_CG_IMAGE_ALPHA_NONE_SKIP_LAST: u32 = 5;
    const K_CG_IMAGE_ALPHA_NONE_SKIP_FIRST: u32 = 6;
    const K_CG_BITMAP_FLOAT_COMPONENTS: u32 = 1 << 8;
    #[cfg(target_endian = "little")]
    const K_CG_BITMAP_BYTE_ORDER_32_HOST: u32 = 2 << 12; // kCGBitmapByteOrder32Little
    #[cfg(target_endian = "big")]
    const K_CG_BITMAP_BYTE_ORDER_32_HOST: u32 = 4 << 12; // kCGBitmapByteOrder32Big
    const K_CG_BLEND_MODE_COPY: i32 = 17;

    /// Process-global cached sRGB `CGColorSpaceRef` (thread-safe, immortal).
    struct ImmortalCf(CFTypeRef);
    // SAFETY: CoreGraphics `CGColorSpace` and immutable `CFString` constants are thread-safe.
    unsafe impl Send for ImmortalCf {}
    unsafe impl Sync for ImmortalCf {}

    static SRGB_COLOR_SPACE: std::sync::LazyLock<ImmortalCf> = std::sync::LazyLock::new(|| {
        // SAFETY: `kCGColorSpaceSRGB` is a valid CoreGraphics constant.
        ImmortalCf(unsafe { CGColorSpaceCreateWithName(kCGColorSpaceSRGB) })
    });

    static CF_KEY_AVIS: std::sync::LazyLock<ImmortalCf> = std::sync::LazyLock::new(|| {
        let s = b"{AVIS}";
        ImmortalCf(unsafe {
            CFStringCreateWithBytes(ptr::null(), s.as_ptr(), s.len() as isize, K_CF_STRING_ENCODING_UTF8, false)
        })
    });

    static CF_KEY_LOOP_COUNT: std::sync::LazyLock<ImmortalCf> = std::sync::LazyLock::new(|| {
        let s = b"LoopCount";
        ImmortalCf(unsafe {
            CFStringCreateWithBytes(ptr::null(), s.as_ptr(), s.len() as isize, K_CF_STRING_ENCODING_UTF8, false)
        })
    });

    /// Fixed-point 16-bit reciprocal table for fast integer unpremultiplication:
    /// `round(255 * 65536 / a)` for `a in 1..=254`.
    static UNPREMUL_LUT: [u32; 256] = {
        let mut lut = [0u32; 256];
        let mut a = 1usize;
        while a < 255 {
            lut[a] = (255 * 65536 + (a / 2)) as u32 / (a as u32);
            a += 1;
        }
        lut[255] = 65536;
        lut
    };

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFAllocatorNull: CFAllocatorRef;
        fn CFRelease(cf: CFTypeRef);
        fn CFDataCreate(allocator: CFAllocatorRef, bytes: *const u8, length: isize) -> CFDataRef;
        fn CFDataCreateWithBytesNoCopy(
            allocator: CFAllocatorRef,
            bytes: *const u8,
            length: isize,
            bytes_deallocator: CFAllocatorRef,
        ) -> CFDataRef;
        fn CFDictionaryGetValue(dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
        fn CFNumberGetValue(number: CFNumberRef, the_type: isize, value_ptr: *mut c_void) -> bool;
        fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut u8,
            buffer_size: isize,
            encoding: u32,
        ) -> bool;
        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external_representation: bool,
        ) -> CFStringRef;
    }

    #[link(name = "ImageIO", kind = "framework")]
    unsafe extern "C" {
        static kCGImagePropertyPixelWidth: CFStringRef;
        static kCGImagePropertyPixelHeight: CFStringRef;
        static kCGImagePropertyOrientation: CFStringRef;
        static kCGImagePropertyProfileName: CFStringRef;
        static kCGImagePropertyGIFDictionary: CFStringRef;
        static kCGImagePropertyGIFUnclampedDelayTime: CFStringRef;
        static kCGImagePropertyGIFDelayTime: CFStringRef;

        fn CGImageSourceCreateWithData(data: CFDataRef, options: CFDictionaryRef) -> CGImageSourceRef;
        fn CGImageSourceGetCount(isrc: CGImageSourceRef) -> usize;
        fn CGImageSourceCopyProperties(isrc: CGImageSourceRef, options: CFDictionaryRef) -> CFDictionaryRef;
        fn CGImageSourceCopyPropertiesAtIndex(
            isrc: CGImageSourceRef,
            index: usize,
            options: CFDictionaryRef,
        ) -> CFDictionaryRef;
        fn CGImageSourceCreateImageAtIndex(
            isrc: CGImageSourceRef,
            index: usize,
            options: CFDictionaryRef,
        ) -> CGImageRef;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        static kCGColorSpaceSRGB: CFStringRef;

        fn CGColorSpaceCreateWithName(name: CFStringRef) -> CGColorSpaceRef;
        fn CGImageCreateCopyWithColorSpace(image: CGImageRef, space: CGColorSpaceRef) -> CGImageRef;
        fn CGImageGetWidth(image: CGImageRef) -> usize;
        fn CGImageGetHeight(image: CGImageRef) -> usize;
        fn CGImageGetBitsPerComponent(image: CGImageRef) -> usize;
        fn CGImageGetAlphaInfo(image: CGImageRef) -> u32;
        fn CGBitmapContextCreate(
            data: *mut c_void,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: CGColorSpaceRef,
            bitmap_info: u32,
        ) -> CGContextRef;
        fn CGContextSetBlendMode(c: CGContextRef, mode: i32);
        fn CGContextDrawImage(c: CGContextRef, rect: CGRect, image: CGImageRef);
    }

    /// RAII guard for any CoreFoundation / CoreGraphics / ImageIO object released with `CFRelease`.
    struct CfGuard(CFTypeRef);

    // SAFETY: Immutable CF/CG/ImageIO objects (`CGImageSourceRef` under a Mutex) can be sent across threads.
    unsafe impl Send for CfGuard {}

    impl CfGuard {
        fn new(ptr: CFTypeRef) -> Option<Self> {
            (!ptr.is_null()).then_some(Self(ptr))
        }

        fn as_ptr(&self) -> CFTypeRef {
            self.0
        }
    }

    impl Drop for CfGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is a non-null owned CF/CG object from a Create/Copy call.
                unsafe { CFRelease(self.0) };
            }
        }
    }

    pub(super) fn decode_err(msg: &'static str) -> ImageError {
        ImageError::Decoding(image::error::DecodingError::new(
            image::error::ImageFormatHint::Name("JPEG XL".into()),
            msg,
        ))
    }

    fn dict_i32(dict: CFDictionaryRef, key: CFStringRef) -> Option<i32> {
        // SAFETY: `dict` is a valid CFDictionaryRef and `key` is a valid CFStringRef constant.
        let val = unsafe { CFDictionaryGetValue(dict, key) };
        if val.is_null() {
            return None;
        }
        let mut out: i32 = 0;
        // SAFETY: `val` is a CFNumberRef for numeric ImageIO properties; `out` is a valid i32 pointer.
        let ok = unsafe { CFNumberGetValue(val, K_CF_NUMBER_SINT32_TYPE, (&mut out as *mut i32).cast()) };
        ok.then_some(out)
    }

    fn dict_string(dict: CFDictionaryRef, key: CFStringRef) -> Option<String> {
        // SAFETY: `dict` is a valid CFDictionaryRef and `key` is a valid CFStringRef constant.
        let val = unsafe { CFDictionaryGetValue(dict, key) };
        if val.is_null() {
            return None;
        }
        let mut buf = [0u8; 256];
        // SAFETY: `val` is a CFStringRef for string ImageIO properties; `buf` is valid for 256 bytes.
        let ok = unsafe {
            CFStringGetCString(val, buf.as_mut_ptr(), buf.len() as isize, K_CF_STRING_ENCODING_UTF8)
        };
        if !ok {
            return None;
        }
        let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        std::str::from_utf8(&buf[..nul]).ok().map(str::to_owned)
    }

    fn create_owned_source_unchecked(bytes: &[u8]) -> ImageResult<CfGuard> {
        let len = isize::try_from(bytes.len()).map_err(|_| limit())?;
        // SAFETY: `bytes.as_ptr()` is valid for `len` bytes; `CFDataCreate` copies into CF-owned storage
        // so the returned `CGImageSourceRef` can outlive `bytes` across lazy frames / session calls.
        let data = CfGuard::new(unsafe { CFDataCreate(ptr::null(), bytes.as_ptr(), len) })
            .ok_or_else(|| decode_err("CFDataCreate failed"))?;
        // SAFETY: `data.as_ptr()` is a valid CFDataRef.
        let src = CfGuard::new(unsafe { CGImageSourceCreateWithData(data.as_ptr(), ptr::null()) })
            .ok_or_else(|| decode_err("CGImageSourceCreateWithData failed"))?;
        Ok(src)
    }

    fn create_source_unchecked(bytes: &[u8]) -> ImageResult<CfGuard> {
        let len = isize::try_from(bytes.len()).map_err(|_| limit())?;
        // SAFETY: `bytes.as_ptr()` is valid for `len` bytes and outlives the returned
        // `CGImageSourceRef` (and any `CGImageRef` drawn synchronously from it);
        // `kCFAllocatorNull` avoids copying the entire encoded file buffer.
        let data = CfGuard::new(unsafe {
            CFDataCreateWithBytesNoCopy(ptr::null(), bytes.as_ptr(), len, kCFAllocatorNull)
        })
        .ok_or_else(|| decode_err("CFDataCreateWithBytesNoCopy failed"))?;
        // SAFETY: `data.as_ptr()` is a valid CFDataRef.
        let src = CfGuard::new(unsafe { CGImageSourceCreateWithData(data.as_ptr(), ptr::null()) })
            .ok_or_else(|| decode_err("CGImageSourceCreateWithData failed"))?;
        Ok(src)
    }

    fn create_source(bytes: &[u8]) -> ImageResult<CfGuard> {
        if !super::is_imageio_format(bytes) {
            return Err(decode_err("not a JPEG XL or AVIF image"));
        }
        create_source_unchecked(bytes)
    }

    pub(super) fn decode_webp(bytes: &[u8], max_alloc: usize) -> ImageResult<(u32, u32, u8, Vec<u8>)> {
        let src = create_source_unchecked(bytes)?;
        decode_rgba_from_src(&src, 0, max_alloc)
    }

    pub(super) fn geometry(bytes: &[u8]) -> ImageResult<(u32, u32, u8)> {
        let src = create_source(bytes)?;
        geometry_from_src(&src)
    }

    fn geometry_from_src(src: &CfGuard) -> ImageResult<(u32, u32, u8)> {
        // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef.
        let props = CfGuard::new(unsafe { CGImageSourceCopyPropertiesAtIndex(src.as_ptr(), 0, ptr::null()) });

        let (mut width, mut height, mut orientation) = (0u32, 0u32, 1u8);
        if let Some(props) = props {
            // SAFETY: extern ImageIO CFStringRef constants are always valid.
            let (k_w, k_h, k_o) = unsafe {
                (
                    kCGImagePropertyPixelWidth,
                    kCGImagePropertyPixelHeight,
                    kCGImagePropertyOrientation,
                )
            };
            if let Some(w) = dict_i32(props.as_ptr(), k_w).filter(|&v| v > 0) {
                width = w as u32;
            }
            if let Some(h) = dict_i32(props.as_ptr(), k_h).filter(|&v| v > 0) {
                height = h as u32;
            }
            if let Some(o) = dict_i32(props.as_ptr(), k_o).filter(|&v| (1..=8).contains(&v)) {
                orientation = o as u8;
            }
        }

        if width == 0 || height == 0 {
            // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef.
            let img = CfGuard::new(unsafe { CGImageSourceCreateImageAtIndex(src.as_ptr(), 0, ptr::null()) })
                .ok_or_else(|| decode_err("JPEG XL image has no decodable frame"))?;
            // SAFETY: `img.as_ptr()` is a valid CGImageRef.
            let (w, h) = unsafe { (CGImageGetWidth(img.as_ptr()), CGImageGetHeight(img.as_ptr())) };
            width = u32::try_from(w).map_err(|_| limit())?;
            height = u32::try_from(h).map_err(|_| limit())?;
        }

        if width == 0 || height == 0 {
            return Err(decode_err("JPEG XL image has zero dimensions"));
        }
        rgba_bytes(width.into(), height.into())?;
        Ok((width, height, orientation))
    }

    pub(super) fn decode_rgba(bytes: &[u8], max_alloc: usize) -> ImageResult<(u32, u32, u8, Vec<u8>)> {
        decode_rgba_at(bytes, 0, max_alloc)
    }

    #[inline]
    fn cg_image_is_opaque(img: &CfGuard) -> bool {
        // SAFETY: `img.as_ptr()` is a valid CGImageRef.
        let info = unsafe { CGImageGetAlphaInfo(img.as_ptr()) };
        matches!(
            info,
            K_CG_IMAGE_ALPHA_NONE | K_CG_IMAGE_ALPHA_NONE_SKIP_LAST | K_CG_IMAGE_ALPHA_NONE_SKIP_FIRST
        )
    }

    /// Unpremultiplies straight RGBA8 in-place using a fixed-point reciprocal LUT (skipping
    /// fully transparent/opaque pixels).
    #[inline]
    fn unpremultiply_rgba8(rgba: &mut [u8]) {
        for px in rgba.chunks_exact_mut(4) {
            let a = px[3];
            if a == 255 {
                continue;
            }
            if a == 0 {
                px[0] = 0;
                px[1] = 0;
                px[2] = 0;
            } else {
                let inv = UNPREMUL_LUT[usize::from(a)];
                px[0] = ((u32::from(px[0]) * inv + 0x8000) >> 16).min(255) as u8;
                px[1] = ((u32::from(px[1]) * inv + 0x8000) >> 16).min(255) as u8;
                px[2] = ((u32::from(px[2]) * inv + 0x8000) >> 16).min(255) as u8;
            }
        }
    }

    fn unpremultiply_f32_to_rgba8(float_buf: &[f32], expected_rgba: usize, opaque: bool) -> Vec<u8> {
        let mut rgba: Vec<u8> = Vec::with_capacity(expected_rgba);
        if opaque {
            #[cfg(target_arch = "aarch64")]
            unsafe {
                use std::arch::aarch64::*;
                let pixels = expected_rgba / 4;
                let dst_ptr: *mut u8 = rgba.as_mut_ptr();
                let src_ptr = float_buf.as_ptr();
                let vzero = vdupq_n_f32(0.0);
                let vone = vdupq_n_f32(1.0);
                let v255 = vdupq_n_f32(255.0);
                let vhalf = vdupq_n_f32(0.5);
                let mut i = 0usize;
                while i + 4 <= pixels {
                    let base = src_ptr.add(i * 4);
                    let p0 = vaddq_f32(vmulq_f32(vminq_f32(vmaxq_f32(vld1q_f32(base), vzero), vone), v255), vhalf);
                    let p1 = vaddq_f32(vmulq_f32(vminq_f32(vmaxq_f32(vld1q_f32(base.add(4)), vzero), vone), v255), vhalf);
                    let p2 = vaddq_f32(vmulq_f32(vminq_f32(vmaxq_f32(vld1q_f32(base.add(8)), vzero), vone), v255), vhalf);
                    let p3 = vaddq_f32(vmulq_f32(vminq_f32(vmaxq_f32(vld1q_f32(base.add(12)), vzero), vone), v255), vhalf);
                    let u01 = vcombine_u16(vmovn_u32(vcvtq_u32_f32(p0)), vmovn_u32(vcvtq_u32_f32(p1)));
                    let u23 = vcombine_u16(vmovn_u32(vcvtq_u32_f32(p2)), vmovn_u32(vcvtq_u32_f32(p3)));
                    let bytes = vcombine_u8(vmovn_u16(u01), vmovn_u16(u23));
                    vst1q_u8(dst_ptr.add(i * 4), bytes);
                    i += 4;
                }
                while i < pixels {
                    let s = &float_buf[i * 4..i * 4 + 4];
                    let d = dst_ptr.add(i * 4);
                    *d = f32_to_u8(s[0]);
                    *d.add(1) = f32_to_u8(s[1]);
                    *d.add(2) = f32_to_u8(s[2]);
                    *d.add(3) = 255;
                    i += 1;
                }
                rgba.set_len(expected_rgba);
                return rgba;
            }
            #[cfg(not(target_arch = "aarch64"))]
            {
                rgba.resize(expected_rgba, 0);
                for (dst, px) in rgba.chunks_exact_mut(4).zip(float_buf.chunks_exact(4)) {
                    dst[0] = f32_to_u8(px[0]);
                    dst[1] = f32_to_u8(px[1]);
                    dst[2] = f32_to_u8(px[2]);
                    dst[3] = 255;
                }
                return rgba;
            }
        }
        rgba.resize(expected_rgba, 0);
        for (dst, px) in rgba.chunks_exact_mut(4).zip(float_buf.chunks_exact(4)) {
            let a = px[3];
            if !a.is_finite() || a <= 0.0 {
                // Already zeroed.
            } else if a >= 1.0 {
                dst[0] = f32_to_u8(px[0]);
                dst[1] = f32_to_u8(px[1]);
                dst[2] = f32_to_u8(px[2]);
                dst[3] = 255;
            } else {
                let inv_a = 1.0 / a;
                dst[0] = f32_to_u8(px[0] * inv_a);
                dst[1] = f32_to_u8(px[1] * inv_a);
                dst[2] = f32_to_u8(px[2] * inv_a);
                dst[3] = f32_to_u8(a);
            }
        }
        rgba
    }

    fn draw_cg_image(
        draw_img: &CfGuard,
        w_usize: usize,
        h_usize: usize,
        expected_rgba: usize,
        color_space: CGColorSpaceRef,
        use_8bit: bool,
        float_buf: &mut Vec<f32>,
    ) -> ImageResult<Vec<u8>> {
        let opaque = cg_image_is_opaque(draw_img);
        let rect = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: w_usize as f64, height: h_usize as f64 },
        };
        if use_8bit {
            let mut rgba = vec![0u8; expected_rgba];
            let bytes_per_row = w_usize.checked_mul(4).ok_or_else(limit)?;
            // SAFETY: `rgba` is sized `w * h * 4` bytes and outlives `ctx`.
            let ctx = CfGuard::new(unsafe {
                CGBitmapContextCreate(
                    rgba.as_mut_ptr().cast(),
                    w_usize,
                    h_usize,
                    8,
                    bytes_per_row,
                    color_space,
                    K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST,
                )
            })
            .ok_or_else(|| decode_err("CGBitmapContextCreate failed"))?;
            // SAFETY: `ctx` and `draw_img` are valid.
            unsafe {
                CGContextSetBlendMode(ctx.as_ptr(), K_CG_BLEND_MODE_COPY);
                CGContextDrawImage(ctx.as_ptr(), rect, draw_img.as_ptr());
            }
            drop(ctx);
            if !opaque {
                unpremultiply_rgba8(&mut rgba);
            }
            Ok(rgba)
        } else {
            let float_count = w_usize
                .checked_mul(h_usize)
                .and_then(|n| n.checked_mul(4))
                .ok_or_else(limit)?;
            let bytes_per_row = w_usize.checked_mul(16).ok_or_else(limit)?;
            if float_buf.len() != float_count {
                float_buf.resize(float_count, 0.0f32);
            }
            let bitmap_info =
                K_CG_BITMAP_FLOAT_COMPONENTS | K_CG_BITMAP_BYTE_ORDER_32_HOST | K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST;
            // SAFETY: `float_buf` is allocated with `width * height * 4` f32s (`bytes_per_row * height` bytes),
            // and outlives `ctx`.
            let ctx = CfGuard::new(unsafe {
                CGBitmapContextCreate(
                    float_buf.as_mut_ptr().cast(),
                    w_usize,
                    h_usize,
                    32,
                    bytes_per_row,
                    color_space,
                    bitmap_info,
                )
            })
            .ok_or_else(|| decode_err("CGBitmapContextCreate failed"))?;
            // SAFETY: `ctx` and `draw_img` are valid CGContextRef and CGImageRef.
            unsafe {
                CGContextSetBlendMode(ctx.as_ptr(), K_CG_BLEND_MODE_COPY);
                CGContextDrawImage(ctx.as_ptr(), rect, draw_img.as_ptr());
            }
            drop(ctx);
            Ok(unpremultiply_f32_to_rgba8(float_buf, expected_rgba, opaque))
        }
    }

    struct AvifSession {
        key: CacheKey,
        src: CfGuard,
    }

    const MAX_AVIF_SESSIONS: usize = 4;

    static AVIF_SESSIONS: LazyLock<Mutex<Vec<AvifSession>>> = LazyLock::new(|| Mutex::new(Vec::new()));

    pub(super) fn decode_rgba_at(bytes: &[u8], index: usize, max_alloc: usize) -> ImageResult<(u32, u32, u8, Vec<u8>)> {
        if !super::is_imageio_format(bytes) {
            return Err(decode_err("not a JPEG XL or AVIF image"));
        }
        let key = CacheKey::of(bytes);
        let mut sessions = AVIF_SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
        let pos = if let Some(pos) = sessions.iter().position(|s| s.key == key) {
            pos
        } else {
            let src = create_owned_source_unchecked(bytes)?;
            if sessions.len() >= MAX_AVIF_SESSIONS {
                sessions.remove(0);
            }
            sessions.push(AvifSession { key, src });
            sessions.len() - 1
        };
        // Move to back (MRU).
        let session = sessions.remove(pos);
        let res = decode_rgba_from_src(&session.src, index, max_alloc);
        sessions.push(session);
        res
    }

    fn decode_rgba_from_src(src: &CfGuard, index: usize, max_alloc: usize) -> ImageResult<(u32, u32, u8, Vec<u8>)> {
        // Read orientation and profile name metadata before decoding pixels.
        let mut orientation = 1u8;
        let mut profile_name = None;
        // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef.
        if let Some(props) = CfGuard::new(unsafe { CGImageSourceCopyPropertiesAtIndex(src.as_ptr(), index, ptr::null()) }) {
            // SAFETY: extern ImageIO CFStringRef constants are valid.
            let (k_o, k_p) = unsafe { (kCGImagePropertyOrientation, kCGImagePropertyProfileName) };
            if let Some(o) = dict_i32(props.as_ptr(), k_o).filter(|&v| (1..=8).contains(&v)) {
                orientation = o as u8;
            }
            profile_name = dict_string(props.as_ptr(), k_p);
        }

        // Apple ImageIO tags JXL images with sRGB/BT.709 primaries and unspecified transfer as
        // `QuickTime 'nclc' Video (1,2,2)`, which CoreGraphics decodes with a ~1.961 transfer curve
        // instead of sRGB. Similarly, `RGB_D65_202_Rel_709` uses Apple's display curve instead of
        // the ITU-R BT.2020 OETF used by CSS Color 4 / Chrome.
        let is_quicktime_nclc_srgb = profile_name
            .as_deref()
            .is_some_and(|s| s.starts_with("QuickTime 'nclc' Video (1,2,"));
        let is_rec2020_709 = profile_name.as_deref() == Some("RGB_D65_202_Rel_709");

        // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef.
        let img = CfGuard::new(unsafe { CGImageSourceCreateImageAtIndex(src.as_ptr(), index, ptr::null()) })
            .ok_or_else(|| decode_err("CGImageSourceCreateImageAtIndex failed"))?;

        // SAFETY: `img.as_ptr()` is a valid CGImageRef.
        let (w_usize, h_usize, bpc) = unsafe {
            (
                CGImageGetWidth(img.as_ptr()),
                CGImageGetHeight(img.as_ptr()),
                CGImageGetBitsPerComponent(img.as_ptr()),
            )
        };
        let width = u32::try_from(w_usize).map_err(|_| limit())?;
        let height = u32::try_from(h_usize).map_err(|_| limit())?;
        if width == 0 || height == 0 {
            return Err(decode_err("JPEG XL decoded zero dimensions"));
        }
        if !capture::surface(width.into(), height.into(), 5) {
            return Err(limit());
        }
        let expected_rgba = rgba_bytes(width.into(), height.into())?;
        if expected_rgba > max_alloc {
            return Err(limit());
        }

        let color_space = SRGB_COLOR_SPACE.0;
        if color_space.is_null() {
            return Err(decode_err("CGColorSpaceCreateWithName(sRGB) failed"));
        }

        // Re-tag the image as sRGB when we want CoreGraphics to pass through its RGB samples
        // without applying a mismatched QuickTime/BT.709 transfer curve.
        let draw_img = if is_quicktime_nclc_srgb || is_rec2020_709 {
            // SAFETY: `img` and `color_space` are valid CGImageRef and CGColorSpaceRef.
            CfGuard::new(unsafe { CGImageCreateCopyWithColorSpace(img.as_ptr(), color_space) })
                .unwrap_or(img)
        } else {
            img
        };

        let use_8bit = bpc <= 8
            && (is_quicktime_nclc_srgb
                || is_rec2020_709
                || profile_name.as_deref().is_none_or(|n| n.contains("sRGB")));

        let mut float_buf = Vec::new();
        let mut rgba = draw_cg_image(&draw_img, w_usize, h_usize, expected_rgba, color_space, use_8bit, &mut float_buf)?;
        if is_rec2020_709 {
            if let Some(xform) = crate::icc::cicp_transform_to_srgb(crate::icc::CicpSpace::Bt2020) {
                crate::icc::apply_srgb_transform(&xform, &mut rgba);
            }
        }
        debug_assert_eq!(rgba.len(), expected_rgba);
        Ok((width, height, orientation, rgba))
    }

    #[inline(always)]
    fn f32_to_u8(v: f32) -> u8 {
        if !v.is_finite() || v <= 0.0 {
            0
        } else if v >= 1.0 {
            255
        } else {
            (v * 255.0 + 0.5) as u8
        }
    }

    fn dict_f64(dict: CFDictionaryRef, key: CFStringRef) -> Option<f64> {
        // SAFETY: `dict` is a valid CFDictionaryRef and `key` is a valid CFStringRef constant.
        let val = unsafe { CFDictionaryGetValue(dict, key) };
        if val.is_null() {
            return None;
        }
        let mut out: f64 = 0.0;
        // SAFETY: `val` is a CFNumberRef for numeric ImageIO properties; `out` is a valid f64 pointer.
        let ok = unsafe { CFNumberGetValue(val, K_CF_NUMBER_FLOAT64_TYPE, (&mut out as *mut f64).cast()) };
        ok.then_some(out)
    }

    pub(super) fn is_animated(bytes: &[u8]) -> bool {
        let Ok(src) = create_source(bytes) else { return false };
        // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef.
        unsafe { CGImageSourceGetCount(src.as_ptr()) > 1 }
    }

    pub(super) fn avif_track(bytes: &[u8], finished: bool) -> Result<Option<super::JxlTrack>, String> {
        let src = match create_source(bytes) {
            Ok(src) => src,
            Err(_) if !finished => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef.
        let count = unsafe { CGImageSourceGetCount(src.as_ptr()) };
        if count == 0 {
            return if finished {
                Err("AVIF image has no decodable frame".into())
            } else {
                Ok(None)
            };
        }
        let (width, height, orientation) = match geometry_from_src(&src) {
            Ok(g) => g,
            Err(_) if !finished => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        if count == 1 {
            return Ok(Some(super::JxlTrack {
                width,
                height,
                orientation,
                animated: false,
                repetition_count: 0.0,
                frames: vec![(0, None)],
            }));
        }
        let k_avis = CF_KEY_AVIS.0;
        let k_loop_count = CF_KEY_LOOP_COUNT.0;
        let mut repetition_count = f64::INFINITY;
        if !k_avis.is_null() && !k_loop_count.is_null() {
            // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef.
            if let Some(top) = CfGuard::new(unsafe { CGImageSourceCopyProperties(src.as_ptr(), ptr::null()) }) {
                // SAFETY: `top` is a valid CFDictionaryRef.
                let avis_dict = unsafe { CFDictionaryGetValue(top.as_ptr(), k_avis) };
                if !avis_dict.is_null() {
                    if let Some(loops) = dict_i32(avis_dict, k_loop_count).filter(|&v| v > 0) {
                        repetition_count = f64::from(loops);
                    }
                }
            }
        }
        let mut frames = Vec::with_capacity(count);
        let mut timestamp = 0i64;
        // SAFETY: extern ImageIO CFStringRef constants are always valid.
        let (k_gif, k_unclamped, k_delay) = unsafe {
            (
                kCGImagePropertyGIFDictionary,
                kCGImagePropertyGIFUnclampedDelayTime,
                kCGImagePropertyGIFDelayTime,
            )
        };
        for i in 0..count {
            let mut delay_us = 100_000u64;
            // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef and `i < count`.
            if let Some(props) = CfGuard::new(unsafe { CGImageSourceCopyPropertiesAtIndex(src.as_ptr(), i, ptr::null()) }) {
                let avis_dict = if !k_avis.is_null() {
                    unsafe { CFDictionaryGetValue(props.as_ptr(), k_avis) }
                } else {
                    ptr::null()
                };
                // SAFETY: `props` is a valid CFDictionaryRef.
                let gif_dict = unsafe { CFDictionaryGetValue(props.as_ptr(), k_gif) };
                let dict = if !avis_dict.is_null() { avis_dict } else { gif_dict };
                if !dict.is_null() {
                    if let Some(secs) = dict_f64(dict, k_unclamped).or_else(|| dict_f64(dict, k_delay)) {
                        if secs.is_finite() && secs >= 0.0 {
                            delay_us = (secs * 1_000_000.0).round().min(u64::MAX as f64) as u64;
                        }
                    }
                }
            }
            frames.push((timestamp, Some(delay_us)));
            timestamp = timestamp.saturating_add(delay_us as i64);
        }
        Ok(Some(super::JxlTrack {
            width,
            height,
            orientation,
            animated: true,
            repetition_count,
            frames,
        }))
    }

    /// Decodes an animated GIF or AVIF sequence via macOS ImageIO.
    fn decode_animated_imageio_from_src(
        src: &CfGuard,
        count: usize,
    ) -> Option<(u32, u32, u32, Vec<(Vec<u8>, u32)>)> {
        if count < 2 {
            return None;
        }
        let k_avis = CF_KEY_AVIS.0;
        let k_loop_count = CF_KEY_LOOP_COUNT.0;
        let mut num_plays = 0u32;
        if !k_avis.is_null() && !k_loop_count.is_null() {
            // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef.
            if let Some(top) = CfGuard::new(unsafe { CGImageSourceCopyProperties(src.as_ptr(), ptr::null()) }) {
                // SAFETY: `top` is a valid CFDictionaryRef.
                let avis_dict = unsafe { CFDictionaryGetValue(top.as_ptr(), k_avis) };
                if !avis_dict.is_null() {
                    if let Some(loops) = dict_i32(avis_dict, k_loop_count).filter(|&v| v >= 0) {
                        num_plays = loops as u32;
                    }
                }
            }
        }
        let color_space = SRGB_COLOR_SPACE.0;
        if color_space.is_null() {
            return None;
        }
        let (mut canvas_w, mut canvas_h) = (0u32, 0u32);
        let mut out_frames = Vec::with_capacity(count);
        let mut float_buf: Vec<f32> = Vec::new();
        // SAFETY: ImageIO constants are valid.
        let (k_gif, k_unclamped, k_delay, k_profile) = unsafe {
            (
                kCGImagePropertyGIFDictionary,
                kCGImagePropertyGIFUnclampedDelayTime,
                kCGImagePropertyGIFDelayTime,
                kCGImagePropertyProfileName,
            )
        };

        for i in 0..count {
            // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef and `i < count`.
            let img = CfGuard::new(unsafe { CGImageSourceCreateImageAtIndex(src.as_ptr(), i, ptr::null()) })?;
            // SAFETY: `img.as_ptr()` is a valid CGImageRef.
            let (w_usize, h_usize, bpc) = unsafe {
                (
                    CGImageGetWidth(img.as_ptr()),
                    CGImageGetHeight(img.as_ptr()),
                    CGImageGetBitsPerComponent(img.as_ptr()),
                )
            };
            let w = u32::try_from(w_usize).ok()?;
            let h = u32::try_from(h_usize).ok()?;
            if w == 0 || h == 0 {
                return None;
            }
            if i == 0 {
                canvas_w = w;
                canvas_h = h;
            } else if w != canvas_w || h != canvas_h {
                return None;
            }
            let expected_rgba = rgba_bytes(w.into(), h.into()).ok()?;

            let mut delay_ms = 0u32;
            let mut profile_name = None;
            // SAFETY: `src.as_ptr()` is valid.
            if let Some(props) = CfGuard::new(unsafe { CGImageSourceCopyPropertiesAtIndex(src.as_ptr(), i, ptr::null()) }) {
                if bpc <= 8 {
                    profile_name = dict_string(props.as_ptr(), k_profile);
                }
                // SAFETY: `props` is a valid CFDictionaryRef.
                let gif_dict = unsafe { CFDictionaryGetValue(props.as_ptr(), k_gif) };
                let avis_dict = if !k_avis.is_null() {
                    unsafe { CFDictionaryGetValue(props.as_ptr(), k_avis) }
                } else {
                    ptr::null()
                };
                let dict = if !gif_dict.is_null() { gif_dict } else { avis_dict };
                if !dict.is_null() {
                    if let Some(secs) = dict_f64(dict, k_unclamped).or_else(|| dict_f64(dict, k_delay)) {
                        if secs.is_finite() && secs > 0.0 {
                            delay_ms = (secs * 1000.0).round().min(f64::from(u32::MAX)) as u32;
                        }
                    }
                }
            }

            let use_8bit = bpc <= 8 && profile_name.as_deref().is_none_or(|n| n.contains("sRGB"));
            let rgba = draw_cg_image(&img, w_usize, h_usize, expected_rgba, color_space, use_8bit, &mut float_buf).ok()?;
            out_frames.push((rgba, delay_ms));
        }
        Some((canvas_w, canvas_h, num_plays, out_frames))
    }

    /// Fallback animated GIF decoder via macOS ImageIO when the Rust `gif` crate rejects lenient
    /// LZW streams (e.g. WPT `gif/reset-no-gce-1.html`).
    pub(super) fn decode_animated_gif(
        bytes: &[u8],
        max_frames: usize,
    ) -> Option<(u32, u32, Vec<(Vec<u8>, u32)>)> {
        let src = create_source_unchecked(bytes).ok()?;
        // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef.
        let count = unsafe { CGImageSourceGetCount(src.as_ptr()) }.min(max_frames);
        let (w, h, _, frames) = decode_animated_imageio_from_src(&src, count)?;
        Some((w, h, frames))
    }

    struct AvifLazySource {
        src: CfGuard,
        canvas_w: u32,
        canvas_h: u32,
        frame_bytes: usize,
        page: PageRasters,
    }

    impl LazyFrameSource for AvifLazySource {
        fn decode_up_to(&mut self, target_index: usize, slots: &[Arc<OnceLock<Arc<Pixels>>>]) {
            if target_index >= slots.len() || slots[target_index].get().is_some() {
                return;
            }
            let Ok((w, h, _, rgba)) = decode_rgba_from_src(&self.src, target_index, self.frame_bytes) else {
                return;
            };
            if w != self.canvas_w || h != self.canvas_h || rgba.len() != self.frame_bytes {
                return;
            }
            let Ok(charge) = self.page.reserve(rgba.capacity()) else {
                return;
            };
            let _ = slots[target_index].set(Arc::new(Pixels(rgba, charge, Default::default())));
        }
    }

    fn avif_animation_metadata(src: &CfGuard, count: usize) -> (u32, Vec<u32>) {
        let k_avis = CF_KEY_AVIS.0;
        let k_loop_count = CF_KEY_LOOP_COUNT.0;
        let mut num_plays = 0u32;
        if !k_avis.is_null() && !k_loop_count.is_null() {
            // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef.
            if let Some(top) = CfGuard::new(unsafe { CGImageSourceCopyProperties(src.as_ptr(), ptr::null()) }) {
                // SAFETY: `top` is a valid CFDictionaryRef.
                let avis_dict = unsafe { CFDictionaryGetValue(top.as_ptr(), k_avis) };
                if !avis_dict.is_null() {
                    if let Some(loops) = dict_i32(avis_dict, k_loop_count).filter(|&v| v >= 0) {
                        num_plays = loops as u32;
                    }
                }
            }
        }
        // SAFETY: ImageIO constants are valid.
        let (k_gif, k_unclamped, k_delay) = unsafe {
            (
                kCGImagePropertyGIFDictionary,
                kCGImagePropertyGIFUnclampedDelayTime,
                kCGImagePropertyGIFDelayTime,
            )
        };
        let mut delays = Vec::with_capacity(count);
        for i in 0..count {
            let mut raw_delay = 0u32;
            // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef and `i < count`.
            if let Some(props) = CfGuard::new(unsafe { CGImageSourceCopyPropertiesAtIndex(src.as_ptr(), i, ptr::null()) }) {
                let gif_dict = unsafe { CFDictionaryGetValue(props.as_ptr(), k_gif) };
                let avis_dict = if !k_avis.is_null() {
                    unsafe { CFDictionaryGetValue(props.as_ptr(), k_avis) }
                } else {
                    ptr::null()
                };
                let dict = if !gif_dict.is_null() { gif_dict } else { avis_dict };
                if !dict.is_null() {
                    if let Some(secs) = dict_f64(dict, k_unclamped).or_else(|| dict_f64(dict, k_delay)) {
                        if secs.is_finite() && secs > 0.0 {
                            raw_delay = (secs * 1000.0).round().min(f64::from(u32::MAX)) as u32;
                        }
                    }
                }
            }
            let delay_ms = if raw_delay == 0 { 100 } else { raw_delay.max(10) };
            delays.push(delay_ms);
        }
        (num_plays, delays)
    }

    pub(super) fn decode_avif(
        bytes: &[u8],
        charge_slot: &mut Option<crate::Reservation>,
        max_alloc: usize,
    ) -> ImageResult<super::ImageIoDecoded> {
        const MAX_AVIF_FRAMES: usize = 64;
        let src = create_source(bytes)?;
        // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef.
        let count = unsafe { CGImageSourceGetCount(src.as_ptr()) };
        if count >= 2 {
            let n = count.min(MAX_AVIF_FRAMES);
            let (num_plays, delays_ms) = avif_animation_metadata(&src, n);
            let (w, h, _, first_rgba) = decode_rgba_from_src(&src, 0, max_alloc)?;
            let frame_bytes = rgba_bytes(w.into(), h.into())?;
            let anchor_charge = charge_slot.take().ok_or_else(limit)?;
            if frame_bytes != anchor_charge.1 {
                *charge_slot = Some(anchor_charge);
                return Err(limit());
            }
            let page = PageRasters { used: anchor_charge.0.clone(), ..Default::default() };
            let owned_src = create_owned_source_unchecked(bytes)?;
            let frame0 = Arc::new(Pixels(first_rgba, anchor_charge, Default::default()));
            let lazy_source = AvifLazySource {
                src: owned_src,
                canvas_w: w,
                canvas_h: h,
                frame_bytes,
                page,
            };
            let (first_blob, anim) = AnimatedRaster::from_lazy(frame0, &delays_ms, num_plays, lazy_source);
            return Ok(super::ImageIoDecoded::Animated(crate::Raster {
                width: w,
                height: h,
                blob: first_blob,
                orientation: 1,
                animation: Some(Arc::new(anim)),
                density: (1.0, 1.0),
            }));
        }
        let (width, height, exif_orientation, rgba) = decode_rgba_from_src(&src, 0, max_alloc)?;
        Ok(super::ImageIoDecoded::Still {
            width,
            height,
            exif_orientation,
            oriented: false,
            rgba,
        })
    }
}

mod jxl_rs {
    use std::sync::{Arc, LazyLock, Mutex};

    use image::{ImageError, ImageResult};
    use jxl::api::{
        AlphaMode, Endianness, Event, ExtraChannel, JxlBasicInfo, JxlColorEncoding,
        JxlColorProfile, JxlColorType, JxlDataFormat, JxlDecoder, JxlDecoderOptions,
        JxlOutputBuffer, JxlPixelFormat, JxlPrimaries, JxlTransferFunction, JxlWhitePoint,
    };
    use linebender_resource_handle::Blob;

    use crate::apng::{AnimatedFrame, AnimatedRaster};
    use crate::{CacheKey, Pixels, Raster, Reservation, capture, limit, rgba_bytes};

    const MAX_JXL_FRAMES: usize = 512;

    fn decode_err(msg: String) -> ImageError {
        ImageError::Decoding(image::error::DecodingError::new(
            image::error::ImageFormatHint::Name("JPEG XL".into()),
            msg,
        ))
    }

    fn open_decoder<'a>(
        bytes: &'a [u8],
        adjust_orientation: bool,
        scan_frames_only: bool,
        sample_limit: Option<usize>,
    ) -> ImageResult<(JxlDecoder, &'a [u8], JxlBasicInfo)> {
        let mut opts = JxlDecoderOptions::default();
        opts.adjust_orientation = adjust_orientation;
        opts.alpha_mode = AlphaMode::Unpremultiplied;
        opts.coalescing = true;
        opts.skip_preview = true;
        opts.scan_frames_only = scan_frames_only;
        opts.sample_limit = sample_limit;

        let mut dec = JxlDecoder::new(opts);
        let mut input = bytes;
        loop {
            match dec.process(&mut input, None, None) {
                Ok(Event::BasicInfo) => break,
                Ok(Event::NeedMoreInput { .. }) => {
                    return Err(decode_err("truncated JPEG XL header".into()));
                }
                Ok(_) => {}
                Err(e) => return Err(decode_err(e.to_string())),
            }
        }
        let info = dec
            .basic_info()
            .ok_or_else(|| decode_err("missing JPEG XL basic info".into()))?
            .clone();
        let (w, h) = info.size;
        let w_u32 = u32::try_from(w).map_err(|_| limit())?;
        let h_u32 = u32::try_from(h).map_err(|_| limit())?;
        if w_u32 == 0 || h_u32 == 0 {
            return Err(decode_err("JPEG XL image has zero dimensions".into()));
        }
        rgba_bytes(w_u32.into(), h_u32.into())?;
        Ok((dec, input, info))
    }

    #[inline(always)]
    fn f32_to_u8(v: f32) -> u8 {
        if !v.is_finite() || v <= 0.0 {
            0
        } else if v >= 1.0 {
            255
        } else {
            (v * 255.0 + 0.5) as u8
        }
    }

    /// Vectorized `f32 -> u8` clamp+scale+round for interleaved `f32` channels (`[0.0, 1.0] -> 0..=255`).
    #[inline]
    fn f32_slice_to_u8(src: &[f32], dst: &mut [u8]) {
        debug_assert_eq!(src.len(), dst.len());
        let len = src.len();
        let mut i = 0usize;
        #[cfg(target_arch = "aarch64")]
        unsafe {
            use std::arch::aarch64::*;
            let src_ptr = src.as_ptr();
            let dst_ptr = dst.as_mut_ptr();
            let vzero = vdupq_n_f32(0.0);
            let vone = vdupq_n_f32(1.0);
            let v255 = vdupq_n_f32(255.0);
            let vhalf = vdupq_n_f32(0.5);
            while i + 16 <= len {
                let p0 = vfmaq_f32(vhalf, vminq_f32(vmaxq_f32(vld1q_f32(src_ptr.add(i)), vzero), vone), v255);
                let p1 = vfmaq_f32(vhalf, vminq_f32(vmaxq_f32(vld1q_f32(src_ptr.add(i + 4)), vzero), vone), v255);
                let p2 = vfmaq_f32(vhalf, vminq_f32(vmaxq_f32(vld1q_f32(src_ptr.add(i + 8)), vzero), vone), v255);
                let p3 = vfmaq_f32(vhalf, vminq_f32(vmaxq_f32(vld1q_f32(src_ptr.add(i + 12)), vzero), vone), v255);
                let u01 = vcombine_u16(vmovn_u32(vcvtq_u32_f32(p0)), vmovn_u32(vcvtq_u32_f32(p1)));
                let u23 = vcombine_u16(vmovn_u32(vcvtq_u32_f32(p2)), vmovn_u32(vcvtq_u32_f32(p3)));
                vst1q_u8(dst_ptr.add(i), vcombine_u8(vmovn_u16(u01), vmovn_u16(u23)));
                i += 16;
            }
        }
        while i < len {
            dst[i] = f32_to_u8(src[i]);
            i += 1;
        }
    }

    const LUT_SIZE: usize = 4096;

    static PQ_TO_NITS_LUT: std::sync::LazyLock<[f32; LUT_SIZE + 1]> = std::sync::LazyLock::new(|| {
        const M1: f64 = 2610.0 / 16384.0;
        const M2: f64 = (2523.0 / 4096.0) * 128.0;
        const C1: f64 = 3424.0 / 4096.0;
        const C2: f64 = (2413.0 / 4096.0) * 32.0;
        const C3: f64 = (2392.0 / 4096.0) * 32.0;
        std::array::from_fn(|i| {
            let e = (i as f64) / (LUT_SIZE as f64);
            let ep = e.powf(1.0 / M2);
            let num = (ep - C1).max(0.0);
            let den = C2 - C3 * ep;
            if den <= 0.0 {
                10000.0
            } else {
                ((num / den).powf(1.0 / M1) * 10000.0) as f32
            }
        })
    });

    /// Precomputed 4096-entry linear-to-sRGB LUT scaled to `[0.0, 255.0]` for direct rounding to `u8`.
    /// Index 0..=4096 covers `[0.0, 1.0]` with max interpolation error < 0.05 LSB of 8-bit sRGB.
    static LINEAR_TO_SRGB_U8_LUT: std::sync::LazyLock<[u8; LUT_SIZE + 1]> = std::sync::LazyLock::new(|| {
        std::array::from_fn(|i| {
            let c = (i as f64) / (LUT_SIZE as f64);
            let s = if c <= 0.003_130_8 {
                12.92 * c
            } else {
                1.055 * c.powf(1.0 / 2.4) - 0.055
            };
            (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8
        })
    });

    /// Fast 256-entry sub-table for the dark linear region `[0, 0.0031308]` so even shadow values
    /// below 1/4096 have exact 8-bit sRGB quantization without any per-channel `powf` or lerp.
    #[inline(always)]
    fn linear_to_srgb_u8(lut: &[u8; LUT_SIZE + 1], c: f32) -> u8 {
        if c <= 0.003_130_8 {
            if !c.is_finite() || c <= 0.0 {
                0
            } else {
                (c * (12.92 * 255.0) + 0.5) as u8
            }
        } else if c >= 1.0 {
            255
        } else {
            let idx = (c * (LUT_SIZE as f32) + 0.5) as usize;
            // SAFETY: `c in (0.0031308, 1.0)` => `idx <= LUT_SIZE`.
            unsafe { *lut.get_unchecked(idx.min(LUT_SIZE)) }
        }
    }

    #[inline(always)]
    fn pq_to_nits_lut(lut: &[f32; LUT_SIZE + 1], e: f32) -> f32 {
        // Branch-free clamp + unchecked LUT indexing (idx guaranteed in 0..LUT_SIZE).
        let x = e.clamp(0.0, 1.0) * (LUT_SIZE as f32);
        let idx = (x as usize).min(LUT_SIZE - 1);
        let frac = x - (idx as f32);
        // SAFETY: `idx < LUT_SIZE` and `lut.len() == LUT_SIZE + 1`, so `idx + 1 <= LUT_SIZE`.
        unsafe {
            let a = *lut.get_unchecked(idx);
            let b = *lut.get_unchecked(idx + 1);
            a + (b - a) * frac
        }
    }

    /// Converts PQ-encoded F32 samples to SDR sRGB RGBA8, tone-mapping from the image's
    /// `intensity_target` peak (treating the JXL header default `255.0` as `10000.0` nits).
    fn pq_to_srgb_rgba(
        buf: &[f32],
        is_gray: bool,
        tone_map: &PqToneMap,
        expected_rgba: usize,
    ) -> Vec<u8> {
        const SDR_WHITE: f32 = 203.0;
        const INV_SDR_WHITE: f32 = 1.0 / SDR_WHITE;
        let peak_nits = if tone_map.intensity_target == 255.0
            || tone_map.intensity_target >= 10000.0
            || tone_map.intensity_target <= 0.0
        {
            10000.0
        } else {
            tone_map.intensity_target
        };
        let peak_norm = peak_nits * INV_SDR_WHITE;
        let inv_peak_sq = 1.0 / (peak_norm * peak_norm);
        let pq_lut: &[f32; LUT_SIZE + 1] = &PQ_TO_NITS_LUT;
        let srgb_lut: &[u8; LUT_SIZE + 1] = &LINEAR_TO_SRGB_U8_LUT;
        let mut rgba: Vec<u8> = Vec::with_capacity(expected_rgba);
        // SAFETY: every byte in `0..expected_rgba` is written below before `set_len`.
        let dst_ptr: *mut u8 = rgba.as_mut_ptr();
        let pixel_count = expected_rgba / 4;
        if is_gray {
            let n = pixel_count.min(buf.len() / 2);
            for (idx, px) in buf[..n * 2].chunks_exact(2).enumerate() {
                let l = pq_to_nits_lut(pq_lut, px[0]);
                let v = if l > 0.0 {
                    let l_norm = l * INV_SDR_WHITE;
                    let l_out = l_norm * (1.0 + l_norm * inv_peak_sq) / (1.0 + l_norm);
                    linear_to_srgb_u8(srgb_lut, l_out)
                } else {
                    0
                };
                unsafe {
                    let d = dst_ptr.add(idx * 4);
                    *d = v;
                    *d.add(1) = v;
                    *d.add(2) = v;
                    *d.add(3) = f32_to_u8(px[1]);
                }
            }
            if n < pixel_count {
                unsafe { std::ptr::write_bytes(dst_ptr.add(n * 4), 0, (pixel_count - n) * 4) };
            }
            unsafe { rgba.set_len(expected_rgba) };
            return rgba;
        }
        let n = pixel_count.min(buf.len() / 4);
        let run_rgb = |m: Option<[f32; 9]>| {
            let mut idx = 0usize;
            #[cfg(target_arch = "aarch64")]
            unsafe {
                use std::arch::aarch64::*;
                let src_ptr = buf.as_ptr();
                let vzero = vdupq_n_f32(0.0);
                let vone = vdupq_n_f32(1.0);
                let vlut = vdupq_n_f32(LUT_SIZE as f32);
                let vmax_idx = vdupq_n_u32((LUT_SIZE - 1) as u32);
                let vinv_sdr = vdupq_n_f32(INV_SDR_WHITE);
                let vinv_sdr_peak = vdupq_n_f32(INV_SDR_WHITE * inv_peak_sq);
                let vlr = vdupq_n_f32(0.2126);
                let vlg = vdupq_n_f32(0.7152);
                let vlb = vdupq_n_f32(0.0722);
                let v255 = vdupq_n_f32(255.0);
                let vhalf = vdupq_n_f32(0.5);
                let (m0, m1, m2, m3, m4, m5, m6, m7, m8) = match m {
                    Some(m) => (
                        vdupq_n_f32(m[0]), vdupq_n_f32(m[1]), vdupq_n_f32(m[2]),
                        vdupq_n_f32(m[3]), vdupq_n_f32(m[4]), vdupq_n_f32(m[5]),
                        vdupq_n_f32(m[6]), vdupq_n_f32(m[7]), vdupq_n_f32(m[8]),
                    ),
                    None => (vzero, vzero, vzero, vzero, vzero, vzero, vzero, vzero, vzero),
                };
                let has_mat = m.is_some();
                let pq_ptr = pq_lut.as_ptr();

                #[inline(always)]
                unsafe fn gather_pq_4(pq_ptr: *const f32, v: float32x4_t, vzero: float32x4_t, vone: float32x4_t, vlut: float32x4_t, vmax_idx: uint32x4_t) -> float32x4_t {
                    unsafe {
                        let x = vmulq_f32(vminq_f32(vmaxq_f32(v, vzero), vone), vlut);
                        let vi = vminq_u32(vcvtq_u32_f32(x), vmax_idx);
                        let frac = vsubq_f32(x, vcvtq_f32_u32(vi));
                        let mut idxs = [0u32; 4];
                        vst1q_u32(idxs.as_mut_ptr(), vi);
                        let a = [
                            *pq_ptr.add(idxs[0] as usize),
                            *pq_ptr.add(idxs[1] as usize),
                            *pq_ptr.add(idxs[2] as usize),
                            *pq_ptr.add(idxs[3] as usize),
                        ];
                        let b = [
                            *pq_ptr.add(idxs[0] as usize + 1),
                            *pq_ptr.add(idxs[1] as usize + 1),
                            *pq_ptr.add(idxs[2] as usize + 1),
                            *pq_ptr.add(idxs[3] as usize + 1),
                        ];
                        let va = vld1q_f32(a.as_ptr());
                        let vb = vld1q_f32(b.as_ptr());
                        vfmaq_f32(va, vsubq_f32(vb, va), frac)
                    }
                }

                while idx + 4 <= n {
                    let px4 = vld4q_f32(src_ptr.add(idx * 4));
                    let r0 = gather_pq_4(pq_ptr, px4.0, vzero, vone, vlut, vmax_idx);
                    let g0 = gather_pq_4(pq_ptr, px4.1, vzero, vone, vlut, vmax_idx);
                    let b0 = gather_pq_4(pq_ptr, px4.2, vzero, vone, vlut, vmax_idx);
                    let (r, g, b) = if has_mat {
                        (
                            vfmaq_f32(vfmaq_f32(vmulq_f32(m0, r0), m1, g0), m2, b0),
                            vfmaq_f32(vfmaq_f32(vmulq_f32(m3, r0), m4, g0), m5, b0),
                            vfmaq_f32(vfmaq_f32(vmulq_f32(m6, r0), m7, g0), m8, b0),
                        )
                    } else {
                        (r0, g0, b0)
                    };
                    let y = vfmaq_f32(
                        vfmaq_f32(vmulq_f32(vlr, vmaxq_f32(r, vzero)), vlg, vmaxq_f32(g, vzero)),
                        vlb,
                        vmaxq_f32(b, vzero),
                    );
                    let l_norm = vmulq_f32(y, vinv_sdr);
                    let num = vfmaq_f32(vinv_sdr, l_norm, vinv_sdr_peak);
                    let den = vaddq_f32(vone, l_norm);
                    let raw_scale = vdivq_f32(num, den);
                    let pos_mask = vcgtq_f32(y, vzero);
                    let scale = vbslq_f32(pos_mask, raw_scale, vzero);

                    let rs = vmulq_f32(r, scale);
                    let gs = vmulq_f32(g, scale);
                    let bs = vmulq_f32(b, scale);

                    // Compute LUT indices for all 4 pixels in parallel (clamped to [0, 1]).
                    let rs_cl = vminq_f32(vmaxq_f32(rs, vzero), vone);
                    let gs_cl = vminq_f32(vmaxq_f32(gs, vzero), vone);
                    let bs_cl = vminq_f32(vmaxq_f32(bs, vzero), vone);
                    let r_idx = vcvtq_u32_f32(vfmaq_f32(vhalf, rs_cl, vlut));
                    let g_idx = vcvtq_u32_f32(vfmaq_f32(vhalf, gs_cl, vlut));
                    let b_idx = vcvtq_u32_f32(vfmaq_f32(vhalf, bs_cl, vlut));
                    let a_u32 = vcvtq_u32_f32(vfmaq_f32(vhalf, vminq_f32(vmaxq_f32(px4.3, vzero), vone), v255));

                    let mut ri = [0u32; 4];
                    let mut gi = [0u32; 4];
                    let mut bi = [0u32; 4];
                    let mut ai = [0u32; 4];
                    vst1q_u32(ri.as_mut_ptr(), r_idx);
                    vst1q_u32(gi.as_mut_ptr(), g_idx);
                    vst1q_u32(bi.as_mut_ptr(), b_idx);
                    vst1q_u32(ai.as_mut_ptr(), a_u32);

                    let d = dst_ptr.add(idx * 4);
                    for k in 0..4 {
                        *d.add(k * 4) = *srgb_lut.get_unchecked(ri[k] as usize);
                        *d.add(k * 4 + 1) = *srgb_lut.get_unchecked(gi[k] as usize);
                        *d.add(k * 4 + 2) = *srgb_lut.get_unchecked(bi[k] as usize);
                        *d.add(k * 4 + 3) = ai[k] as u8;
                    }
                    idx += 4;
                }
            }
            while idx < n {
                let px = &buf[idx * 4..idx * 4 + 4];
                let r0 = pq_to_nits_lut(pq_lut, px[0]);
                let g0 = pq_to_nits_lut(pq_lut, px[1]);
                let b0 = pq_to_nits_lut(pq_lut, px[2]);
                let (r, g, b) = match m {
                    Some(m) => (
                        m[0] * r0 + m[1] * g0 + m[2] * b0,
                        m[3] * r0 + m[4] * g0 + m[5] * b0,
                        m[6] * r0 + m[7] * g0 + m[8] * b0,
                    ),
                    None => (r0, g0, b0),
                };
                let y = 0.2126 * r.max(0.0) + 0.7152 * g.max(0.0) + 0.0722 * b.max(0.0);
                let (ro, go, bo) = if y > 0.0 {
                    let l_norm = y * INV_SDR_WHITE;
                    let scale = (INV_SDR_WHITE + l_norm * (INV_SDR_WHITE * inv_peak_sq)) / (1.0 + l_norm);
                    (
                        linear_to_srgb_u8(srgb_lut, r * scale),
                        linear_to_srgb_u8(srgb_lut, g * scale),
                        linear_to_srgb_u8(srgb_lut, b * scale),
                    )
                } else {
                    (0, 0, 0)
                };
                unsafe {
                    let d = dst_ptr.add(idx * 4);
                    *d = ro;
                    *d.add(1) = go;
                    *d.add(2) = bo;
                    *d.add(3) = f32_to_u8(px[3]);
                }
                idx += 1;
            }
        };
        match tone_map.primaries {
            Some(JxlPrimaries::BT2100) => run_rgb(Some([
                1.660_491, -0.587_641_1, -0.072_849_9,
                -0.124_550_5, 1.132_899_9, -0.008_349_4,
                -0.018_150_8, -0.100_578_9, 1.118_729_7,
            ])),
            Some(JxlPrimaries::P3) => run_rgb(Some([
                1.224_940_1, -0.224_940_1, 0.0,
                -0.042_056_9, 1.042_056_9, 0.0,
                -0.019_637_6, -0.078_636_1, 1.098_273_7,
            ])),
            _ => run_rgb(None),
        }
        if n < pixel_count {
            unsafe { std::ptr::write_bytes(dst_ptr.add(n * 4), 0, (pixel_count - n) * 4) };
        }
        unsafe { rgba.set_len(expected_rgba) };
        rgba
    }

    #[derive(Clone)]
    struct PqToneMap {
        primaries: Option<JxlPrimaries>,
        intensity_target: f32,
    }

    enum ColorPipeline {
        DirectSrgbU8,
        GrayAlphaF32 {
            transform: Option<Arc<dyn moxcms::TransformExecutor<f32> + Send + Sync>>,
            pq: Option<PqToneMap>,
        },
        RgbaF32 {
            transform: Option<Arc<dyn moxcms::TransformExecutor<f32> + Send + Sync>>,
            pq: Option<PqToneMap>,
        },
        CmykF32 {
            has_alpha: bool,
            transform: Option<Arc<dyn moxcms::TransformExecutor<f32> + Send + Sync>>,
        },
    }

    fn profile_is_srgb(profile: &JxlColorProfile) -> bool {
        matches!(
            profile,
            JxlColorProfile::Simple(JxlColorEncoding::RgbColorSpace {
                white_point: JxlWhitePoint::D65,
                primaries: JxlPrimaries::SRGB,
                transfer_function: JxlTransferFunction::SRGB,
                ..
            })
        )
    }

    fn profile_is_gray(profile: &JxlColorProfile) -> bool {
        if matches!(
            profile,
            JxlColorProfile::Simple(JxlColorEncoding::GrayscaleColorSpace { .. })
        ) {
            return true;
        }
        profile
            .try_as_icc()
            .is_some_and(|icc| icc.get(16..20) == Some(b"GRAY"))
    }

    fn moxcms_transform_f32(
        icc: &[u8],
        kind: crate::icc::F32TransformKind,
        src_layout: moxcms::Layout,
        dst_layout: moxcms::Layout,
        intent: moxcms::RenderingIntent,
    ) -> Option<Arc<dyn moxcms::TransformExecutor<f32> + Send + Sync>> {
        crate::icc::cached_f32_transform(icc, kind, |icc| {
            let from_p = moxcms::ColorProfile::new_from_slice(icc).ok()?;
            let to_p = moxcms::ColorProfile::new_srgb();
            let opts = moxcms::TransformOptions {
                rendering_intent: intent,
                ..Default::default()
            };
            from_p
                .create_transform_f32(src_layout, &to_p, dst_layout, opts)
                .ok()
        })
    }

    /// Builds a CMYK-to-sRGB `f32` transform matching `skcms`/`libjxl` for ICC v2 `lut16Type` Lab
    /// CMYK profiles (`moxcms` otherwise applies a `65535/65280` v2-to-v4 PCS Lab rescale to
    /// `lut16` `a*`/`b*`, shifting neutral paper white and ink values away from `skcms`).
    fn cmyk_transform_f32(
        icc: &[u8],
    ) -> Option<Arc<dyn moxcms::TransformExecutor<f32> + Send + Sync>> {
        crate::icc::cached_f32_transform(icc, crate::icc::F32TransformKind::CmykToRgbPerceptual, |icc| {
            let parsed = moxcms::ColorProfile::new_from_slice(icc).ok()?;
            let is_v2_lab_lut = parsed.color_space == moxcms::DataColorSpace::Cmyk
                && parsed.pcs == moxcms::DataColorSpace::Lab
                && matches!(parsed.lut_a_to_b_perceptual, Some(moxcms::LutWarehouse::Lut(_)))
                && icc.get(8) == Some(&2);
            let from_p = if is_v2_lab_lut {
                let mut v4 = icc.to_vec();
                v4[8] = 4;
                v4[9] = 0x30;
                moxcms::ColorProfile::new_from_slice(&v4).unwrap_or(parsed)
            } else {
                parsed
            };
            let to_p = moxcms::ColorProfile::new_srgb();
            let opts = moxcms::TransformOptions {
                rendering_intent: moxcms::RenderingIntent::Perceptual,
                prefer_fixed_point: false,
                ..Default::default()
            };
            from_p
                .create_transform_f32(moxcms::Layout::Rgba, &to_p, moxcms::Layout::Rgb, opts)
                .ok()
        })
    }

    fn configure_pipeline(dec: &mut JxlDecoder, info: &JxlBasicInfo) -> ImageResult<ColorPipeline> {
        let is_cmyk = info
            .extra_channels
            .iter()
            .any(|c| c.ec_type == ExtraChannel::Black);
        let alpha_idx = info
            .extra_channels
            .iter()
            .position(|c| c.ec_type == ExtraChannel::Alpha);

        if is_cmyk {
            let mut extra_fmt = vec![None; info.extra_channels.len()];
            if let Some(idx) = alpha_idx {
                extra_fmt[idx] = Some(JxlDataFormat::F32 {
                    endianness: Endianness::native(),
                });
            }
            dec.set_pixel_format(JxlPixelFormat {
                color_type: JxlColorType::Cmyk,
                color_data_format: Some(JxlDataFormat::F32 {
                    endianness: Endianness::native(),
                }),
                extra_channel_format: extra_fmt,
            })
            .map_err(|e| decode_err(e.to_string()))?;

            let transform = dec
                .embedded_color_profile()
                .and_then(|p| p.try_as_icc())
                .and_then(|icc| cmyk_transform_f32(&icc));
            return Ok(ColorPipeline::CmykF32 {
                has_alpha: alpha_idx.is_some(),
                transform,
            });
        }

        let extra_fmt = vec![None; info.extra_channels.len()];
        let probe_fmt = JxlPixelFormat {
            color_type: JxlColorType::Rgba,
            color_data_format: Some(JxlDataFormat::U8 { bit_depth: 8 }),
            extra_channel_format: extra_fmt.clone(),
        };
        dec.set_pixel_format(probe_fmt)
            .map_err(|e| decode_err(e.to_string()))?;

        let out_profile = dec.output_color_profile().cloned();
        let is_direct_srgb = out_profile.as_ref().is_some_and(profile_is_srgb)
            && info.bit_depth.bits_per_sample() <= 8;
        if is_direct_srgb {
            return Ok(ColorPipeline::DirectSrgbU8);
        }

        let is_gray = out_profile.as_ref().is_some_and(profile_is_gray);
        dec.set_pixel_format(JxlPixelFormat {
            color_type: if is_gray {
                JxlColorType::GrayscaleAlpha
            } else {
                JxlColorType::Rgba
            },
            color_data_format: Some(JxlDataFormat::F32 {
                endianness: Endianness::native(),
            }),
            extra_channel_format: extra_fmt,
        })
        .map_err(|e| decode_err(e.to_string()))?;

        let pq = match dec.output_color_profile() {
            Some(JxlColorProfile::Simple(JxlColorEncoding::RgbColorSpace {
                primaries,
                transfer_function: JxlTransferFunction::PQ,
                ..
            })) => Some(PqToneMap {
                primaries: Some(primaries.clone()),
                intensity_target: info.tone_mapping.intensity_target,
            }),
            Some(JxlColorProfile::Simple(JxlColorEncoding::GrayscaleColorSpace {
                transfer_function: JxlTransferFunction::PQ,
                ..
            })) => Some(PqToneMap {
                primaries: None,
                intensity_target: info.tone_mapping.intensity_target,
            }),
            _ => None,
        };
        let icc = if pq.is_none() {
            dec.output_color_profile().and_then(|p| p.try_as_icc())
        } else {
            None
        };
        if is_gray {
            let transform = icc.as_deref().and_then(|icc| {
                moxcms_transform_f32(
                    icc,
                    crate::icc::F32TransformKind::GrayAlphaToRgbaPerceptual,
                    moxcms::Layout::GrayAlpha,
                    moxcms::Layout::Rgba,
                    moxcms::RenderingIntent::Perceptual,
                )
            });
            Ok(ColorPipeline::GrayAlphaF32 { transform, pq })
        } else {
            let need_transform = pq.is_none()
                && dec
                    .output_color_profile()
                    .is_some_and(|p| !profile_is_srgb(p));
            let transform = if need_transform {
                icc.as_deref().and_then(|icc| {
                    moxcms_transform_f32(
                        icc,
                        crate::icc::F32TransformKind::RgbaToRgbaPerceptual,
                        moxcms::Layout::Rgba,
                        moxcms::Layout::Rgba,
                        moxcms::RenderingIntent::Perceptual,
                    )
                })
            } else {
                None
            };
            Ok(ColorPipeline::RgbaF32 { transform, pq })
        }
    }

    struct FrameStaging {
        u8_buf: Vec<u8>,
        f32_buf: Vec<f32>,
        alpha_f32_buf: Vec<f32>,
        channels: usize,
        w: usize,
        h: usize,
    }

    impl FrameStaging {
        fn new(w: usize, h: usize, pipeline: &ColorPipeline) -> ImageResult<Self> {
            let pixels = w.checked_mul(h).ok_or_else(limit)?;
            match pipeline {
                ColorPipeline::DirectSrgbU8 => {
                    let len = pixels.checked_mul(4).ok_or_else(limit)?;
                    Ok(Self {
                        u8_buf: vec![0u8; len],
                        f32_buf: Vec::new(),
                        alpha_f32_buf: Vec::new(),
                        channels: 4,
                        w,
                        h,
                    })
                }
                ColorPipeline::GrayAlphaF32 { .. } => {
                    let len = pixels.checked_mul(2).ok_or_else(limit)?;
                    Ok(Self {
                        u8_buf: Vec::new(),
                        f32_buf: vec![0.0f32; len],
                        alpha_f32_buf: Vec::new(),
                        channels: 2,
                        w,
                        h,
                    })
                }
                ColorPipeline::RgbaF32 { .. } => {
                    let len = pixels.checked_mul(4).ok_or_else(limit)?;
                    Ok(Self {
                        u8_buf: Vec::new(),
                        f32_buf: vec![0.0f32; len],
                        alpha_f32_buf: Vec::new(),
                        channels: 4,
                        w,
                        h,
                    })
                }
                ColorPipeline::CmykF32 { has_alpha, .. } => {
                    let len = pixels.checked_mul(4).ok_or_else(limit)?;
                    Ok(Self {
                        u8_buf: Vec::new(),
                        f32_buf: vec![0.0f32; len],
                        alpha_f32_buf: if *has_alpha {
                            vec![0.0f32; pixels]
                        } else {
                            Vec::new()
                        },
                        channels: 4,
                        w,
                        h,
                    })
                }
            }
        }

        fn make_output_buffers(&mut self) -> Vec<JxlOutputBuffer<'_>> {
            if !self.u8_buf.is_empty() {
                return vec![JxlOutputBuffer::new(&mut self.u8_buf, self.h, self.w * 4)];
            }
            let color_stride = self.w * self.channels * 4;
            let color_len_bytes = self.f32_buf.len() * 4;
            // SAFETY: `self.f32_buf` is 4-byte aligned (`Vec<f32>`) and sized `len * 4` bytes.
            let color_bytes = unsafe {
                std::slice::from_raw_parts_mut(self.f32_buf.as_mut_ptr().cast(), color_len_bytes)
            };
            let mut bufs = vec![JxlOutputBuffer::new(color_bytes, self.h, color_stride)];
            if !self.alpha_f32_buf.is_empty() {
                let alpha_len_bytes = self.alpha_f32_buf.len() * 4;
                // SAFETY: `self.alpha_f32_buf` is 4-byte aligned (`Vec<f32>`) and sized `len * 4` bytes.
                let alpha_bytes = unsafe {
                    std::slice::from_raw_parts_mut(
                        self.alpha_f32_buf.as_mut_ptr().cast(),
                        alpha_len_bytes,
                    )
                };
                bufs.push(JxlOutputBuffer::new(alpha_bytes, self.h, self.w * 4));
            }
            bufs
        }

        fn into_rgba_vec(mut self, pipeline: &ColorPipeline) -> ImageResult<Vec<u8>> {
            if matches!(pipeline, ColorPipeline::DirectSrgbU8) {
                return Ok(std::mem::take(&mut self.u8_buf));
            }
            self.to_rgba_vec(pipeline)
        }

        fn to_rgba_vec(&self, pipeline: &ColorPipeline) -> ImageResult<Vec<u8>> {
            const CHUNK_PX: usize = 1024;
            let expected_rgba = rgba_bytes(self.w as u64, self.h as u64)?;
            match pipeline {
                ColorPipeline::DirectSrgbU8 => Ok(self.u8_buf.clone()),
                ColorPipeline::GrayAlphaF32 { transform, pq } => {
                    if let Some(tone_map) = pq {
                        return Ok(pq_to_srgb_rgba(&self.f32_buf, true, tone_map, expected_rgba));
                    }
                    let mut rgba = vec![0u8; expected_rgba];
                    if let Some(tf) = transform {
                        let mut dst = [0.0f32; CHUNK_PX * 4];
                        let mut ok = true;
                        for (out_chunk, src_chunk) in rgba
                            .chunks_mut(CHUNK_PX * 4)
                            .zip(self.f32_buf.chunks(CHUNK_PX * 2))
                        {
                            let px_n = src_chunk.len() / 2;
                            let dst_slice = &mut dst[..px_n * 4];
                            if tf.transform(src_chunk, dst_slice).is_err() {
                                ok = false;
                                break;
                            }
                            for ((out_px, dst_px), src_px) in out_chunk
                                .chunks_exact_mut(4)
                                .zip(dst_slice.chunks_exact(4))
                                .zip(src_chunk.chunks_exact(2))
                            {
                                out_px[0] = f32_to_u8(dst_px[0]);
                                out_px[1] = f32_to_u8(dst_px[1]);
                                out_px[2] = f32_to_u8(dst_px[2]);
                                out_px[3] = f32_to_u8(src_px[1]);
                            }
                        }
                        if ok {
                            return Ok(rgba);
                        }
                    }
                    for (out_px, px) in rgba.chunks_exact_mut(4).zip(self.f32_buf.chunks_exact(2)) {
                        let v = f32_to_u8(px[0]);
                        out_px[0] = v;
                        out_px[1] = v;
                        out_px[2] = v;
                        out_px[3] = f32_to_u8(px[1]);
                    }
                    Ok(rgba)
                }
                ColorPipeline::RgbaF32 { transform, pq } => {
                    if let Some(tone_map) = pq {
                        return Ok(pq_to_srgb_rgba(&self.f32_buf, false, tone_map, expected_rgba));
                    }
                    let mut rgba = vec![0u8; expected_rgba];
                    if let Some(tf) = transform {
                        let mut dst = [0.0f32; CHUNK_PX * 4];
                        let mut ok = true;
                        for (out_chunk, src_chunk) in rgba
                            .chunks_mut(CHUNK_PX * 4)
                            .zip(self.f32_buf.chunks(CHUNK_PX * 4))
                        {
                            let dst_slice = &mut dst[..src_chunk.len()];
                            if tf.transform(src_chunk, dst_slice).is_err() {
                                ok = false;
                                break;
                            }
                            // Preserve exact source alpha channel, then NEON convert all 4 lanes at once.
                            for (dst_px, src_px) in dst_slice.chunks_exact_mut(4).zip(src_chunk.chunks_exact(4)) {
                                dst_px[3] = src_px[3];
                            }
                            f32_slice_to_u8(dst_slice, out_chunk);
                        }
                        if ok {
                            return Ok(rgba);
                        }
                    }
                    f32_slice_to_u8(&self.f32_buf, &mut rgba);
                    Ok(rgba)
                }
                ColorPipeline::CmykF32 {
                    has_alpha,
                    transform,
                } => {
                    let mut rgba = vec![0u8; expected_rgba];
                    let mut cmyk_chunk = [0.0f32; CHUNK_PX * 4];
                    let mut rgb_chunk = [0.0f32; CHUNK_PX * 3];
                    let mut base_px = 0usize;
                    for (out_chunk, src_chunk) in rgba
                        .chunks_mut(CHUNK_PX * 4)
                        .zip(self.f32_buf.chunks(CHUNK_PX * 4))
                    {
                        let px_n = src_chunk.len() / 4;
                        let cmyk_slice = &mut cmyk_chunk[..px_n * 4];
                        let rgb_slice = &mut rgb_chunk[..px_n * 3];
                        for (dst_b, &src_b) in cmyk_slice.iter_mut().zip(src_chunk.iter()) {
                            // JXL encodes CMYK as `1.0 - ink`; `moxcms` expects ink in `[0, 1]`.
                            *dst_b = 1.0 - src_b;
                        }
                        let converted = transform
                            .as_ref()
                            .and_then(|tf| tf.transform(cmyk_slice, rgb_slice).ok())
                            .is_some();
                        if !converted {
                            for (cmyk_px, rgb_px) in cmyk_slice.chunks_exact(4).zip(rgb_slice.chunks_exact_mut(3)) {
                                let k = cmyk_px[3];
                                rgb_px[0] = (1.0 - cmyk_px[0]) * (1.0 - k);
                                rgb_px[1] = (1.0 - cmyk_px[1]) * (1.0 - k);
                                rgb_px[2] = (1.0 - cmyk_px[2]) * (1.0 - k);
                            }
                        }
                        if *has_alpha {
                            let alpha_slice = &self.alpha_f32_buf[base_px..base_px + px_n];
                            for ((out_px, rgb_px), &a) in out_chunk
                                .chunks_exact_mut(4)
                                .zip(rgb_slice.chunks_exact(3))
                                .zip(alpha_slice.iter())
                            {
                                out_px[0] = f32_to_u8(rgb_px[0]);
                                out_px[1] = f32_to_u8(rgb_px[1]);
                                out_px[2] = f32_to_u8(rgb_px[2]);
                                out_px[3] = f32_to_u8(a);
                            }
                        } else {
                            for (out_px, rgb_px) in out_chunk.chunks_exact_mut(4).zip(rgb_slice.chunks_exact(3)) {
                                out_px[0] = f32_to_u8(rgb_px[0]);
                                out_px[1] = f32_to_u8(rgb_px[1]);
                                out_px[2] = f32_to_u8(rgb_px[2]);
                                out_px[3] = 255;
                            }
                        }
                        base_px += px_n;
                    }
                    Ok(rgba)
                }
            }
        }
    }

    pub(super) fn geometry(bytes: &[u8]) -> ImageResult<(u32, u32, u8)> {
        let (_dec, _input, info) = open_decoder(bytes, false, false, None)?;
        let orientation = (info.orientation as u8).clamp(1, 8);
        Ok((info.size.0 as u32, info.size.1 as u32, orientation))
    }

    fn decode_opened(
        mut dec: JxlDecoder,
        mut input: &[u8],
        info: JxlBasicInfo,
        max_alloc: usize,
    ) -> ImageResult<(u32, u32, u8, Vec<u8>)> {
        let w = info.size.0 as u32;
        let h = info.size.1 as u32;
        let expected_rgba = rgba_bytes(w.into(), h.into())?;
        if expected_rgba > max_alloc {
            return Err(limit());
        }
        let orientation = (info.orientation as u8).clamp(1, 8);
        let pipeline = configure_pipeline(&mut dec, &info)?;
        let mut staging = FrameStaging::new(info.size.0, info.size.1, &pipeline)?;

        let mut frame_rendered = false;
        loop {
            let mut bufs = staging.make_output_buffers();
            match dec.process(&mut input, Some(&mut bufs), None) {
                Ok(Event::FrameComplete { .. }) => {
                    frame_rendered = true;
                    break;
                }
                Ok(Event::Complete) => break,
                Ok(Event::NeedMoreInput { .. }) => {
                    // Truncated progressive streams render the partial passes received so far.
                    if dec.flush_pixels(&mut bufs, None).unwrap_or(false) {
                        frame_rendered = true;
                    }
                    break;
                }
                Ok(_) => {}
                Err(e) => return Err(decode_err(e.to_string())),
            }
        }
        if !frame_rendered {
            return Err(decode_err("JPEG XL image has no decodable frame".into()));
        }
        if !capture::surface(w.into(), h.into(), 5) {
            return Err(limit());
        }
        let rgba = staging.into_rgba_vec(&pipeline)?;
        Ok((w, h, orientation, rgba))
    }

    pub(super) fn decode_rgba(bytes: &[u8], max_alloc: usize) -> ImageResult<(u32, u32, u8, Vec<u8>)> {
        let sample_limit = max_alloc.checked_mul(2);
        let (dec, input, info) = open_decoder(bytes, true, false, sample_limit)?;
        decode_opened(dec, input, info, max_alloc)
    }

    pub(super) fn decode_jxl(
        bytes: &[u8],
        charge_slot: &mut Option<Reservation>,
        max_alloc: usize,
    ) -> ImageResult<super::ImageIoDecoded> {
        let sample_limit = max_alloc.checked_mul(2);
        let opened = open_decoder(bytes, true, false, sample_limit);
        let (dec, input, info) = match opened {
            Ok(v) => v,
            Err(err) => {
                #[cfg(target_os = "macos")]
                {
                    let _ = err;
                    let (width, height, exif_orientation, rgba) = super::macos::decode_rgba(bytes, max_alloc)?;
                    return Ok(super::ImageIoDecoded::Still {
                        width,
                        height,
                        exif_orientation,
                        oriented: false,
                        rgba,
                    });
                }
                #[cfg(not(target_os = "macos"))]
                {
                    return Err(err);
                }
            }
        };

        if info.animation.is_some() {
            if let Ok(Some(raster)) = decode_animated_opened(dec, input, info, charge_slot) {
                return Ok(super::ImageIoDecoded::Animated(raster));
            }
            // Animation had < 2 frames or failed; fall through to still decode.
            return decode_jxl_still(bytes, max_alloc);
        }

        #[cfg(target_os = "macos")]
        {
            if prefer_rust_from_info(&dec, &info) {
                let (width, height, exif_orientation, rgba) = decode_opened(dec, input, info, max_alloc)?;
                return Ok(super::ImageIoDecoded::Still {
                    width,
                    height,
                    exif_orientation,
                    oriented: true,
                    rgba,
                });
            }
            drop(dec);
            match super::macos::decode_rgba(bytes, max_alloc) {
                Ok((width, height, exif_orientation, rgba)) => Ok(super::ImageIoDecoded::Still {
                    width,
                    height,
                    exif_orientation,
                    oriented: false,
                    rgba,
                }),
                Err(_) => {
                    let (width, height, exif_orientation, rgba) = decode_rgba(bytes, max_alloc)?;
                    Ok(super::ImageIoDecoded::Still {
                        width,
                        height,
                        exif_orientation,
                        oriented: true,
                        rgba,
                    })
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let (width, height, exif_orientation, rgba) = decode_opened(dec, input, info, max_alloc)?;
            Ok(super::ImageIoDecoded::Still {
                width,
                height,
                exif_orientation,
                oriented: true,
                rgba,
            })
        }
    }

    fn decode_jxl_still(bytes: &[u8], max_alloc: usize) -> ImageResult<super::ImageIoDecoded> {
        #[cfg(target_os = "macos")]
        {
            let sample_limit = max_alloc.checked_mul(2);
            if let Ok((dec, input, info)) = open_decoder(bytes, true, false, sample_limit) {
                if prefer_rust_from_info(&dec, &info) {
                    let (width, height, exif_orientation, rgba) = decode_opened(dec, input, info, max_alloc)?;
                    return Ok(super::ImageIoDecoded::Still {
                        width,
                        height,
                        exif_orientation,
                        oriented: true,
                        rgba,
                    });
                }
            }
            match super::macos::decode_rgba(bytes, max_alloc) {
                Ok((width, height, exif_orientation, rgba)) => Ok(super::ImageIoDecoded::Still {
                    width,
                    height,
                    exif_orientation,
                    oriented: false,
                    rgba,
                }),
                Err(_) => {
                    let (width, height, exif_orientation, rgba) = decode_rgba(bytes, max_alloc)?;
                    Ok(super::ImageIoDecoded::Still {
                        width,
                        height,
                        exif_orientation,
                        oriented: true,
                        rgba,
                    })
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let (width, height, exif_orientation, rgba) = decode_rgba(bytes, max_alloc)?;
            Ok(super::ImageIoDecoded::Still {
                width,
                height,
                exif_orientation,
                oriented: true,
                rgba,
            })
        }
    }

    #[cfg(target_os = "macos")]
    fn prefer_rust_from_info(dec: &JxlDecoder, info: &JxlBasicInfo) -> bool {
        if info.extra_channels.iter().any(|c| c.ec_type == ExtraChannel::Black) {
            return true;
        }
        if let Some(prof) = dec.embedded_color_profile() {
            if matches!(
                prof,
                JxlColorProfile::Simple(
                    JxlColorEncoding::RgbColorSpace {
                        transfer_function: JxlTransferFunction::PQ,
                        ..
                    } | JxlColorEncoding::GrayscaleColorSpace {
                        transfer_function: JxlTransferFunction::PQ,
                        ..
                    }
                )
            ) {
                return true;
            }
            if profile_is_gray(prof) {
                return true;
            }
            if let JxlColorProfile::Icc(icc) = prof {
                if let Ok(parsed) = moxcms::ColorProfile::new_from_slice(icc) {
                    if parsed.color_space == moxcms::DataColorSpace::Gray
                        || parsed.lut_a_to_b_perceptual.is_some()
                        || parsed.lut_a_to_b_colorimetric.is_some()
                        || parsed.lut_a_to_b_saturation.is_some()
                    {
                        return true;
                    }
                    let desc = parsed
                        .description
                        .as_ref()
                        .map(|d| format!("{d:?}").to_lowercase())
                        .unwrap_or_default();
                    let known = desc.contains("srgb")
                        || desc.contains("display p3")
                        || desc.contains("p3")
                        || desc.contains("adobe")
                        || desc.contains("prophoto")
                        || desc.contains("romm")
                        || desc.contains("rec.2020")
                        || desc.contains("2020");
                    if !known {
                        return true;
                    }
                }
            }
        }
        // Truncated progressive streams fail under ImageIO and fall back to `jxl_rs::decode_rgba`
        // in `decode_jxl_rgba`, so we don't need to decode the entire codestream here.
        false
    }

    pub(super) fn is_animated(bytes: &[u8]) -> bool {
        let Ok((mut dec, mut input, info)) = open_decoder(bytes, true, true, None) else {
            return false;
        };
        if info.animation.is_none() {
            return false;
        }
        loop {
            match dec.process(&mut input, None, None) {
                Ok(Event::Complete | Event::NeedMoreInput { .. }) => break,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        dec.scanned_frames().len() > 1
    }

    fn decode_animated_opened(
        mut dec: JxlDecoder,
        mut input: &[u8],
        info: JxlBasicInfo,
        charge_slot: &mut Option<Reservation>,
    ) -> ImageResult<Option<Raster>> {
        let Some(anim) = &info.animation else {
            return Ok(None);
        };
        let w = info.size.0 as u32;
        let h = info.size.1 as u32;
        let frame_bytes = rgba_bytes(w.into(), h.into())?;
        let orientation = (info.orientation as u8).clamp(1, 8);
        let num_plays = anim.num_loops;
        let pipeline = configure_pipeline(&mut dec, &info)?;
        let mut staging = FrameStaging::new(info.size.0, info.size.1, &pipeline)?;

        let anchor_charge = charge_slot.take().ok_or_else(limit)?;
        let mut raw_frames = Vec::new();
        let mut current_dur_ms: Option<f64> = None;

        loop {
            let mut bufs = staging.make_output_buffers();
            match dec.process(&mut input, Some(&mut bufs), None) {
                Ok(Event::FrameHeader) => {
                    current_dur_ms = dec.frame_header().and_then(|fh| fh.duration);
                }
                Ok(Event::FrameComplete { has_more_frames }) => {
                    let mut rgba = staging.to_rgba_vec(&pipeline)?;
                    if rgba.len() > frame_bytes {
                        rgba.truncate(frame_bytes);
                    }
                    let delay_ms = match current_dur_ms {
                        Some(d) if d > 0.0 => (d.round() as u32).max(10),
                        _ => 100,
                    };
                    raw_frames.push((rgba, delay_ms));
                    current_dur_ms = None;
                    if !has_more_frames || raw_frames.len() >= MAX_JXL_FRAMES {
                        break;
                    }
                }
                Ok(Event::Complete) => break,
                Ok(Event::NeedMoreInput { .. }) => {
                    if raw_frames.is_empty() && dec.flush_pixels(&mut bufs, None).unwrap_or(false) {
                        let rgba = staging.to_rgba_vec(&pipeline)?;
                        raw_frames.push((rgba, 100));
                    }
                    break;
                }
                Ok(_) => {
                    if !raw_frames.is_empty() {
                        break;
                    }
                }
                Err(e) => {
                    if raw_frames.len() >= 2 {
                        break;
                    }
                    *charge_slot = Some(anchor_charge);
                    return Err(decode_err(e.to_string()));
                }
            }
        }

        if raw_frames.len() < 2 {
            *charge_slot = Some(anchor_charge);
            return Ok(None);
        }

        let mut total_duration_ms = 0u64;
        for (_, delay_ms) in &raw_frames {
            total_duration_ms = total_duration_ms.saturating_add(u64::from(*delay_ms));
        }

        let mut extra_charges = Vec::with_capacity(raw_frames.len().saturating_sub(1));
        for (rgba, _) in raw_frames.iter().skip(1) {
            extra_charges.push(anchor_charge.reserve_more(rgba.capacity())?);
        }

        let mut frames = Vec::with_capacity(raw_frames.len());
        let mut iter = raw_frames.into_iter();
        let (first_rgba, first_delay) = iter.next().unwrap();
        let first_blob = Blob::new(Arc::new(Pixels(first_rgba, anchor_charge, Default::default())));
        frames.push(AnimatedFrame {
            blob: first_blob.clone(),
            delay_ms: first_delay,
        });
        for ((rgba, delay_ms), extra) in iter.zip(extra_charges) {
            let blob = Blob::new(Arc::new(Pixels(rgba, extra, Default::default())));
            frames.push(AnimatedFrame { blob, delay_ms });
        }

        Ok(Some(Raster {
            width: w,
            height: h,
            blob: first_blob,
            orientation,
            animation: Some(Arc::new(AnimatedRaster::new(
                frames,
                num_plays,
                total_duration_ms,
            ))),
            density: (1.0, 1.0),
        }))
    }

    pub(super) fn track_info(bytes: &[u8], finished: bool) -> Result<Option<super::JxlTrack>, String> {
        let (mut dec, mut input, info) = match open_decoder(bytes, false, true, None) {
            Ok(v) => v,
            Err(_) if !finished => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        let width = info.size.0 as u32;
        let height = info.size.1 as u32;
        let orientation = (info.orientation as u8).clamp(1, 8);
        let mut frames = Vec::new();
        let mut timestamp_us: i64 = 0;
        let mut current_dur_ms: Option<f64> = None;
        loop {
            match dec.process(&mut input, None, None) {
                Ok(Event::FrameHeader) => {
                    current_dur_ms = dec.frame_header().and_then(|fh| fh.duration);
                }
                Ok(Event::FrameComplete { has_more_frames }) => {
                    let dur_us = info.animation.as_ref().map(|_| {
                        current_dur_ms.map(|d| (d.max(0.0) * 1000.0).round() as u64).unwrap_or(0)
                    });
                    frames.push((timestamp_us, dur_us));
                    if let Some(us) = dur_us {
                        timestamp_us = timestamp_us.saturating_add(us as i64);
                    }
                    current_dur_ms = None;
                    if !has_more_frames || frames.len() >= MAX_JXL_FRAMES {
                        break;
                    }
                }
                Ok(Event::Complete) => break,
                Ok(Event::NeedMoreInput { .. }) => {
                    if !finished {
                        return Ok(None);
                    }
                    break;
                }
                Ok(_) => {}
                Err(e) => {
                    if frames.is_empty() {
                        return Err(e.to_string());
                    }
                    break;
                }
            }
        }
        if frames.is_empty() {
            return if finished { Err("incomplete image data".into()) } else { Ok(None) };
        }
        let animated = info.animation.is_some() && frames.len() > 1;
        let repetition_count = if animated {
            let n = info.animation.as_ref().map_or(0, |a| a.num_loops);
            if n == 0 { f64::INFINITY } else { (n - 1) as f64 }
        } else {
            0.0
        };
        if !animated && frames.len() == 1 {
            frames[0] = (0, None);
        }
        Ok(Some(super::JxlTrack {
            width,
            height,
            orientation,
            animated,
            repetition_count,
            frames,
        }))
    }

    struct JxlSession {
        key: CacheKey,
        dec: JxlDecoder,
        offset: usize,
        w: u32,
        h: u32,
        frame_bytes: usize,
        orientation: u8,
        pipeline: ColorPipeline,
        staging: FrameStaging,
        next_frame: u32,
        finished: bool,
        last_frame: Option<(u32, Vec<u8>)>,
    }

    const MAX_JXL_SESSIONS: usize = 4;

    static JXL_SESSIONS: LazyLock<Mutex<Vec<JxlSession>>> = LazyLock::new(|| Mutex::new(Vec::new()));

    impl JxlSession {
        fn open(key: CacheKey, bytes: &[u8], max_alloc: usize) -> ImageResult<Self> {
            let (mut dec, remaining, info) = open_decoder(bytes, false, false, None)?;
            let offset = bytes.len() - remaining.len();
            let w = info.size.0 as u32;
            let h = info.size.1 as u32;
            let frame_bytes = rgba_bytes(w.into(), h.into())?;
            if frame_bytes > max_alloc {
                return Err(limit());
            }
            let orientation = (info.orientation as u8).clamp(1, 8);
            let pipeline = configure_pipeline(&mut dec, &info)?;
            let staging = FrameStaging::new(info.size.0, info.size.1, &pipeline)?;
            Ok(Self {
                key,
                dec,
                offset,
                w,
                h,
                frame_bytes,
                orientation,
                pipeline,
                staging,
                next_frame: 0,
                finished: false,
                last_frame: None,
            })
        }

        fn decode_to(&mut self, bytes: &[u8], index: u32) -> ImageResult<(u32, u32, u8, Vec<u8>)> {
            if let Some((last_idx, ref last_rgba)) = self.last_frame {
                if last_idx == index {
                    return Ok((self.w, self.h, self.orientation, last_rgba.clone()));
                }
            }
            if self.finished {
                return Err(decode_err("JPEG XL frame index out of range".into()));
            }
            let mut input = &bytes[self.offset..];
            loop {
                let mut bufs = self.staging.make_output_buffers();
                match self.dec.process(&mut input, Some(&mut bufs), None) {
                    Ok(Event::FrameComplete { has_more_frames }) => {
                        self.offset = bytes.len() - input.len();
                        let current = self.next_frame;
                        self.next_frame += 1;
                        if !has_more_frames {
                            self.finished = true;
                        }
                        if current == index {
                            let mut rgba = self.staging.to_rgba_vec(&self.pipeline)?;
                            if rgba.len() > self.frame_bytes {
                                rgba.truncate(self.frame_bytes);
                            }
                            self.last_frame = Some((current, rgba.clone()));
                            return Ok((self.w, self.h, self.orientation, rgba));
                        }
                        if !has_more_frames {
                            break;
                        }
                    }
                    Ok(Event::Complete) => {
                        self.offset = bytes.len() - input.len();
                        self.finished = true;
                        break;
                    }
                    Ok(Event::NeedMoreInput { .. }) => {
                        self.offset = bytes.len() - input.len();
                        if self.next_frame == index && self.dec.flush_pixels(&mut bufs, None).unwrap_or(false) {
                            let mut rgba = self.staging.to_rgba_vec(&self.pipeline)?;
                            if rgba.len() > self.frame_bytes {
                                rgba.truncate(self.frame_bytes);
                            }
                            return Ok((self.w, self.h, self.orientation, rgba));
                        }
                        return Err(decode_err("missing JPEG XL frame".into()));
                    }
                    Ok(_) => {
                        self.offset = bytes.len() - input.len();
                    }
                    Err(e) => {
                        self.finished = true;
                        return Err(decode_err(e.to_string()));
                    }
                }
            }
            Err(decode_err("JPEG XL frame index out of range".into()))
        }
    }

    pub(super) fn decode_frame(
        bytes: &[u8],
        index: u32,
        max_alloc: usize,
    ) -> ImageResult<(u32, u32, u8, Vec<u8>)> {
        let key = CacheKey::of(bytes);
        let mut sessions = JXL_SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
        let existing_pos = sessions.iter().position(|s| {
            s.key == key && (s.next_frame <= index || s.last_frame.as_ref().is_some_and(|(i, _)| *i == index))
        });
        let mut session = if let Some(pos) = existing_pos {
            sessions.remove(pos)
        } else {
            // Remove any stale session for the same key (e.g., backward seek).
            if let Some(pos) = sessions.iter().position(|s| s.key == key) {
                sessions.remove(pos);
            }
            JxlSession::open(key, bytes, max_alloc)?
        };
        if session.frame_bytes > max_alloc {
            return Err(limit());
        }
        let res = session.decode_to(bytes, index);
        if res.is_ok() && !session.finished {
            if sessions.len() >= MAX_JXL_SESSIONS {
                sessions.remove(0);
            }
            sessions.push(session);
        }
        res
    }

    #[cfg(test)]
    pub(super) fn test_pq_vs_scalar(buf: &[f32], expected_rgba: usize) -> (Vec<u8>, Vec<u8>) {
        let new_out = pq_to_srgb_rgba(
            buf,
            false,
            &PqToneMap { primaries: Some(JxlPrimaries::BT2100), intensity_target: 1000.0 },
            expected_rgba,
        );
        // Scalar reference
        const INV_SDR_WHITE: f32 = 1.0 / 203.0;
        let peak_norm = 1000.0 * INV_SDR_WHITE;
        let inv_peak_sq = 1.0 / (peak_norm * peak_norm);
        let pq_lut = &*PQ_TO_NITS_LUT;
        let srgb_lut = &*LINEAR_TO_SRGB_U8_LUT;
        let m: [f32; 9] = [
            1.660_491, -0.587_641_1, -0.072_849_9,
            -0.124_550_5, 1.132_899_9, -0.008_349_4,
            -0.018_150_8, -0.100_578_9, 1.118_729_7,
        ];
        let mut ref_out = vec![0u8; expected_rgba];
        for (dst, px) in ref_out.chunks_exact_mut(4).zip(buf.chunks_exact(4)) {
            let r0 = pq_to_nits_lut(pq_lut, px[0]);
            let g0 = pq_to_nits_lut(pq_lut, px[1]);
            let b0 = pq_to_nits_lut(pq_lut, px[2]);
            let r = m[0] * r0 + m[1] * g0 + m[2] * b0;
            let g = m[3] * r0 + m[4] * g0 + m[5] * b0;
            let b = m[6] * r0 + m[7] * g0 + m[8] * b0;
            let y = 0.2126 * r.max(0.0) + 0.7152 * g.max(0.0) + 0.0722 * b.max(0.0);
            if y > 0.0 {
                let l_norm = y * INV_SDR_WHITE;
                let scale = (INV_SDR_WHITE + l_norm * (INV_SDR_WHITE * inv_peak_sq)) / (1.0 + l_norm);
                dst[0] = linear_to_srgb_u8(srgb_lut, r * scale);
                dst[1] = linear_to_srgb_u8(srgb_lut, g * scale);
                dst[2] = linear_to_srgb_u8(srgb_lut, b * scale);
            }
            dst[3] = f32_to_u8(px[3]);
        }
        (ref_out, new_out)
    }
}

#[cfg(test)]
pub(crate) fn test_pq_neon_vs_scalar(buf: &[f32], expected_rgba: usize) -> (Vec<u8>, Vec<u8>) {
    jxl_rs::test_pq_vs_scalar(buf, expected_rgba)
}
