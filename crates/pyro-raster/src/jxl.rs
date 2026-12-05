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
        return macos::geometry(bytes).or_else(|err| {
            if is_jxl(bytes) {
                oxide::geometry(bytes)
            } else {
                Err(err)
            }
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        if is_jxl(bytes) {
            return oxide::geometry(bytes);
        }
        Err(unsupported())
    }
}

pub(crate) fn decode_jxl_rgba(bytes: &[u8], max_alloc: usize) -> ImageResult<(u32, u32, u8, bool, Vec<u8>)> {
    #[cfg(target_os = "macos")]
    {
        if is_jxl(bytes) && oxide::prefer_oxide_on_macos(bytes) {
            let (w, h, o, rgba) = oxide::decode_rgba(bytes, max_alloc)?;
            return Ok((w, h, o, true, rgba));
        }
        return match macos::decode_rgba(bytes, max_alloc) {
            Ok((w, h, o, rgba)) => Ok((w, h, o, false, rgba)),
            Err(_err) if is_jxl(bytes) => {
                let (w, h, o, rgba) = oxide::decode_rgba(bytes, max_alloc)?;
                Ok((w, h, o, true, rgba))
            }
            Err(err) => Err(err),
        };
    }
    #[cfg(not(target_os = "macos"))]
    {
        if is_jxl(bytes) {
            let (w, h, o, rgba) = oxide::decode_rgba(bytes, max_alloc)?;
            return Ok((w, h, o, true, rgba));
        }
        let _ = max_alloc;
        Err(unsupported())
    }
}

pub(crate) fn is_animated_jxl(bytes: &[u8]) -> bool {
    is_jxl(bytes) && oxide::is_animated(bytes)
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

pub(crate) fn decode_animated_jxl(
    bytes: &[u8],
    charge_slot: &mut Option<Reservation>,
) -> ImageResult<Option<Raster>> {
    if !is_jxl(bytes) {
        return Ok(None);
    }
    oxide::decode_animated(bytes, charge_slot)
}

pub(crate) fn decode_animated_avif(
    bytes: &[u8],
    charge_slot: &mut Option<Reservation>,
) -> ImageResult<Option<Raster>> {
    #[cfg(target_os = "macos")]
    {
        if !is_avif(bytes) {
            return Ok(None);
        }
        return macos::decode_animated_avif(bytes, charge_slot);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (bytes, charge_slot);
        Ok(None)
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

    use image::{ImageError, ImageResult};

    use crate::{capture, limit, rgba_bytes};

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
    const K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST: u32 = 1;
    const K_CG_BITMAP_FLOAT_COMPONENTS: u32 = 1 << 8;
    #[cfg(target_endian = "little")]
    const K_CG_BITMAP_BYTE_ORDER_32_HOST: u32 = 2 << 12; // kCGBitmapByteOrder32Little
    #[cfg(target_endian = "big")]
    const K_CG_BITMAP_BYTE_ORDER_32_HOST: u32 = 4 << 12; // kCGBitmapByteOrder32Big
    const K_CG_BLEND_MODE_COPY: i32 = 17;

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
        fn CFRelease(cf: CFTypeRef);
        fn CFDataCreate(allocator: CFAllocatorRef, bytes: *const u8, length: isize) -> CFDataRef;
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

    fn decode_err(msg: &'static str) -> ImageError {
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

    fn create_source(bytes: &[u8]) -> ImageResult<CfGuard> {
        if !super::is_imageio_format(bytes) {
            return Err(decode_err("not a JPEG XL or AVIF image"));
        }
        let len = isize::try_from(bytes.len()).map_err(|_| limit())?;
        // SAFETY: `bytes.as_ptr()` is valid for `len` bytes; `CFDataCreate` copies them.
        let data = CfGuard::new(unsafe { CFDataCreate(ptr::null(), bytes.as_ptr(), len) })
            .ok_or_else(|| decode_err("CFDataCreate failed"))?;
        // SAFETY: `data.as_ptr()` is a valid CFDataRef.
        let src = CfGuard::new(unsafe { CGImageSourceCreateWithData(data.as_ptr(), ptr::null()) })
            .ok_or_else(|| decode_err("CGImageSourceCreateWithData failed"))?;
        Ok(src)
    }

    pub(super) fn geometry(bytes: &[u8]) -> ImageResult<(u32, u32, u8)> {
        let src = create_source(bytes)?;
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
        let src = create_source(bytes)?;

        // Read orientation and profile name metadata before decoding pixels.
        let mut orientation = 1u8;
        let mut profile_name = None;
        // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef.
        if let Some(props) = CfGuard::new(unsafe { CGImageSourceCopyPropertiesAtIndex(src.as_ptr(), 0, ptr::null()) }) {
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
        let img = CfGuard::new(unsafe { CGImageSourceCreateImageAtIndex(src.as_ptr(), 0, ptr::null()) })
            .ok_or_else(|| decode_err("CGImageSourceCreateImageAtIndex failed"))?;

        // SAFETY: `img.as_ptr()` is a valid CGImageRef.
        let (w_usize, h_usize) = unsafe { (CGImageGetWidth(img.as_ptr()), CGImageGetHeight(img.as_ptr())) };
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

        let float_count = w_usize
            .checked_mul(h_usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(limit)?;
        let bytes_per_row = w_usize.checked_mul(16).ok_or_else(limit)?;
        let mut float_buf = vec![0.0f32; float_count];

        // SAFETY: `kCGColorSpaceSRGB` is a valid CoreGraphics constant.
        let color_space = CfGuard::new(unsafe { CGColorSpaceCreateWithName(kCGColorSpaceSRGB) })
            .ok_or_else(|| decode_err("CGColorSpaceCreateWithName(sRGB) failed"))?;

        // Re-tag the image as sRGB when we want CoreGraphics to pass through its RGB samples
        // without applying a mismatched QuickTime/BT.709 transfer curve.
        let draw_img = if is_quicktime_nclc_srgb || is_rec2020_709 {
            // SAFETY: `img` and `color_space` are valid CGImageRef and CGColorSpaceRef.
            CfGuard::new(unsafe { CGImageCreateCopyWithColorSpace(img.as_ptr(), color_space.as_ptr()) })
                .unwrap_or(img)
        } else {
            img
        };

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
                color_space.as_ptr(),
                bitmap_info,
            )
        })
        .ok_or_else(|| decode_err("CGBitmapContextCreate failed"))?;

        let rect = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: f64::from(width), height: f64::from(height) },
        };
        // SAFETY: `ctx` and `draw_img` are valid CGContextRef and CGImageRef.
        unsafe {
            CGContextSetBlendMode(ctx.as_ptr(), K_CG_BLEND_MODE_COPY);
            CGContextDrawImage(ctx.as_ptr(), rect, draw_img.as_ptr());
        }
        drop(ctx);

        // Unpremultiply float sRGB pixels into straight RGBA8.
        let mut rgba = Vec::with_capacity(expected_rgba);
        for px in float_buf.chunks_exact(4) {
            let a = px[3];
            if !a.is_finite() || a <= 0.0 {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            } else if a >= 1.0 {
                rgba.push(f32_to_u8(px[0]));
                rgba.push(f32_to_u8(px[1]));
                rgba.push(f32_to_u8(px[2]));
                rgba.push(255);
            } else {
                let inv_a = 1.0 / a;
                rgba.push(f32_to_u8(px[0] * inv_a));
                rgba.push(f32_to_u8(px[1] * inv_a));
                rgba.push(f32_to_u8(px[2] * inv_a));
                rgba.push(f32_to_u8(a));
            }
        }
        if is_rec2020_709 {
            if let Ok(profile) = moxcms::ColorProfile::new_bt2020().encode() {
                crate::icc::to_srgb(&profile, &mut rgba);
            }
        }
        debug_assert_eq!(rgba.len(), expected_rgba);
        Ok((width, height, orientation, rgba))
    }

    #[inline]
    fn f32_to_u8(v: f32) -> u8 {
        if !v.is_finite() || v <= 0.0 {
            0
        } else if v >= 1.0 {
            255
        } else {
            (v * 255.0).round() as u8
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

    fn cf_str(s: &[u8]) -> Option<CfGuard> {
        let len = isize::try_from(s.len()).ok()?;
        // SAFETY: `s.as_ptr()` is valid UTF-8 for `len` bytes.
        CfGuard::new(unsafe {
            CFStringCreateWithBytes(ptr::null(), s.as_ptr(), len, K_CF_STRING_ENCODING_UTF8, false)
        })
    }

    pub(super) fn is_animated(bytes: &[u8]) -> bool {
        let Ok(src) = create_source(bytes) else { return false };
        // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef.
        unsafe { CGImageSourceGetCount(src.as_ptr()) > 1 }
    }

    /// Decodes an animated GIF or AVIF sequence via macOS ImageIO.
    fn decode_animated_imageio(
        bytes: &[u8],
        max_frames: usize,
    ) -> Option<(u32, u32, u32, Vec<(Vec<u8>, u32)>)> {
        let len = isize::try_from(bytes.len()).ok()?;
        // SAFETY: `bytes.as_ptr()` is valid for `len` bytes.
        let data = CfGuard::new(unsafe { CFDataCreate(ptr::null(), bytes.as_ptr(), len) })?;
        // SAFETY: `data.as_ptr()` is a valid CFDataRef.
        let src = CfGuard::new(unsafe { CGImageSourceCreateWithData(data.as_ptr(), ptr::null()) })?;
        // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef.
        let count = unsafe { CGImageSourceGetCount(src.as_ptr()) }.min(max_frames);
        if count < 2 {
            return None;
        }
        let k_avis = cf_str(b"{AVIS}");
        let k_loop_count = cf_str(b"LoopCount");
        let mut num_plays = 0u32;
        if let (Some(k_avis_ref), Some(k_loop_ref)) = (&k_avis, &k_loop_count) {
            // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef.
            if let Some(top) = CfGuard::new(unsafe { CGImageSourceCopyProperties(src.as_ptr(), ptr::null()) }) {
                // SAFETY: `top` is a valid CFDictionaryRef.
                let avis_dict = unsafe { CFDictionaryGetValue(top.as_ptr(), k_avis_ref.as_ptr()) };
                if !avis_dict.is_null() {
                    if let Some(loops) = dict_i32(avis_dict, k_loop_ref.as_ptr()).filter(|&v| v >= 0) {
                        num_plays = loops as u32;
                    }
                }
            }
        }
        // SAFETY: `kCGColorSpaceSRGB` is a valid CoreGraphics constant.
        let color_space = CfGuard::new(unsafe { CGColorSpaceCreateWithName(kCGColorSpaceSRGB) })?;
        let bitmap_info =
            K_CG_BITMAP_FLOAT_COMPONENTS | K_CG_BITMAP_BYTE_ORDER_32_HOST | K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST;
        let (mut canvas_w, mut canvas_h) = (0u32, 0u32);
        let mut out_frames = Vec::with_capacity(count);

        for i in 0..count {
            // SAFETY: `src.as_ptr()` is a valid CGImageSourceRef and `i < count`.
            let img = CfGuard::new(unsafe { CGImageSourceCreateImageAtIndex(src.as_ptr(), i, ptr::null()) })?;
            // SAFETY: `img.as_ptr()` is a valid CGImageRef.
            let (w_usize, h_usize) = unsafe { (CGImageGetWidth(img.as_ptr()), CGImageGetHeight(img.as_ptr())) };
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
            let float_count = w_usize.checked_mul(h_usize)?.checked_mul(4)?;
            let bytes_per_row = w_usize.checked_mul(16)?;
            let mut float_buf = vec![0.0f32; float_count];
            // SAFETY: `float_buf` has `w * h * 4` f32s and outlives `ctx`.
            let ctx = CfGuard::new(unsafe {
                CGBitmapContextCreate(
                    float_buf.as_mut_ptr().cast(),
                    w_usize,
                    h_usize,
                    32,
                    bytes_per_row,
                    color_space.as_ptr(),
                    bitmap_info,
                )
            })?;
            let rect = CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize { width: f64::from(w), height: f64::from(h) },
            };
            // SAFETY: `ctx` and `img` are valid.
            unsafe {
                CGContextSetBlendMode(ctx.as_ptr(), K_CG_BLEND_MODE_COPY);
                CGContextDrawImage(ctx.as_ptr(), rect, img.as_ptr());
            }
            drop(ctx);

            let mut rgba = Vec::with_capacity(expected_rgba);
            for px in float_buf.chunks_exact(4) {
                let a = px[3];
                if !a.is_finite() || a <= 0.0 {
                    rgba.extend_from_slice(&[0, 0, 0, 0]);
                } else if a >= 1.0 {
                    rgba.push(f32_to_u8(px[0]));
                    rgba.push(f32_to_u8(px[1]));
                    rgba.push(f32_to_u8(px[2]));
                    rgba.push(255);
                } else {
                    let inv_a = 1.0 / a;
                    rgba.push(f32_to_u8(px[0] * inv_a));
                    rgba.push(f32_to_u8(px[1] * inv_a));
                    rgba.push(f32_to_u8(px[2] * inv_a));
                    rgba.push(f32_to_u8(a));
                }
            }

            let mut delay_ms = 0u32;
            // SAFETY: `src.as_ptr()` is valid.
            if let Some(props) = CfGuard::new(unsafe { CGImageSourceCopyPropertiesAtIndex(src.as_ptr(), i, ptr::null()) }) {
                // SAFETY: ImageIO constants are valid.
                let (k_gif, k_unclamped, k_delay) = unsafe {
                    (
                        kCGImagePropertyGIFDictionary,
                        kCGImagePropertyGIFUnclampedDelayTime,
                        kCGImagePropertyGIFDelayTime,
                    )
                };
                // SAFETY: `props` is a valid CFDictionaryRef.
                let gif_dict = unsafe { CFDictionaryGetValue(props.as_ptr(), k_gif) };
                let avis_dict = k_avis
                    .as_ref()
                    .map(|k| unsafe { CFDictionaryGetValue(props.as_ptr(), k.as_ptr()) })
                    .unwrap_or(ptr::null());
                let dict = if !gif_dict.is_null() { gif_dict } else { avis_dict };
                if !dict.is_null() {
                    if let Some(secs) = dict_f64(dict, k_unclamped).or_else(|| dict_f64(dict, k_delay)) {
                        if secs.is_finite() && secs > 0.0 {
                            delay_ms = (secs * 1000.0).round().min(f64::from(u32::MAX)) as u32;
                        }
                    }
                }
            }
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
        let (w, h, _, frames) = decode_animated_imageio(bytes, max_frames)?;
        Some((w, h, frames))
    }

    pub(super) fn decode_animated_avif(
        bytes: &[u8],
        charge_slot: &mut Option<crate::Reservation>,
    ) -> ImageResult<Option<crate::Raster>> {
        use std::sync::Arc;
        use linebender_resource_handle::Blob;
        use crate::apng::{AnimatedFrame, AnimatedRaster};
        use crate::Pixels;

        const MAX_AVIF_FRAMES: usize = 64;
        let Some((w, h, num_plays, raw_frames)) = decode_animated_imageio(bytes, MAX_AVIF_FRAMES) else {
            return Ok(None);
        };
        let frame_bytes = rgba_bytes(w.into(), h.into())?;
        let anchor_charge = charge_slot.take().ok_or_else(limit)?;
        if frame_bytes != anchor_charge.1 {
            *charge_slot = Some(anchor_charge);
            return Err(limit());
        }
        let mut extra_charges = Vec::with_capacity(raw_frames.len().saturating_sub(1));
        for (rgba, _) in raw_frames.iter().skip(1) {
            extra_charges.push(anchor_charge.reserve_more(rgba.capacity())?);
        }
        let mut total_duration_ms = 0u64;
        let mut frames = Vec::with_capacity(raw_frames.len());
        let mut iter = raw_frames.into_iter();
        let (first_rgba, first_raw_delay) = iter.next().unwrap();
        let first_delay = if first_raw_delay == 0 { 100 } else { first_raw_delay.max(10) };
        total_duration_ms = total_duration_ms.saturating_add(u64::from(first_delay));
        let first_blob = Blob::new(Arc::new(Pixels(first_rgba, anchor_charge, Default::default())));
        frames.push(AnimatedFrame { blob: first_blob.clone(), delay_ms: first_delay });
        for ((rgba, raw_delay), extra) in iter.zip(extra_charges) {
            let delay_ms = if raw_delay == 0 { 100 } else { raw_delay.max(10) };
            total_duration_ms = total_duration_ms.saturating_add(u64::from(delay_ms));
            let blob = Blob::new(Arc::new(Pixels(rgba, extra, Default::default())));
            frames.push(AnimatedFrame { blob, delay_ms });
        }
        Ok(Some(crate::Raster {
            width: w,
            height: h,
            blob: first_blob,
            orientation: 1,
            animation: Some(Arc::new(AnimatedRaster {
                frames,
                num_plays,
                total_duration_ms,
            })),
            density: (1.0, 1.0),
        }))
    }
}

mod oxide {
    use std::sync::Arc;

    use image::{ImageError, ImageResult};
    use jxl_oxide::{EnumColourEncoding, InitializeResult, JxlImage, Moxcms, Render, RenderingIntent};
    use linebender_resource_handle::Blob;

    use crate::apng::{AnimatedFrame, AnimatedRaster};
    use crate::{Pixels, Raster, Reservation, capture, limit, rgba_bytes};

    const MAX_JXL_FRAMES: usize = 512;

    fn decode_err(msg: String) -> ImageError {
        ImageError::Decoding(image::error::DecodingError::new(
            image::error::ImageFormatHint::Name("JPEG XL".into()),
            msg,
        ))
    }

    fn open_jxl(bytes: &[u8]) -> ImageResult<JxlImage> {
        let mut uninit = JxlImage::builder().build_uninit();
        let mut rest = bytes;
        let mut image = loop {
            if !rest.is_empty() {
                let consumed = uninit
                    .feed_bytes(rest)
                    .map_err(|e| decode_err(e.to_string()))?;
                rest = &rest[consumed..];
            }
            match uninit.try_init().map_err(|e| decode_err(e.to_string()))? {
                InitializeResult::NeedMoreData(next) => {
                    if rest.is_empty() {
                        return Err(decode_err("truncated JPEG XL header".into()));
                    }
                    uninit = next;
                }
                InitializeResult::Initialized(img) => break img,
            }
        };
        if !rest.is_empty() {
            let _ = image.feed_bytes(rest);
        }
        // Ignore unexpected EOF during finalize so truncated progressive streams can still render.
        let _ = image.finalize();
        // Leave CMYK images in their native CMYK(A) space because `jxl-oxide`'s built-in
        // `request_color_encoding(srgb)` mis-handles multi-layer CMYK blending; convert via
        // `moxcms` after compositing in `render_to_rgba`.
        if !image.pixel_format().has_black() {
            image.set_cms(Moxcms);
            image.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Perceptual));
        }
        Ok(image)
    }

    #[inline]
    fn f32_to_u8(v: f32) -> u8 {
        if !v.is_finite() || v <= 0.0 {
            0
        } else if v >= 1.0 {
            255
        } else {
            (v * 255.0).round() as u8
        }
    }

    fn alpha_associated(image: &JxlImage) -> bool {
        image
            .image_header()
            .metadata
            .ec_info
            .iter()
            .any(|ec| matches!(ec.ty, jxl_oxide::ExtraChannelType::Alpha { alpha_associated: true, .. }))
    }

    fn render_to_rgba(image: &JxlImage, render: &Render, max_alloc: usize) -> ImageResult<(u32, u32, Vec<u8>)> {
        let mut stream = render.stream();
        let w = stream.width();
        let h = stream.height();
        let channels = stream.channels() as usize;
        if w == 0 || h == 0 || channels == 0 {
            return Err(decode_err("JPEG XL decoded zero dimensions".into()));
        }
        let expected_rgba = rgba_bytes(w.into(), h.into())?;
        if expected_rgba > max_alloc {
            return Err(limit());
        }
        let sample_count = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(channels))
            .ok_or_else(limit)?;
        let mut fbuf = vec![0.0f32; sample_count];
        stream.write_to_buffer(&mut fbuf);

        let premul = alpha_associated(image);
        let mut rgba = Vec::with_capacity(expected_rgba);
        if image.pixel_format().has_black() && channels >= 4 {
            let has_alpha = channels >= 5;
            let pixel_count = (w as usize) * (h as usize);
            let mut cmyk = Vec::with_capacity(pixel_count * 4);
            for px in fbuf.chunks_exact(channels) {
                // JXL encodes CMYK as `1.0 - ink`; `moxcms` expects ink in `[0, 1]`.
                cmyk.push(1.0 - px[0]);
                cmyk.push(1.0 - px[1]);
                cmyk.push(1.0 - px[2]);
                cmyk.push(1.0 - px[3]);
            }
            let mut rgb = vec![0.0f32; pixel_count * 3];
            let converted = image
                .original_icc()
                .and_then(|icc| moxcms::ColorProfile::new_from_slice(icc).ok())
                .and_then(|from_p| {
                    let to_p = moxcms::ColorProfile::new_srgb();
                    let opts = moxcms::TransformOptions {
                        rendering_intent: moxcms::RenderingIntent::Perceptual,
                        ..Default::default()
                    };
                    let tf = from_p
                        .create_transform_f32(moxcms::Layout::Rgba, &to_p, moxcms::Layout::Rgb, opts)
                        .ok()?;
                    tf.transform(&cmyk, &mut rgb).ok()
                })
                .is_some();
            if !converted {
                for (cmyk_px, rgb_px) in cmyk.chunks_exact(4).zip(rgb.chunks_exact_mut(3)) {
                    let k = cmyk_px[3];
                    rgb_px[0] = (1.0 - cmyk_px[0]) * (1.0 - k);
                    rgb_px[1] = (1.0 - cmyk_px[1]) * (1.0 - k);
                    rgb_px[2] = (1.0 - cmyk_px[2]) * (1.0 - k);
                }
            }
            for (px, rgb_px) in fbuf.chunks_exact(channels).zip(rgb.chunks_exact(3)) {
                let a = if has_alpha { px[4] } else { 1.0 };
                if has_alpha && premul && a > 0.0 && a < 1.0 {
                    let inv = 1.0 / a;
                    rgba.push(f32_to_u8(rgb_px[0] * inv));
                    rgba.push(f32_to_u8(rgb_px[1] * inv));
                    rgba.push(f32_to_u8(rgb_px[2] * inv));
                    rgba.push(f32_to_u8(a));
                } else if has_alpha && premul && a <= 0.0 {
                    rgba.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    rgba.push(f32_to_u8(rgb_px[0]));
                    rgba.push(f32_to_u8(rgb_px[1]));
                    rgba.push(f32_to_u8(rgb_px[2]));
                    rgba.push(if has_alpha { f32_to_u8(a) } else { 255 });
                }
            }
            return Ok((w, h, rgba));
        }
        for px in fbuf.chunks_exact(channels) {
            match channels {
                1 => {
                    let v = f32_to_u8(px[0]);
                    rgba.extend_from_slice(&[v, v, v, 255]);
                }
                2 => {
                    let a = px[1];
                    if premul && a > 0.0 && a < 1.0 {
                        let inv = 1.0 / a;
                        let v = f32_to_u8(px[0] * inv);
                        rgba.extend_from_slice(&[v, v, v, f32_to_u8(a)]);
                    } else if premul && a <= 0.0 {
                        rgba.extend_from_slice(&[0, 0, 0, 0]);
                    } else {
                        let v = f32_to_u8(px[0]);
                        rgba.extend_from_slice(&[v, v, v, f32_to_u8(a)]);
                    }
                }
                3 => {
                    rgba.push(f32_to_u8(px[0]));
                    rgba.push(f32_to_u8(px[1]));
                    rgba.push(f32_to_u8(px[2]));
                    rgba.push(255);
                }
                _ => {
                    let a = px[3];
                    if premul && a > 0.0 && a < 1.0 {
                        let inv = 1.0 / a;
                        rgba.push(f32_to_u8(px[0] * inv));
                        rgba.push(f32_to_u8(px[1] * inv));
                        rgba.push(f32_to_u8(px[2] * inv));
                        rgba.push(f32_to_u8(a));
                    } else if premul && a <= 0.0 {
                        rgba.extend_from_slice(&[0, 0, 0, 0]);
                    } else {
                        rgba.push(f32_to_u8(px[0]));
                        rgba.push(f32_to_u8(px[1]));
                        rgba.push(f32_to_u8(px[2]));
                        rgba.push(f32_to_u8(a));
                    }
                }
            }
        }
        Ok((w, h, rgba))
    }

    pub(super) fn geometry(bytes: &[u8]) -> ImageResult<(u32, u32, u8)> {
        let image = open_jxl(bytes)?;
        let hdr = image.image_header();
        let w = hdr.size.width;
        let h = hdr.size.height;
        if w == 0 || h == 0 {
            return Err(decode_err("JPEG XL image has zero dimensions".into()));
        }
        rgba_bytes(w.into(), h.into())?;
        let orientation = (hdr.metadata.orientation as u8).clamp(1, 8);
        Ok((w, h, orientation))
    }

    pub(super) fn decode_rgba(bytes: &[u8], max_alloc: usize) -> ImageResult<(u32, u32, u8, Vec<u8>)> {
        let mut image = open_jxl(bytes)?;
        let orientation = (image.image_header().metadata.orientation as u8).clamp(1, 8);
        let render = if image.num_loaded_keyframes() > 0 {
            image
                .render_frame(0)
                .map_err(|e| decode_err(e.to_string()))?
        } else {
            image
                .render_loading_frame()
                .map_err(|e| decode_err(e.to_string()))?
        };
        let (w, h, rgba) = render_to_rgba(&image, &render, max_alloc)?;
        if !capture::surface(w.into(), h.into(), 5) {
            return Err(limit());
        }
        Ok((w, h, orientation, rgba))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn prefer_oxide_on_macos(bytes: &[u8]) -> bool {
        let mut uninit = JxlImage::builder().build_uninit();
        let mut rest = bytes;
        let mut image = loop {
            if !rest.is_empty() {
                let Ok(consumed) = uninit.feed_bytes(rest) else { return false };
                rest = &rest[consumed..];
            }
            match uninit.try_init() {
                Ok(InitializeResult::NeedMoreData(next)) => {
                    if rest.is_empty() {
                        return false;
                    }
                    uninit = next;
                }
                Ok(InitializeResult::Initialized(img)) => break img,
                Err(_) => return false,
            }
        };
        if !rest.is_empty() {
            let _ = image.feed_bytes(rest);
        }
        let _ = image.finalize();
        if image.num_loaded_keyframes() == 0
            || image.pixel_format().is_grayscale()
            || image.pixel_format().has_black()
        {
            return true;
        }
        if let Some(icc) = image.original_icc() {
            if let Ok(prof) = moxcms::ColorProfile::new_from_slice(icc) {
                if prof.color_space == moxcms::DataColorSpace::Gray
                    || prof.lut_a_to_b_perceptual.is_some()
                    || prof.lut_a_to_b_colorimetric.is_some()
                    || prof.lut_a_to_b_saturation.is_some()
                {
                    return true;
                }
                // Uncommon ICC profiles (e.g. non-standard primaries/TRC not named ProPhoto/DisplayP3/AdobeRGB/Rec2020/sRGB):
                let desc = prof.description.as_ref().map(|d| format!("{d:?}").to_lowercase()).unwrap_or_default();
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
        false
    }

    pub(super) fn is_animated(bytes: &[u8]) -> bool {
        let Ok(image) = open_jxl(bytes) else { return false };
        image.image_header().metadata.animation.is_some() && image.num_loaded_keyframes() > 1
    }

    pub(super) fn decode_animated(
        bytes: &[u8],
        charge_slot: &mut Option<Reservation>,
    ) -> ImageResult<Option<Raster>> {
        let image = open_jxl(bytes)?;
        let Some(anim) = &image.image_header().metadata.animation else {
            return Ok(None);
        };
        let count = image.num_loaded_keyframes().min(MAX_JXL_FRAMES);
        if count < 2 {
            return Ok(None);
        }
        let orientation = (image.image_header().metadata.orientation as u8).clamp(1, 8);
        let w = image.width();
        let h = image.height();
        let frame_bytes = rgba_bytes(w.into(), h.into())?;
        let tps_num = anim.tps_numerator.max(1) as u64;
        let tps_den = anim.tps_denominator.max(1) as u64;
        let num_plays = anim.num_loops;

        let mut frames = Vec::with_capacity(count);
        let mut total_duration_ms = 0u64;
        let anchor_charge = charge_slot.take().ok_or_else(limit)?;
        let mut raw_frames = Vec::with_capacity(count);

        for idx in 0..count {
            let render = image
                .render_frame(idx)
                .map_err(|e| decode_err(e.to_string()))?;
            let (fw, fh, rgba) = render_to_rgba(&image, &render, frame_bytes)?;
            if fw != w || fh != h {
                continue;
            }
            let delay_ms = if render.duration() == 0 {
                100
            } else {
                ((u64::from(render.duration()) * 1000 * tps_den) / tps_num).max(10) as u32
            };
            total_duration_ms = total_duration_ms.saturating_add(u64::from(delay_ms));
            raw_frames.push((rgba, delay_ms));
        }

        if raw_frames.len() < 2 {
            *charge_slot = Some(anchor_charge);
            return Ok(None);
        }

        let mut extra_charges = Vec::with_capacity(raw_frames.len().saturating_sub(1));
        for (rgba, _) in raw_frames.iter().skip(1) {
            extra_charges.push(anchor_charge.reserve_more(rgba.capacity())?);
        }
        let mut iter = raw_frames.into_iter();
        let (first_rgba, first_delay) = iter.next().unwrap();
        let first_blob = Blob::new(Arc::new(Pixels(first_rgba, anchor_charge, Default::default())));
        frames.push(AnimatedFrame { blob: first_blob.clone(), delay_ms: first_delay });
        for ((rgba, delay_ms), extra) in iter.zip(extra_charges) {
            let blob = Blob::new(Arc::new(Pixels(rgba, extra, Default::default())));
            frames.push(AnimatedFrame { blob, delay_ms });
        }

        Ok(Some(Raster {
            width: w,
            height: h,
            blob: first_blob,
            orientation,
            animation: Some(Arc::new(AnimatedRaster {
                frames,
                num_plays,
                total_duration_ms,
            })),
            density: (1.0, 1.0),
        }))
    }
}
