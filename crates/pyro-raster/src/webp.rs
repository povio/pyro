//! WebP container-versus-bitstream checks, run before image-webp (0.2.4) sees a file.
//!
//! image-webp trusts the container for the output size but decodes each VP8 bitstream at the size
//! of its own frame header: it allocates the VP8 planes (up to 16383 x 16383, ~400 MB) before it
//! compares that size with the VP8X canvas or the ANMF frame, and in an animated frame with an
//! ALPH chunk it never compares them, writing a larger frame into the frame-sized buffer (an
//! out-of-bounds panic). [`check`] walks the chunks exactly as the decoder does and rejects a file
//! whose VP8 / VP8L frame headers disagree with the size they are decoded into, before any of it
//! is decoded; it also returns the scratch memory decoding the first frame takes (what `decode`
//! charges to the caller's budget besides the final RGBA pixels).

use std::io::Cursor;
use std::sync::{Arc, OnceLock};

use image::{
    AnimationDecoder, ImageDecoder, ImageError, ImageFormat, ImageResult,
    codecs::webp::WebPDecoder,
    error::DecodingError,
    metadata::LoopCount,
};

use crate::apng::LazyFrameSource;
use crate::{AnimatedRaster, PageRasters, Pixels, Raster, Reservation, icc, limit, rgba_bytes};

/// Maximum number of frames we pre-composite for a single animated WebP so hostile files cannot
/// exhaust the page raster budget.
const MAX_WEBP_FRAMES: usize = 256;

fn invalid(message: &str) -> ImageError {
    ImageError::Decoding(DecodingError::new(ImageFormat::WebP.into(), message.to_owned()))
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u24_at(bytes: &[u8], at: usize) -> Option<u32> {
    let b = bytes.get(at..at + 3)?;
    Some(u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16)
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// A chunk header at `at`: its fourcc, the offset of its payload and its declared size.
fn chunk_at(bytes: &[u8], at: usize) -> Option<([u8; 4], usize, usize)> {
    let fourcc: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
    Some((fourcc, at + 8, u32_at(bytes, at + 4)? as usize))
}

/// The size of the chunk's data as the decoder steps over it (odd sizes padded).
fn rounded(size: usize) -> usize {
    size + (size & 1)
}

/// The size a VP8 bitstream (a "VP8 " chunk's payload at `at`) decodes at: its key frame header's.
/// A bitstream too short for the header is left to the decoder, which fails before allocating.
fn vp8_size(bytes: &[u8], at: usize) -> ImageResult<Option<(u32, u32)>> {
    let Some(tag) = u24_at(bytes, at) else { return Ok(None) };
    if tag & 1 != 0 {
        // Not a key frame: WebP holds key frames only (libwebp rejects the rest).
        return Err(invalid("VP8 frame is not a key frame"));
    }
    if bytes.get(at + 3..at + 6).is_some_and(|magic| magic != [0x9d, 0x01, 0x2a]) {
        return Err(invalid("VP8 frame has no start code"));
    }
    match (u16_at(bytes, at + 6), u16_at(bytes, at + 8)) {
        (Some(w), Some(h)) => Ok(Some((u32::from(w & 0x3fff), u32::from(h & 0x3fff)))),
        _ => Ok(None),
    }
}

/// The size a VP8L bitstream (a "VP8L" chunk's payload at `at`) declares.
fn vp8l_size(bytes: &[u8], at: usize) -> Option<(u32, u32)> {
    let header = u32_at(bytes, at + 1)?;
    Some(((header & 0x3fff) + 1, ((header >> 14) & 0x3fff) + 1))
}

/// Requires the bitstream of chunk `fourcc` (payload at `at`) to decode at `want`.
fn bitstream_matches(bytes: &[u8], fourcc: &[u8; 4], at: usize, want: (u32, u32)) -> ImageResult<()> {
    let size = match fourcc {
        b"VP8 " => vp8_size(bytes, at)?,
        b"VP8L" => vp8l_size(bytes, at),
        _ => return Ok(()),
    };
    match size {
        Some(size) if size != want => Err(invalid("frame bitstream size differs from its container")),
        _ => Ok(()),
    }
}

/// The VP8 decoder's planes for a `w` x `h` frame (Y, U and V over whole macroblocks).
fn vp8_planes(w: u32, h: u32) -> usize {
    let (mbw, mbh) = (w.div_ceil(16) as usize, h.div_ceil(16) as usize);
    mbw * 16 * mbh * 16 + 2 * (mbw * 8 * mbh * 8)
}

/// Checks the file and returns the scratch bytes decoding its first frame takes besides the final
/// RGBA pixels of the canvas.
pub(crate) fn check(bytes: &[u8]) -> ImageResult<usize> {
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WEBP") {
        return Ok(0);
    }
    let Some((fourcc, start, size)) = chunk_at(bytes, 12) else { return Ok(0) };
    match &fourcc {
        // Simple formats: the container's size is the bitstream's own header; RGB output for
        // lossy (converted to RGBA after), and an RGBA scratch for lossless without alpha.
        b"VP8 " => {
            let Some((w, h)) = vp8_size(bytes, start)? else { return Ok(0) };
            Ok(vp8_planes(w, h) + w as usize * h as usize * 3)
        }
        b"VP8L" => {
            let Some((w, h)) = vp8l_size(bytes, start) else { return Ok(0) };
            let alpha = u32_at(bytes, start + 1).is_some_and(|header| header >> 28 & 1 != 0);
            let pixels = w as usize * h as usize;
            Ok(if alpha { 0 } else { pixels * 3 + pixels * 4 })
        }
        b"VP8X" => extended(bytes, start, size),
        _ => Ok(0),
    }
}

fn extended(bytes: &[u8], start: usize, size: usize) -> ImageResult<usize> {
    let (Some(flags), Some(w), Some(h)) = (bytes.get(start), u24_at(bytes, start + 4), u24_at(bytes, start + 7)) else {
        return Ok(0);
    };
    let (canvas_w, canvas_h) = (w + 1, h + 1);
    let (alpha, animated) = (flags & 0x10 != 0, flags & 0x02 != 0);
    let canvas = canvas_w as usize * canvas_h as usize;
    // The decoder's output (RGBA with alpha, else RGB converted to RGBA after).
    let output = if alpha { 0 } else { canvas * 3 };
    // Every chunk after VP8X, as the decoder walks them; a superset of what it reads (it stops at
    // the RIFF size): every VP8 / VP8L it could decode is checked.
    let mut first_frame = None;
    let mut at = start + rounded(size);
    let mut frames = 0usize;
    let mut lossy = false;
    while let Some((fourcc, payload, size)) = chunk_at(bytes, at) {
        match &fourcc {
            b"VP8 " | b"VP8L" => {
                lossy |= &fourcc == b"VP8 ";
                bitstream_matches(bytes, &fourcc, payload, (canvas_w, canvas_h))?;
            }
            b"ANMF" => {
                frames += 1;
                first_frame.get_or_insert(at);
            }
            _ => {}
        }
        at = payload + rounded(size);
    }
    if !animated {
        let alpha_scratch = if alpha { canvas * 5 } else { 0 };
        let planes = if lossy { vp8_planes(canvas_w, canvas_h) } else { canvas * 4 };
        return Ok(output + planes + alpha_scratch);
    }
    // The frames, as the decoder steps from one to the next (by the declared ANMF size, unpadded).
    let mut scratch = 0;
    let mut at = first_frame.unwrap_or(usize::MAX);
    for index in 0..frames {
        let Some((fourcc, payload, anmf_size)) = chunk_at(bytes, at) else { break };
        if &fourcc != b"ANMF" {
            break;
        }
        let frame = (|| {
            let (x, y) = (u24_at(bytes, payload)? * 2, u24_at(bytes, payload + 3)? * 2);
            Some((x, y, u24_at(bytes, payload + 6)? + 1, u24_at(bytes, payload + 9)? + 1))
        })();
        let Some((x, y, fw, fh)) = frame else { break };
        if fw > 16384 || fh > 16384 || x + fw > canvas_w || y + fh > canvas_h {
            return Err(invalid("animation frame outside its canvas"));
        }
        // Its bitstream: VP8 or VP8L, or ALPH followed by VP8 (read where the decoder reads it).
        if let Some((fourcc, inner, inner_size)) = chunk_at(bytes, payload + 16) {
            let mut frame_alpha = false;
            if &fourcc == b"ALPH" {
                frame_alpha = true;
                match chunk_at(bytes, inner + rounded(inner_size)) {
                    Some((next, vp8, _)) if &next == b"VP8 " => bitstream_matches(bytes, b"VP8 ", vp8, (fw, fh))?,
                    Some(_) => return Err(invalid("animation frame's ALPH is not followed by VP8")),
                    None => {}
                }
            } else {
                bitstream_matches(bytes, &fourcc, inner, (fw, fh))?;
            }
            if index == 0 {
                let pixels = fw as usize * fh as usize;
                let planes = if &fourcc == b"VP8L" { 0 } else { vp8_planes(fw, fh) };
                let alpha_scratch = if frame_alpha { pixels * 5 } else { 0 };
                // The canvas it is composited on, the frame's own pixels, and what decoding them takes.
                scratch = output + canvas * 4 + pixels * 4 + planes + alpha_scratch;
            }
        }
        at = payload + anmf_size;
    }
    Ok(scratch)
}

/// Fast RIFF chunk header scan: extracts `ANMF` frame delays (ms) without decoding VP8/VP8L bitstreams.
fn scan_animated_webp_delays(bytes: &[u8]) -> Option<Vec<u32>> {
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WEBP") {
        return None;
    }
    let mut at = 12usize;
    let mut delays = Vec::new();
    while let Some((fourcc, payload, size)) = chunk_at(bytes, at) {
        if &fourcc == b"ANMF" {
            if let Some(dur) = u24_at(bytes, payload + 12) {
                delays.push(dur);
                if delays.len() >= MAX_WEBP_FRAMES {
                    break;
                }
            }
        }
        at = payload.saturating_add(rounded(size));
    }
    (delays.len() >= 2).then_some(delays)
}

struct WebpLazySource {
    frames_iter: Option<image::Frames<'static>>,
    srgb_xform: Option<icc::InPlaceTransform>,
    next_idx: usize,
    frame_bytes: usize,
    page: PageRasters,
}

// SAFETY: `WebPDecoder<Cursor<Arc<[u8]>>>` contains only pure-Rust owned state (no `Rc` or TLS)
// and `WebpLazySource` is exclusively accessed behind `LazyDriver`'s `Mutex`.
unsafe impl Send for WebpLazySource {}

impl LazyFrameSource for WebpLazySource {
    fn decode_up_to(&mut self, target_index: usize, slots: &[Arc<OnceLock<Arc<Pixels>>>]) {
        while self.next_idx <= target_index && self.next_idx < slots.len() {
            let Some(iter) = self.frames_iter.as_mut() else {
                break;
            };
            match iter.next() {
                Some(Ok(frame)) => {
                    let mut raw = frame.into_buffer().into_raw();
                    if raw.len() != self.frame_bytes {
                        self.frames_iter = None;
                        break;
                    }
                    if let Some(xform) = &self.srgb_xform {
                        icc::apply_srgb_transform(xform.as_ref(), &mut raw);
                    }
                    let Ok(charge) = self.page.reserve(raw.capacity()) else {
                        self.frames_iter = None;
                        break;
                    };
                    let _ = slots[self.next_idx].set(Arc::new(Pixels(raw, charge, Default::default())));
                    self.next_idx += 1;
                }
                _ => {
                    self.frames_iter = None;
                    self.next_idx = slots.len();
                    break;
                }
            }
        }
    }
}

/// Decodes an animated WebP (2+ frames) into a `Raster` whose `blob` is frame 0 and `animation`
/// lazily decodes frames `1..N` on demand. Returns `Ok(None)` for single-frame WebPs so they fall
/// through to the standard still-image path.
pub(crate) fn decode_animated_webp(
    bytes: &[u8],
    first_charge: &mut Option<Reservation>,
) -> ImageResult<Option<Raster>> {
    let Some(delays_ms) = scan_animated_webp_delays(bytes) else {
        return Ok(None);
    };
    let owned: Arc<[u8]> = Arc::from(bytes);
    let mut decoder = WebPDecoder::new(Cursor::new(owned))?;
    let profile = decoder.icc_profile().ok().flatten();
    let srgb_xform = profile.as_deref().and_then(icc::transform_to_srgb);
    let num_plays = match decoder.loop_count() {
        LoopCount::Infinite => 0,
        LoopCount::Finite(n) => n.get(),
    };
    let mut frames_iter = decoder.into_frames();

    let first = match frames_iter.next() {
        Some(Ok(frame)) => frame,
        Some(Err(err)) => return Err(err),
        None => return Ok(None),
    };

    let (canvas_w, canvas_h) = first.buffer().dimensions();
    let frame_bytes = rgba_bytes(u64::from(canvas_w), u64::from(canvas_h))?;
    let charge_ref = first_charge.as_ref().ok_or_else(limit)?;
    if frame_bytes != charge_ref.1 {
        return Err(limit());
    }
    let page = PageRasters { used: charge_ref.0.clone(), ..Default::default() };

    let mut raw0 = first.into_buffer().into_raw();
    if raw0.len() != frame_bytes {
        return Err(invalid("WebP frame dimensions mismatch"));
    }
    if let Some(xform) = &srgb_xform {
        icc::apply_srgb_transform(xform.as_ref(), &mut raw0);
    }
    let charge0 = first_charge.take().ok_or_else(limit)?;
    let frame0 = Arc::new(Pixels(raw0, charge0, Default::default()));

    let lazy_source = WebpLazySource {
        frames_iter: Some(frames_iter),
        srgb_xform,
        next_idx: 1,
        frame_bytes,
        page,
    };

    let (first_blob, anim) = AnimatedRaster::from_lazy(frame0, &delays_ms, num_plays, lazy_source);
    Ok(Some(Raster {
        width: canvas_w,
        height: canvas_h,
        blob: first_blob,
        orientation: 1,
        density: (1.0, 1.0),
        animation: Some(Arc::new(anim)),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = fourcc.to_vec();
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn u24(v: u32) -> [u8; 3] {
        [v as u8, (v >> 8) as u8, (v >> 16) as u8]
    }

    fn vp8l_frame(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba(rgba));
        img.write_to(&mut out, image::ImageFormat::WebP).unwrap();
        let file = out.into_inner();
        file[12..].to_vec()
    }

    fn anmf(w: u32, h: u32, delay_ms: u32, inner: &[u8]) -> Vec<u8> {
        let mut p = Vec::new();
        p.extend_from_slice(&u24(0));
        p.extend_from_slice(&u24(0));
        p.extend_from_slice(&u24(w - 1));
        p.extend_from_slice(&u24(h - 1));
        p.extend_from_slice(&u24(delay_ms));
        p.push(0);
        p.extend_from_slice(inner);
        chunk(b"ANMF", &p)
    }

    #[test]
    fn animated_webp_decodes_multiple_frames_with_delays() {
        let mut vp8x = vec![0x12, 0, 0, 0];
        vp8x.extend_from_slice(&u24(3));
        vp8x.extend_from_slice(&u24(3));
        let mut body = Vec::new();
        body.extend_from_slice(&chunk(b"VP8X", &vp8x));
        body.extend_from_slice(&chunk(b"ANIM", &[0, 0, 0, 0, 0, 0]));
        body.extend_from_slice(&anmf(4, 4, 100, &vp8l_frame(4, 4, [255, 0, 0, 255])));
        body.extend_from_slice(&anmf(4, 4, 200, &vp8l_frame(4, 4, [0, 255, 0, 255])));

        let mut riff = b"RIFF".to_vec();
        riff.extend_from_slice(&(4 + body.len() as u32).to_le_bytes());
        riff.extend_from_slice(b"WEBP");
        riff.extend_from_slice(&body);

        let page = PageRasters::default();
        let raster = page.decode(&riff).expect("animated webp should decode");
        let anim = raster.animation.expect("should have animation frames");
        assert_eq!(anim.frames.len(), 2);
        assert_eq!(anim.frames[0].delay_ms, 100);
        assert_eq!(anim.frames[1].delay_ms, 200);
        assert_eq!(anim.num_plays, 0);
        assert_eq!(anim.total_duration_ms, 300);
        assert!(anim.frame_at(50.0).data()[0] > 200);
        assert!(anim.frame_at(150.0).data()[1] > 200);
    }
}
