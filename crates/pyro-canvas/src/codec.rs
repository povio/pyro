//! Image decoding (for `drawImage`, patterns and `createImageBitmap`) and
//! encoding (`toDataURL`, `toBlob`, `convertToBlob`).

use std::io::Cursor;

use crate::{valid_size, Encoding, Pixmap};

/// Most memory one decode may allocate.
const MAX_DECODE_BYTES: u64 = 256 * 1024 * 1024;

/// The first frame of a PNG, JPEG, GIF or WebP image, premultiplied, or
/// `None` for anything else, a corrupt image or one larger than a canvas may
/// be (decoding stops at the header).
pub fn decode(bytes: &[u8]) -> Option<Pixmap> {
    decode_oriented(bytes, false)
}

/// Rasterizes an SVG image at its natural size: premultiplied RGBA rows, and the width and height.
pub type SvgDecoder = fn(&[u8], Option<&str>, &pyro_raster::PageRasters) -> Option<(Vec<u8>, u32, u32, pyro_raster::Reservation)>;

/// Rasterizes an SVG image at the requested target pixel dimensions `(width, height)`.
pub type SvgSizedDecoder = fn(&[u8], u32, u32, Option<&str>, &pyro_raster::PageRasters) -> Option<(Vec<u8>, pyro_raster::Reservation)>;

static SVG_DECODER: std::sync::OnceLock<SvgDecoder> = std::sync::OnceLock::new();
static SVG_SIZED_DECODER: std::sync::OnceLock<SvgSizedDecoder> = std::sync::OnceLock::new();

/// Registers the SVG rasterizer [`decode`] uses for SVG images (`pyro-render` registers one: an
/// `<img>` of an SVG drawn by `drawImage` drew nothing).
pub fn set_svg_decoder(decoder: SvgDecoder) {
    let _ = SVG_DECODER.set(decoder);
}

/// Registers the target-sized SVG rasterizer used by `createImageBitmap` resize options.
pub fn set_svg_sized_decoder(decoder: SvgSizedDecoder) {
    let _ = SVG_SIZED_DECODER.set(decoder);
}

/// Rasterizes an SVG image directly at `(width, height)` pixels.
pub fn decode_svg_bitmap_at_size(
    bytes: &[u8],
    width: u32,
    height: u32,
    page: &pyro_raster::PageRasters,
) -> Option<crate::Bitmap> {
    decode_svg_bitmap_at_size_with_fragment(bytes, width, height, None, page)
}

/// Like [`decode_svg_bitmap_at_size`], applying `fragment` as the SVG `:target` element id.
pub fn decode_svg_bitmap_at_size_with_fragment(
    bytes: &[u8],
    width: u32,
    height: u32,
    fragment: Option<&str>,
    page: &pyro_raster::PageRasters,
) -> Option<crate::Bitmap> {
    if !valid_size(width, height) {
        return None;
    }
    let (rgba, charge) = SVG_SIZED_DECODER.get()?(bytes, width, height, fragment, page)?;
    let pixmap = crate::pixmap_from_premultiplied(rgba, width, height)?;
    let mut bitmap = crate::Bitmap::new(pixmap)?;
    bitmap.page_charge = Some(std::sync::Arc::new(charge));
    Some(bitmap)
}

/// Whether `bytes` look like an SVG document (XML whose root is `<svg>`, or SVGZ): an image
/// [`decode`] rasterizes (at no more than a fixed number of pixels, so smaller than its natural
/// size when that is huge).
pub fn is_svg(bytes: &[u8]) -> bool {
    looks_like_svg(bytes)
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        return true;
    }
    let head = &bytes[..bytes.len().min(4096)];
    let text = String::from_utf8_lossy(head);
    let text = text.trim_start_matches('\u{feff}').trim_start();
    text.starts_with('<') && text.contains("<svg")
}

/// [`decode`], the pixels turned as the image's EXIF orientation says when `oriented` (an
/// `<img>` drawn as `image-orientation: from-image` shows it, or an opaque one).
pub fn decode_oriented(bytes: &[u8], oriented: bool) -> Option<Pixmap> {
    // pyro: an SVG image, rasterized at its natural size by the registered decoder.
    if let Some(decoder) = SVG_DECODER.get().filter(|_| looks_like_svg(bytes)) {
        let (rgba, w, h, _charge) = decoder(bytes, None, &Default::default())?;
        return crate::pixmap_from_premultiplied(rgba, w, h);
    }
    if pyro_raster::is_imageio_format(bytes) {
        let (stored_width, stored_height, _) = pyro_raster::jxl_geometry(bytes).ok()?;
        if !valid_size(stored_width, stored_height) {
            return None;
        }
        let raster = pyro_raster::PageRasters::default().decode(bytes).ok()?;
        let (pixels, w, h) = unorient_raster(&raster, stored_width, stored_height, oriented)?;
        return crate::pixmap_from_straight(pixels, w, h);
    }
    use image::ImageDecoder;
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(crate::MAX_SIDE);
    limits.max_image_height = Some(crate::MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    if !valid_size(w, h) {
        return None;
    }
    let orientation = if oriented {
        decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms)
    } else {
        image::metadata::Orientation::NoTransforms
    };
    let mut image = image::DynamicImage::from_decoder(decoder).ok()?;
    if oriented {
        image.apply_orientation(orientation);
    }
    let rgba = image.into_rgba8();
    let (w, h) = rgba.dimensions();
    crate::pixmap_from_straight(rgba.into_raw(), w, h)
}

pub fn decode_bitmap(bytes: &[u8], oriented: bool, page: &pyro_raster::PageRasters) -> Option<crate::Bitmap> {
    decode_bitmap_with_fragment(bytes, oriented, None, page)
}

/// Like [`decode_bitmap`], applying `fragment` as the SVG `:target` element id when decoding SVG bytes.
pub fn decode_bitmap_with_fragment(
    bytes: &[u8],
    oriented: bool,
    fragment: Option<&str>,
    page: &pyro_raster::PageRasters,
) -> Option<crate::Bitmap> {
    let (pixmap, charge) = if looks_like_svg(bytes) {
        let (rgba, width, height, charge) = SVG_DECODER.get()?(bytes, fragment, page)?;
        (crate::pixmap_from_premultiplied(rgba, width, height)?, charge)
    } else {
        let (stored_width, stored_height) = if pyro_raster::is_imageio_format(bytes) {
            let (w, h, _) = pyro_raster::jxl_geometry(bytes).ok()?;
            (w, h)
        } else {
            let reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
            reader.into_dimensions().ok()?
        };
        if !valid_size(stored_width, stored_height) { return None; }
        let raster = page.decode(bytes).ok()?;
        let input = raster.blob.data();
        let charge = page.reserve(input.len()).ok()?;
        let (pixels, width, height) = unorient_raster(&raster, stored_width, stored_height, oriented)?;
        (crate::pixmap_from_straight(pixels, width, height)?, charge)
    };
    let mut bitmap = crate::Bitmap::new(pixmap)?;
    bitmap.page_charge = Some(std::sync::Arc::new(charge));
    Some(bitmap)
}

fn unorient_raster(
    raster: &pyro_raster::Raster,
    stored_width: u32,
    stored_height: u32,
    oriented: bool,
) -> Option<(Vec<u8>, u32, u32)> {
    let input = raster.blob.data();
    if oriented || raster.orientation == 1 {
        return Some((input.to_vec(), raster.width, raster.height));
    }
    let width = stored_width as usize;
    let height = stored_height as usize;
    let rw = raster.width as usize;
    let rh = raster.height as usize;
    let expected = width.checked_mul(height)?.checked_mul(4)?;
    if input.len() < expected || rw.checked_mul(rh)?.checked_mul(4)? > input.len() {
        return None;
    }
    let mut pixels = vec![0u8; expected];
    match raster.orientation {
        2 => {
            if rw < width || rh < height {
                return None;
            }
            for row in 0..height {
                let dst_row = &mut pixels[row * width * 4..(row + 1) * width * 4];
                let src_row = &input[row * rw * 4..row * rw * 4 + width * 4];
                for col in 0..width {
                    let s = (width - 1 - col) * 4;
                    dst_row[col * 4..col * 4 + 4].copy_from_slice(&src_row[s..s + 4]);
                }
            }
        }
        3 => {
            if rw < width || rh < height {
                return None;
            }
            for row in 0..height {
                let dst_row = &mut pixels[row * width * 4..(row + 1) * width * 4];
                let sy = height - 1 - row;
                let src_row = &input[sy * rw * 4..sy * rw * 4 + width * 4];
                for col in 0..width {
                    let s = (width - 1 - col) * 4;
                    dst_row[col * 4..col * 4 + 4].copy_from_slice(&src_row[s..s + 4]);
                }
            }
        }
        4 => {
            if rw < width || rh < height {
                return None;
            }
            for row in 0..height {
                let dst_row = &mut pixels[row * width * 4..(row + 1) * width * 4];
                let sy = height - 1 - row;
                dst_row.copy_from_slice(&input[sy * rw * 4..sy * rw * 4 + width * 4]);
            }
        }
        5 => {
            if rw < height || rh < width {
                return None;
            }
            for row in 0..height {
                let dst_row = &mut pixels[row * width * 4..(row + 1) * width * 4];
                for col in 0..width {
                    let s = (col * rw + row) * 4;
                    dst_row[col * 4..col * 4 + 4].copy_from_slice(&input[s..s + 4]);
                }
            }
        }
        6 => {
            if rw < height || rh < width {
                return None;
            }
            for row in 0..height {
                let dst_row = &mut pixels[row * width * 4..(row + 1) * width * 4];
                let x = height - 1 - row;
                for col in 0..width {
                    let s = (col * rw + x) * 4;
                    dst_row[col * 4..col * 4 + 4].copy_from_slice(&input[s..s + 4]);
                }
            }
        }
        7 => {
            if rw < height || rh < width {
                return None;
            }
            for row in 0..height {
                let dst_row = &mut pixels[row * width * 4..(row + 1) * width * 4];
                let x = height - 1 - row;
                for col in 0..width {
                    let s = ((width - 1 - col) * rw + x) * 4;
                    dst_row[col * 4..col * 4 + 4].copy_from_slice(&input[s..s + 4]);
                }
            }
        }
        8 => {
            if rw < height || rh < width {
                return None;
            }
            for row in 0..height {
                let dst_row = &mut pixels[row * width * 4..(row + 1) * width * 4];
                for col in 0..width {
                    let s = ((width - 1 - col) * rw + row) * 4;
                    dst_row[col * 4..col * 4 + 4].copy_from_slice(&input[s..s + 4]);
                }
            }
        }
        _ => return None,
    }
    Some((pixels, stored_width, stored_height))
}

/// Reads a PNG's 4-byte `cICP` chunk (`[primaries, transfer, matrix, full_range]`) if present
/// before the first `IDAT` chunk.
pub fn png_cicp(bytes: &[u8]) -> Option<[u8; 4]> {
    let mut rest = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    while rest.len() >= 12 {
        let length = u32::from_be_bytes(rest[..4].try_into().ok()?) as usize;
        let kind = &rest[4..8];
        if kind == b"IDAT" {
            return None;
        }
        let data = rest.get(8..8usize.checked_add(length)?)?;
        if kind == b"cICP" && data.len() == 4 {
            return Some([data[0], data[1], data[2], data[3]]);
        }
        rest = rest.get(12usize.checked_add(length)?..)?;
    }
    None
}

/// Decodes a PNG's raw pixel values without applying ICC/cICP color-space conversion to sRGB,
/// preserving wide-gamut / linear-light channels for callers that track the cICP color space.
pub fn decode_raw_png_bitmap(bytes: &[u8], page: &pyro_raster::PageRasters) -> Option<crate::Bitmap> {
    use image::ImageDecoder;
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(crate::MAX_SIDE);
    limits.max_image_height = Some(crate::MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    if !valid_size(w, h) {
        return None;
    }
    let charge = page.reserve(w as usize * h as usize * 4).ok()?;
    let rgba = image::DynamicImage::from_decoder(decoder).ok()?.into_rgba8();
    let (w, h) = rgba.dimensions();
    let pixmap = crate::pixmap_from_straight(rgba.into_raw(), w, h)?;
    let mut bitmap = crate::Bitmap::new(pixmap)?;
    bitmap.page_charge = Some(std::sync::Arc::new(charge));
    Some(bitmap)
}

/// Color space of a wide-gamut / linear decoded bitmap before drawing onto a canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodedColorSpace {
    Srgb,
    SrgbLinear,
    DisplayP3,
    DisplayP3Linear,
}

/// Decoded bitmap with wide-gamut support: for images tagged with an ICC profile differing from
/// both sRGB and Display P3 (e.g., Adobe RGB or BT.2020), `pixmap` holds the direct ICC-to-sRGB
/// conversion and `display_p3` holds the direct ICC-to-Display-P3 conversion so neither gamut
/// suffers double conversion/clamping.
pub struct WideGamutBitmap {
    pub pixmap: crate::Bitmap,
    pub space: DecodedColorSpace,
    pub display_p3: Option<crate::Bitmap>,
    pub float_pixels: Option<Vec<f32>>,
}

/// Wraps straight `rgba` bytes (`w` x `h`) into a `Bitmap` charged to `page`.
fn rgba_to_bitmap(rgba: Vec<u8>, w: u32, h: u32, page: &pyro_raster::PageRasters) -> Option<crate::Bitmap> {
    if !valid_size(w, h) {
        return None;
    }
    let charge = page.reserve(rgba.len()).ok()?;
    let pixmap = crate::pixmap_from_straight(rgba, w, h)?;
    let mut bitmap = crate::Bitmap::new(pixmap)?;
    bitmap.page_charge = Some(std::sync::Arc::new(charge));
    Some(bitmap)
}

/// Applies optional EXIF orientation to a `DynamicImage` and builds a `page`-charged `Bitmap`.
fn oriented_image_to_bitmap(
    mut img: image::DynamicImage,
    orientation: image::metadata::Orientation,
    oriented: bool,
    page: &pyro_raster::PageRasters,
) -> Option<crate::Bitmap> {
    if oriented {
        img.apply_orientation(orientation);
    }
    let (w, h) = (img.width(), img.height());
    rgba_to_bitmap(img.into_rgba8().into_raw(), w, h, page)
}

/// Decodes a CMYK/YCCK JPEG with an embedded CMYK ICC profile directly into sRGB + Display P3 bitmaps.
fn decode_cmyk_jpeg_srgb_and_p3(
    bytes: &[u8],
    oriented: bool,
    page: &pyro_raster::PageRasters,
) -> Option<(crate::Bitmap, crate::Bitmap)> {
    let (srgb_img, p3_img, orientation) = pyro_raster::decode_jpeg_cmyk_srgb_and_p3(bytes)?;
    let srgb = oriented_image_to_bitmap(srgb_img, orientation, oriented, page)?;
    let p3 = oriented_image_to_bitmap(p3_img, orientation, oriented, page)?;
    Some((srgb, p3))
}

/// Decodes a wide-gamut or linear-light image (via PNG `cICP` or a non-sRGB RGB `iCCP` ICC
/// profile) without clamping out-of-sRGB-gamut channels to sRGB. Returns `None` for ordinary sRGB,
/// untagged, grayscale/CMYK, or undecodable images so callers can fall back to standard decoding.
pub fn decode_wide_gamut_bitmap(
    bytes: &[u8],
    oriented: bool,
    page: &pyro_raster::PageRasters,
) -> Option<WideGamutBitmap> {
    match png_cicp(bytes) {
        Some([1, 8, 0, 1]) => {
            return decode_raw_png_u8_and_float(bytes, page).map(|(pixmap, float_pixels)| WideGamutBitmap {
                pixmap,
                space: DecodedColorSpace::SrgbLinear,
                display_p3: None,
                float_pixels,
            });
        }
        Some([12, 13, 0, 1]) => {
            return decode_raw_png_u8_and_float(bytes, page).map(|(pixmap, float_pixels)| WideGamutBitmap {
                pixmap,
                space: DecodedColorSpace::DisplayP3,
                display_p3: None,
                float_pixels,
            });
        }
        Some([12, 8, 0, 1]) => {
            return decode_raw_png_u8_and_float(bytes, page).map(|(pixmap, float_pixels)| WideGamutBitmap {
                pixmap,
                space: DecodedColorSpace::DisplayP3Linear,
                display_p3: None,
                float_pixels,
            });
        }
        Some([primaries @ (1 | 12), 16, 0, 1]) => {
            let space = if primaries == 12 {
                DecodedColorSpace::DisplayP3Linear
            } else {
                DecodedColorSpace::SrgbLinear
            };
            return decode_raw_png_u8_and_float(bytes, page).map(|(pixmap, float_pixels)| {
                let float_pixels = float_pixels.map(|mut fp| {
                    const M1: f64 = 2610.0 / 16384.0;
                    const M2: f64 = 2523.0 / 4096.0 * 128.0;
                    const C1: f64 = 3424.0 / 4096.0;
                    const C2: f64 = 2413.0 / 4096.0 * 32.0;
                    const C3: f64 = 2392.0 / 4096.0 * 32.0;
                    for px in fp.chunks_exact_mut(4) {
                        for ch in &mut px[..3] {
                            let e = f64::from((*ch).clamp(0.0, 1.0));
                            let em2 = e.powf(1.0 / M2);
                            let num = (em2 - C1).max(0.0);
                            let den = (C2 - C3 * em2).max(1e-12);
                            let l = (num / den).powf(1.0 / M1);
                            *ch = (l * 10000.0 / 203.0) as f32;
                        }
                    }
                    fp
                });
                WideGamutBitmap {
                    pixmap,
                    space,
                    display_p3: None,
                    float_pixels,
                }
            });
        }
        _ => {}
    }
    if looks_like_svg(bytes) {
        if let Some(p3_svg) = pyro_raster::rewrite_svg_display_p3(bytes, false) {
            let decoder = SVG_DECODER.get()?;
            let (srgb_rgba, sw, sh, srgb_charge) = decoder(bytes, None, page)?;
            let (p3_rgba, pw, ph, p3_charge) = decoder(&p3_svg, None, page)?;
            let mut srgb_bmp = crate::Bitmap::new(crate::pixmap_from_premultiplied(srgb_rgba, sw, sh)?)?;
            srgb_bmp.page_charge = Some(std::sync::Arc::new(srgb_charge));
            let mut p3_bmp = crate::Bitmap::new(crate::pixmap_from_premultiplied(p3_rgba, pw, ph)?)?;
            p3_bmp.page_charge = Some(std::sync::Arc::new(p3_charge));
            return Some(WideGamutBitmap {
                pixmap: srgb_bmp,
                space: DecodedColorSpace::Srgb,
                display_p3: Some(p3_bmp),
                float_pixels: None,
            });
        }
        return None;
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        if let Some((srgb, p3)) = decode_cmyk_jpeg_srgb_and_p3(bytes, oriented, page) {
            return Some(WideGamutBitmap {
                pixmap: srgb,
                space: DecodedColorSpace::Srgb,
                display_p3: Some(p3),
                float_pixels: None,
            });
        }
    }
    use image::ImageDecoder as _;
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    if !valid_size(w, h) {
        return None;
    }
    let icc = decoder.icc_profile().ok().flatten()?;
    if !pyro_raster::icc::is_non_srgb_rgb(&icc) {
        return None;
    }
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(decoder).ok()?;
    if oriented {
        img.apply_orientation(orientation);
    }
    let (out_w, out_h) = (img.width(), img.height());
    if !valid_size(out_w, out_h) {
        return None;
    }
    let mut rgba = img.into_rgba8().into_raw();
    let mut srgb_rgba = rgba.clone();
    let converted_to_p3 = pyro_raster::icc::to_display_p3(&icc, &mut rgba)?;
    let p3_bitmap = rgba_to_bitmap(rgba, out_w, out_h, page)?;
    if !converted_to_p3 {
        return Some(WideGamutBitmap {
            pixmap: p3_bitmap,
            space: DecodedColorSpace::DisplayP3,
            display_p3: None,
            float_pixels: None,
        });
    }
    pyro_raster::apply_icc_to_srgb(&icc, &mut srgb_rgba);
    let srgb_bitmap = rgba_to_bitmap(srgb_rgba, out_w, out_h, page)?;
    Some(WideGamutBitmap {
        pixmap: srgb_bitmap,
        space: DecodedColorSpace::Srgb,
        display_p3: Some(p3_bitmap),
        float_pixels: None,
    })
}

/// Decodes a PNG once, returning both its raw `Bitmap` and (for 16-bit PNGs) straight RGBA `f32`
/// samples in `[0.0, 1.0]`.
fn decode_raw_png_u8_and_float(bytes: &[u8], page: &pyro_raster::PageRasters) -> Option<(crate::Bitmap, Option<Vec<f32>>)> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_ignore_text_chunk(true);
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    if info.bit_depth != png::BitDepth::Sixteen {
        drop(reader);
        return decode_raw_png_bitmap(bytes, page).map(|bmp| (bmp, None));
    }
    let (w, h) = (info.width, info.height);
    if !valid_size(w, h) {
        return None;
    }
    let color = info.color_type;
    let buf_size = reader.output_buffer_size()?;
    if buf_size > MAX_DECODE_BYTES as usize {
        return None;
    }
    let mut buf = vec![0u8; buf_size];
    let frame = reader.next_frame(&mut buf).ok()?;
    let raw = &buf[..frame.buffer_size()];
    let pixels = (frame.width as usize) * (frame.height as usize);
    let mut out_f = Vec::with_capacity(pixels * 4);
    let mut out_u8 = Vec::with_capacity(pixels * 4);
    const INV_65535: f32 = 1.0 / 65535.0;
    match color {
        png::ColorType::Rgba if raw.len() >= pixels * 8 => {
            for p in raw[..pixels * 8].chunks_exact(8) {
                for ch in p.chunks_exact(2) {
                    let v = u16::from_be_bytes([ch[0], ch[1]]);
                    out_f.push(f32::from(v) * INV_65535);
                    out_u8.push((v >> 8) as u8);
                }
            }
        }
        png::ColorType::Rgb if raw.len() >= pixels * 6 => {
            for p in raw[..pixels * 6].chunks_exact(6) {
                for ch in p.chunks_exact(2) {
                    let v = u16::from_be_bytes([ch[0], ch[1]]);
                    out_f.push(f32::from(v) * INV_65535);
                    out_u8.push((v >> 8) as u8);
                }
                out_f.push(1.0);
                out_u8.push(255);
            }
        }
        png::ColorType::GrayscaleAlpha if raw.len() >= pixels * 4 => {
            for p in raw[..pixels * 4].chunks_exact(4) {
                let g = u16::from_be_bytes([p[0], p[1]]);
                let a = u16::from_be_bytes([p[2], p[3]]);
                let gf = f32::from(g) * INV_65535;
                let gu = (g >> 8) as u8;
                out_f.extend_from_slice(&[gf, gf, gf, f32::from(a) * INV_65535]);
                out_u8.extend_from_slice(&[gu, gu, gu, (a >> 8) as u8]);
            }
        }
        png::ColorType::Grayscale if raw.len() >= pixels * 2 => {
            for p in raw[..pixels * 2].chunks_exact(2) {
                let g = u16::from_be_bytes([p[0], p[1]]);
                let gf = f32::from(g) * INV_65535;
                let gu = (g >> 8) as u8;
                out_f.extend_from_slice(&[gf, gf, gf, 1.0]);
                out_u8.extend_from_slice(&[gu, gu, gu, 255]);
            }
        }
        _ => return None,
    }
    let bitmap = rgba_to_bitmap(out_u8, frame.width, frame.height, page)?;
    Some((bitmap, Some(out_f)))
}

/// Encodes 16-bit RGBA pixels as a PNG with an optional `cICP` chunk.
pub fn encode_rgba16_png_with_cicp(
    rgba16: &[u16],
    width: u32,
    height: u32,
    cicp: Option<[u8; 4]>,
) -> Option<Vec<u8>> {
    let cap = ((width as usize).saturating_mul(height as usize)).min(4 << 20);
    let mut out = Vec::with_capacity(cap);
    let mut enc = png::Encoder::new(&mut out, width, height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Sixteen);
    enc.set_compression(png::Compression::Fastest);
    let mut w = enc.write_header().ok()?;
    if let Some(cicp) = cicp {
        w.write_chunk(png::chunk::ChunkType(*b"cICP"), &cicp).ok()?;
    }
    let mut bytes = Vec::with_capacity(rgba16.len() * 2);
    for &v in rgba16 {
        bytes.extend_from_slice(&v.to_be_bytes());
    }
    w.write_image_data(&bytes).ok()?;
    w.finish().ok()?;
    Some(out)
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn pack_rgba_to_rgb_neon(mut src: *const u8, mut dst: *mut u8, chunks: usize) {
    use std::arch::aarch64::*;
    unsafe {
        for _ in 0..chunks {
            let px = vld4q_u8(src);
            vst3q_u8(dst, uint8x16x3_t(px.0, px.1, px.2));
            src = src.add(64);
            dst = dst.add(48);
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn premul_rgba_to_rgb_neon(mut src: *const u8, mut dst: *mut u8, chunks: usize) {
    use std::arch::aarch64::*;
    #[target_feature(enable = "neon")]
    #[inline]
    unsafe fn mul_chan(c: uint8x16_t, a: uint8x16_t, c128: uint16x8_t) -> uint8x16_t {
        let t_lo = vaddq_u16(vmull_u8(vget_low_u8(c), vget_low_u8(a)), c128);
        let r_lo = vshrn_n_u16::<8>(vaddq_u16(t_lo, vshrq_n_u16::<8>(t_lo)));
        let t_hi = vaddq_u16(vmull_u8(vget_high_u8(c), vget_high_u8(a)), c128);
        let r_hi = vshrn_n_u16::<8>(vaddq_u16(t_hi, vshrq_n_u16::<8>(t_hi)));
        vcombine_u8(r_lo, r_hi)
    }
    unsafe {
        let c128 = vdupq_n_u16(128);
        for _ in 0..chunks {
            let px = vld4q_u8(src);
            let out = if vminvq_u8(px.3) == 255 {
                uint8x16x3_t(px.0, px.1, px.2)
            } else {
                uint8x16x3_t(
                    mul_chan(px.0, px.3, c128),
                    mul_chan(px.1, px.3, c128),
                    mul_chan(px.2, px.3, c128),
                )
            };
            vst3q_u8(dst, out);
            src = src.add(64);
            dst = dst.add(48);
        }
    }
}

/// Encodes premultiplied RGBA rows (`width` by `height`) directly as JPEG (over black)
/// without an intermediate unpremultiply/re-premultiply roundtrip.
pub fn encode_premultiplied_jpeg(premul_rgba: &[u8], width: u32, height: u32, quality: f32) -> Option<Vec<u8>> {
    let pixels = (width as usize).checked_mul(height as usize)?;
    if premul_rgba.len() < pixels * 4 {
        return None;
    }
    let mut out = Vec::new();
    let mut rgb = Vec::with_capacity(pixels * 3);
    let mut src_off = 0usize;
    #[cfg(target_arch = "aarch64")]
    {
        let chunks = pixels / 16;
        if chunks > 0 {
            // SAFETY: `rgb` has capacity `pixels * 3 >= chunks * 48`, and `premul_rgba` has `>= chunks * 64` bytes.
            unsafe {
                pack_rgba_to_rgb_neon(premul_rgba.as_ptr(), rgb.as_mut_ptr(), chunks);
                rgb.set_len(chunks * 48);
            }
            src_off = chunks * 64;
        }
    }
    for p in premul_rgba[src_off..pixels * 4].chunks_exact(4) {
        rgb.extend_from_slice(&p[..3]);
    }
    let quality = (quality.clamp(0.0, 1.0) * 100.0).round().max(1.0) as u8;
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .encode(&rgb, width, height, image::ExtendedColorType::Rgb8)
        .ok()?;
    Some(out)
}

/// Straight RGBA rows (`width` by `height`) in `encoding`.
pub fn encode(rgba: &[u8], width: u32, height: u32, encoding: Encoding) -> Option<Vec<u8>> {
    encode_with_cicp(rgba, width, height, encoding, None)
}

/// [`encode`] with an optional PNG `cICP` chunk (`[primaries, transfer, matrix, full_range]`).
pub fn encode_with_cicp(
    rgba: &[u8],
    width: u32,
    height: u32,
    encoding: Encoding,
    cicp: Option<[u8; 4]>,
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    match encoding {
        Encoding::Png => {
            out.reserve(((width as usize).saturating_mul(height as usize)).min(4 << 20));
            let mut enc = png::Encoder::new(&mut out, width, height);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_compression(png::Compression::Fastest);
            let mut w = enc.write_header().ok()?;
            if let Some(cicp) = cicp {
                w.write_chunk(png::chunk::ChunkType(*b"cICP"), &cicp).ok()?;
            }
            w.write_image_data(rgba).ok()?;
            w.finish().ok()?;
        }
        Encoding::Jpeg(quality) => {
            // No alpha in JPEG: transparent pixels are composited onto
            // black, as browsers do.
            let pixels = (width as usize).checked_mul(height as usize)?;
            if rgba.len() < pixels * 4 {
                return None;
            }
            let mut rgb = Vec::with_capacity(pixels * 3);
            let mut src_off = 0usize;
            #[cfg(target_arch = "aarch64")]
            {
                let chunks = pixels / 16;
                if chunks > 0 {
                    // SAFETY: `rgb` has capacity `pixels * 3 >= chunks * 48`, `rgba` has `>= chunks * 64` bytes.
                    unsafe {
                        premul_rgba_to_rgb_neon(rgba.as_ptr(), rgb.as_mut_ptr(), chunks);
                        rgb.set_len(chunks * 48);
                    }
                    src_off = chunks * 64;
                }
            }
            for p in rgba[src_off..pixels * 4].chunks_exact(4) {
                let a = u32::from(p[3]);
                if a == 255 {
                    rgb.extend_from_slice(&p[..3]);
                } else if a == 0 {
                    rgb.extend_from_slice(&[0, 0, 0]);
                } else {
                    for &c in &p[..3] {
                        let t = u32::from(c) * a + 128;
                        rgb.push(((t + (t >> 8)) >> 8) as u8);
                    }
                }
            }
            let quality = (quality.clamp(0.0, 1.0) * 100.0).round().max(1.0) as u8;
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
                .encode(&rgb, width, height, image::ExtendedColorType::Rgb8)
                .ok()?;
        }
        Encoding::Webp => {
            image::codecs::webp::WebPEncoder::new_lossless(&mut out)
                .encode(rgba, width, height, image::ExtendedColorType::Rgba8)
                .ok()?;
        }
    }
    Some(out)
}

/// `toDataURL`/`toBlob` type: PNG unless JPEG or WebP is asked for, with
/// the MIME type the result has.
pub fn encoding_for(mime: &str, quality: Option<f64>) -> (Encoding, &'static str) {
    let quality = quality.filter(|q| (0.0..=1.0).contains(q)).map_or(0.92, |q| q as f32);
    match mime.to_ascii_lowercase().as_str() {
        "image/jpeg" => (Encoding::Jpeg(quality), "image/jpeg"),
        "image/webp" => (Encoding::Webp, "image/webp"),
        _ => (Encoding::Png, "image/png"),
    }
}
