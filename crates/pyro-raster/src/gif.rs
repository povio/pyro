//! GIF header inspection and animated GIF decoding.

use crate::{AnimatedFrame, AnimatedRaster, PageRasters, Pixels, Raster, Reservation, limit, rgba_bytes};
use image::{AnimationDecoder, ImageResult};
use linebender_resource_handle::Blob;
use std::{io::Cursor, sync::Arc};

/// Maximum number of frames we pre-composite for a single animated GIF.
const MAX_GIF_FRAMES: usize = 512;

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

/// Decodes an animated GIF into a `Raster` whose `blob` is frame 0 and `animation` holds all
/// composited frames. Returns `Ok(None)` if the GIF has <= 1 frame.
pub(crate) fn decode_gif(
    bytes: &[u8],
    charge: &mut Option<Reservation>,
) -> ImageResult<Option<Raster>> {
    let decoder = image::codecs::gif::GifDecoder::new(Cursor::new(bytes))?;
    let mut frames_iter = decoder.into_frames();
    let mut decoded_frames = Vec::new();
    let mut canvas_w = 0u32;
    let mut canvas_h = 0u32;

    while let Some(frame_res) = frames_iter.next() {
        let frame = match frame_res {
            Ok(f) => f,
            Err(_) if !decoded_frames.is_empty() => break,
            Err(e) => return Err(e),
        };
        let (num, den) = frame.delay().numer_denom_ms();
        let raw_ms = if den == 0 { 0.0 } else { f64::from(num) / f64::from(den) };
        // Browsers clamp 0ms / <=10ms GIF delays to 100ms, while preserving 20ms+ delays.
        let delay_ms = if raw_ms <= 10.0 { 100.0 } else { raw_ms };
        let buf = frame.into_buffer();
        if decoded_frames.is_empty() {
            canvas_w = buf.width();
            canvas_h = buf.height();
            rgba_bytes(canvas_w.into(), canvas_h.into())?;
        }
        decoded_frames.push((buf.into_raw(), delay_ms));
        if decoded_frames.len() >= MAX_GIF_FRAMES {
            break;
        }
    }

    if decoded_frames.len() <= 1 || canvas_w == 0 || canvas_h == 0 {
        return Ok(None);
    }

    let mut first_charge = charge.take();
    let page = PageRasters {
        used: first_charge.as_ref().ok_or_else(limit)?.0.clone(),
        ..Default::default()
    };
    let mut frames = Vec::with_capacity(decoded_frames.len());
    let mut total_duration_ms = 0u64;

    for (raw, delay_ms) in decoded_frames {
        let frame_charge = match first_charge.take() {
            Some(c) => c,
            None => page.reserve(raw.capacity()).map_err(|_| limit())?,
        };
        let pixels = Arc::new(Pixels(raw, frame_charge, Default::default()));
        let blob = Blob::new(pixels);
        let delay_u32 = delay_ms.round().clamp(1.0, f64::from(u32::MAX)) as u32;
        total_duration_ms = total_duration_ms.saturating_add(u64::from(delay_u32));
        frames.push(AnimatedFrame { blob, delay_ms: delay_u32 });
    }

    let first_blob = frames[0].blob.clone();
    let animation = Some(Arc::new(AnimatedRaster {
        frames,
        num_plays: 0,
        total_duration_ms,
    }));

    Ok(Some(Raster {
        width: canvas_w,
        height: canvas_h,
        blob: first_blob,
        orientation: 1,
        animation,
        density: (1.0, 1.0),
    }))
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
