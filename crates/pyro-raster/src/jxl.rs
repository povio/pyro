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

#[cfg(target_os = "macos")]
pub fn jxl_geometry(bytes: &[u8]) -> ImageResult<(u32, u32, u8)> {
    macos::geometry(bytes)
}

#[cfg(not(target_os = "macos"))]
pub fn jxl_geometry(bytes: &[u8]) -> ImageResult<(u32, u32, u8)> {
    let _ = bytes;
    Err(unsupported())
}

#[cfg(target_os = "macos")]
pub(crate) fn decode_jxl_rgba(bytes: &[u8], max_alloc: usize) -> ImageResult<(u32, u32, u8, Vec<u8>)> {
    macos::decode_rgba(bytes, max_alloc)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn decode_jxl_rgba(bytes: &[u8], max_alloc: usize) -> ImageResult<(u32, u32, u8, Vec<u8>)> {
    let _ = (bytes, max_alloc);
    Err(unsupported())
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

    /// Fallback animated GIF decoder via macOS ImageIO when the Rust `gif` crate rejects lenient
    /// LZW streams (e.g. WPT `gif/reset-no-gce-1.html`).
    pub(super) fn decode_animated_gif(
        bytes: &[u8],
        max_frames: usize,
    ) -> Option<(u32, u32, Vec<(Vec<u8>, u32)>)> {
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
                if !gif_dict.is_null() {
                    if let Some(secs) = dict_f64(gif_dict, k_unclamped).or_else(|| dict_f64(gif_dict, k_delay)) {
                        if secs.is_finite() && secs > 0.0 {
                            delay_ms = (secs * 1000.0).round().min(f64::from(u32::MAX)) as u32;
                        }
                    }
                }
            }
            out_frames.push((rgba, delay_ms));
        }
        Some((canvas_w, canvas_h, out_frames))
    }
}
