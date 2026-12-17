//! GIF first-frame scratch estimation and lazy animated GIF frame decoding.

use std::io::Cursor;
use std::sync::{Arc, OnceLock};

use image::{AnimationDecoder, ImageError, ImageResult};

use crate::apng::LazyFrameSource;
use crate::{AnimatedRaster, PageRasters, Pixels, Raster, Reservation, limit, rgba_bytes};

/// Maximum number of frames we decode for a single animated GIF so hostile files cannot
/// exhaust the page raster budget.
const MAX_GIF_FRAMES: usize = 256;

/// Fast single-pass GIF block walk: extracts `(num_plays, frame_delays_ms)` without decompressing
/// any LZW image data (skips sub-blocks in O(1) per sub-block).
fn scan_gif_metadata(bytes: &[u8]) -> Option<(u32, Vec<u32>)> {
    if !bytes.starts_with(b"GIF87a") && !bytes.starts_with(b"GIF89a") {
        return None;
    }
    let flags = *bytes.get(10)?;
    let mut at = 13usize;
    if flags & 0x80 != 0 {
        at += 3 << ((flags & 7) + 1);
    }
    let mut num_plays = 1u32;
    let mut delays = Vec::new();
    let mut pending_delay_ms = 0u32;

    while let Some(&b) = bytes.get(at) {
        match b {
            0x21 => {
                let label = *bytes.get(at + 1)?;
                at += 2;
                if label == 0xf9 {
                    // Graphic Control Extension: block size (4), flags, delay_lo, delay_hi, transp, 0x00.
                    if bytes.get(at) == Some(&4) {
                        if let Some(cs) = u16_at(bytes, at + 2) {
                            pending_delay_ms = u32::from(cs) * 10;
                        }
                    }
                } else if label == 0xff {
                    // Application Extension: check NETSCAPE2.0 / ANIMEXTS1.0 loop count.
                    if bytes.get(at) == Some(&11) {
                        let app = bytes.get(at + 1..at + 12);
                        if matches!(app, Some(b"NETSCAPE2.0" | b"ANIMEXTS1.0")) {
                            let sub = at + 12;
                            if bytes.get(sub..sub + 2) == Some(&[3, 1]) {
                                if let Some(count) = u16_at(bytes, sub + 2) {
                                    num_plays = if count == 0 { 0 } else { u32::from(count).saturating_add(1) };
                                }
                            }
                        }
                    }
                }
                // Skip extension data sub-blocks.
                loop {
                    let Some(&len) = bytes.get(at) else {
                        return Some((num_plays, delays));
                    };
                    at += 1 + usize::from(len);
                    if len == 0 {
                        break;
                    }
                }
            }
            0x2c => {
                delays.push(pending_delay_ms);
                pending_delay_ms = 0;
                if delays.len() >= MAX_GIF_FRAMES {
                    break;
                }
                let Some(&lflags) = bytes.get(at + 9) else { break };
                at += 10;
                if lflags & 0x80 != 0 {
                    at += 3 << ((lflags & 7) + 1);
                }
                // LZW minimum code size + sub-blocks.
                at += 1;
                loop {
                    let Some(&len) = bytes.get(at) else {
                        return Some((num_plays, delays));
                    };
                    at += 1 + usize::from(len);
                    if len == 0 {
                        break;
                    }
                }
            }
            0x3b => break,
            _ => break,
        }
    }
    Some((num_plays, delays))
}

struct GifLazySource {
    bytes: Arc<[u8]>,
    frames_iter: Option<image::Frames<'static>>,
    next_idx: usize,
    frame_bytes: usize,
    page: PageRasters,
}

// SAFETY: `GifDecoder<Cursor<Arc<[u8]>>>` contains only pure-Rust owned state (no `Rc` or TLS)
// and `GifLazySource` is exclusively accessed behind `LazyDriver`'s `Mutex`.
unsafe impl Send for GifLazySource {}

impl LazyFrameSource for GifLazySource {
    fn decode_up_to(&mut self, target_index: usize, slots: &[Arc<OnceLock<Arc<Pixels>>>]) {
        while self.next_idx <= target_index && self.next_idx < slots.len() {
            let Some(iter) = self.frames_iter.as_mut() else {
                break;
            };
            match iter.next() {
                Some(Ok(frame)) => {
                    let raw = frame.into_buffer().into_raw();
                    if raw.len() != self.frame_bytes {
                        self.frames_iter = None;
                        break;
                    }
                    let Ok(charge) = self.page.reserve(raw.capacity()) else {
                        self.frames_iter = None;
                        break;
                    };
                    let _ = slots[self.next_idx].set(Arc::new(Pixels(raw, charge, Default::default())));
                    self.next_idx += 1;
                }
                Some(Err(_)) => {
                    // Lenient LZW fallback via macOS ImageIO (e.g. WPT `gif/reset-no-gce-1.html`).
                    self.frames_iter = None;
                    if let Some((_, _, raw_frames)) =
                        crate::jxl::decode_animated_gif_imageio(&self.bytes, slots.len())
                    {
                        for (i, (raw, _)) in raw_frames.into_iter().enumerate().skip(self.next_idx) {
                            if i >= slots.len() || raw.len() != self.frame_bytes {
                                break;
                            }
                            let Ok(charge) = self.page.reserve(raw.capacity()) else {
                                break;
                            };
                            let _ = slots[i].set(Arc::new(Pixels(raw, charge, Default::default())));
                        }
                    }
                    self.next_idx = slots.len();
                    break;
                }
                None => {
                    self.frames_iter = None;
                    self.next_idx = slots.len();
                    break;
                }
            }
        }
    }
}

/// Decodes an animated GIF (2+ frames) into a `Raster` whose `blob` is frame 0 and `animation`
/// lazily decodes frames `1..N` on demand. Returns `Ok(None)` for single-frame GIFs so they fall
/// through to the standard still-image path.
pub(crate) fn decode_animated_gif(
    bytes: &[u8],
    first_charge: &mut Option<Reservation>,
) -> ImageResult<Option<Raster>> {
    let Some((num_plays, delays_ms)) = scan_gif_metadata(bytes) else {
        return Ok(None);
    };
    if delays_ms.len() < 2 {
        return Ok(None);
    }

    let owned: Arc<[u8]> = Arc::from(bytes);
    let decoder = image::codecs::gif::GifDecoder::new(Cursor::new(owned.clone()))?;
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

    let raw0 = first.into_buffer().into_raw();
    if raw0.len() != frame_bytes {
        return Err(ImageError::Decoding(image::error::DecodingError::new(
            image::ImageFormat::Gif.into(),
            "GIF frame dimensions mismatch",
        )));
    }
    let charge0 = first_charge.take().ok_or_else(limit)?;
    let frame0 = Arc::new(Pixels(raw0, charge0, Default::default()));

    let lazy_source = GifLazySource {
        bytes: owned,
        frames_iter: Some(frames_iter),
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

/// Scratch bytes for the first frame besides the screen-sized RGBA output; 0 for a file whose
/// headers do not parse (the decoder fails on it before allocating frame memory).
pub(crate) fn scratch(bytes: &[u8]) -> usize {
    first_frame(bytes).map_or(0, |(screen_w, screen_h, left, top, w, h)| {
        let pixels = usize::from(w) * usize::from(h);
        let direct = left == 0 && w == screen_w && u32::from(top) + u32::from(h) <= u32::from(screen_h);
        pixels + if direct { 0 } else { pixels * 4 }
    })
}

/// Fast check: returns `true` if `bytes` is a GIF containing more than one image descriptor.
pub(crate) fn is_animated(bytes: &[u8]) -> bool {
    if !bytes.starts_with(b"GIF87a") && !bytes.starts_with(b"GIF89a") {
        return false;
    }
    let Some(&flags) = bytes.get(10) else { return false };
    let mut at = 13usize;
    if flags & 0x80 != 0 {
        at += 3 << ((flags & 7) + 1);
    }
    let mut frames = 0usize;
    while let Some(&b) = bytes.get(at) {
        match b {
            0x21 => {
                // Extension block: introducer + label + sub-blocks.
                at += 2;
                loop {
                    let Some(&len) = bytes.get(at) else { return frames > 1 };
                    at += 1 + usize::from(len);
                    if len == 0 {
                        break;
                    }
                }
            }
            0x2c => {
                frames += 1;
                if frames > 1 {
                    return true;
                }
                let Some(&lflags) = bytes.get(at + 9) else { return false };
                at += 10;
                if lflags & 0x80 != 0 {
                    at += 3 << ((lflags & 7) + 1);
                }
                // LZW minimum code size + sub-blocks.
                at += 1;
                loop {
                    let Some(&len) = bytes.get(at) else { return false };
                    at += 1 + usize::from(len);
                    if len == 0 {
                        break;
                    }
                }
            }
            0x3b => break,
            _ => break,
        }
    }
    frames > 1
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

/// The logical screen's size and the first image descriptor's position and size.
fn first_frame(bytes: &[u8]) -> Option<(u16, u16, u16, u16, u16, u16)> {
    if !bytes.starts_with(b"GIF87a") && !bytes.starts_with(b"GIF89a") {
        return None;
    }
    let (screen_w, screen_h) = (u16_at(bytes, 6)?, u16_at(bytes, 8)?);
    let flags = *bytes.get(10)?;
    let mut at = 13;
    if flags & 0x80 != 0 {
        at += 3 << ((flags & 7) + 1);
    }
    loop {
        match *bytes.get(at)? {
            // Extension: label, then data sub-blocks up to an empty one.
            0x21 => {
                at += 2;
                loop {
                    let len = usize::from(*bytes.get(at)?);
                    at += 1 + len;
                    if len == 0 {
                        break;
                    }
                }
            }
            0x2c => {
                return Some((
                    screen_w,
                    screen_h,
                    u16_at(bytes, at + 1)?,
                    u16_at(bytes, at + 3)?,
                    u16_at(bytes, at + 5)?,
                    u16_at(bytes, at + 7)?,
                ));
            }
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_no_gce_gif_frame_2_is_opaque_green() {
        let bytes: &[u8] = &[
            0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x02, 0x00, 0x02, 0x00, 0xf1, 0x00, 0x00, 0x00, 0x00, 0x00,
            0xff, 0x00, 0x00, 0x00, 0xff, 0x00, 0x00, 0x00, 0xff, 0x21, 0xf9, 0x04, 0x09, 0x14, 0x00, 0x00,
            0x00, 0x2c, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x02, 0x00, 0x00, 0x02, 0x03, 0x8c, 0xa3, 0x00,
            0x00, 0x21, 0xf9, 0x04, 0x09, 0x14, 0x00, 0x02, 0x00, 0x2c, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00,
            0x02, 0x00, 0x00, 0x02, 0x03, 0x94, 0xa5, 0x00, 0x00, 0x2c, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00,
            0x02, 0x00, 0x00, 0x02, 0x03, 0x94, 0xa5, 0x00, 0x00, 0x3b,
        ];
        let page = PageRasters::default();
        let raster = page.decode(bytes).unwrap();
        let anim = raster.animation.as_ref().expect("animated");
        assert_eq!(anim.frames.len(), 3);
        assert_eq!(anim.num_plays, 1);
        assert_eq!(&anim.frames[0].blob.data()[..4], &[255, 0, 0, 255]);
        assert_eq!(&anim.frames[1].blob.data()[..4], &[0, 0, 0, 0]);
        assert_eq!(&anim.frames[2].blob.data()[..4], &[0, 255, 0, 255]);
        assert_eq!(&anim.frame_at(1000.0).data()[..4], &[0, 255, 0, 255]);
    }
}
