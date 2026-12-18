//! Animated PNG (APNG, PNG Third Edition) frame decoding, compositing, lazy frame
//! materialization, and playback timing.

use std::io::Cursor;
use std::sync::{Arc, Mutex, OnceLock};

use image::{ImageError, ImageResult};
use linebender_resource_handle::Blob;

use crate::{PageRasters, Pixels, Raster, Reservation, icc, limit, rgba_bytes};

/// A single composited full-canvas frame of an animated raster image.
#[derive(Clone, Debug)]
pub struct AnimatedFrame {
    pub blob: Blob<u8>,
    pub delay_ms: u32,
}

/// Decoded animation frames and playback metadata for an animated raster image.
#[derive(Clone, Debug)]
pub struct AnimatedRaster {
    pub frames: Vec<AnimatedFrame>,
    /// Number of times to loop the animation; `0` means infinite looping.
    pub num_plays: u32,
    pub total_duration_ms: u64,
    /// Precomputed cumulative end timestamps (ms) per frame for O(log N) `frame_at` lookup.
    cumulative_ends: Vec<u64>,
}

impl PartialEq for AnimatedRaster {
    fn eq(&self, other: &Self) -> bool {
        self.num_plays == other.num_plays
            && self.total_duration_ms == other.total_duration_ms
            && self.frames.len() == other.frames.len()
            && self.frames.iter().zip(&other.frames).all(|(a, b)| {
                a.delay_ms == b.delay_ms && a.blob.id() == b.blob.id()
            })
    }
}

/// Format-specific incremental/lazy frame decoder backing an [`AnimatedRaster`].
pub(crate) trait LazyFrameSource: Send + 'static {
    /// Materializes frames up through `target_index` (inclusive), populating `slots[i]`.
    fn decode_up_to(&mut self, target_index: usize, slots: &[Arc<OnceLock<Arc<Pixels>>>]);
}

struct LazyDriver {
    fallback: Arc<Pixels>,
    slots: Arc<[Arc<OnceLock<Arc<Pixels>>>]>,
    source: Mutex<Option<Box<dyn LazyFrameSource>>>,
}

impl LazyDriver {
    fn materialize<'a>(&self, index: usize, slot: &'a OnceLock<Arc<Pixels>>) -> &'a Arc<Pixels> {
        if let Some(px) = slot.get() {
            return px;
        }
        let mut guard = self.source.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(px) = slot.get() {
            return px;
        }
        if let Some(src) = guard.as_mut() {
            src.decode_up_to(index, &self.slots);
        }
        if self.slots.iter().all(|s| s.get().is_some()) {
            *guard = None;
        }
        drop(guard);
        slot.get_or_init(|| self.fallback.clone())
    }
}

struct LazyFrameBlob {
    index: usize,
    slot: Arc<OnceLock<Arc<Pixels>>>,
    driver: Arc<LazyDriver>,
}

impl AsRef<[u8]> for LazyFrameBlob {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        if let Some(px) = self.slot.get() {
            return px.as_ref().as_ref();
        }
        self.driver.materialize(self.index, &self.slot).as_ref().as_ref()
    }
}

impl AnimatedRaster {
    /// Builds an `AnimatedRaster`, precomputing cumulative frame end times for binary search.
    pub fn new(frames: Vec<AnimatedFrame>, num_plays: u32, total_duration_ms: u64) -> Self {
        let mut cumulative_ends = Vec::with_capacity(frames.len());
        let mut acc = 0u64;
        for f in &frames {
            acc = acc.saturating_add(u64::from(f.delay_ms));
            cumulative_ends.push(acc);
        }
        Self { frames, num_plays, total_duration_ms, cumulative_ends }
    }

    /// Builds an [`AnimatedRaster`] where frame 0 is already decoded (`frame0`) and frames
    /// `1..delays_ms.len()` are decoded on demand by `source` the first time their `Blob::data()`
    /// is read.
    pub(crate) fn from_lazy(
        frame0: Arc<Pixels>,
        delays_ms: &[u32],
        num_plays: u32,
        source: impl LazyFrameSource,
    ) -> (Blob<u8>, Self) {
        debug_assert!(!delays_ms.is_empty());
        let n = delays_ms.len();
        let mut slots_vec: Vec<Arc<OnceLock<Arc<Pixels>>>> = Vec::with_capacity(n);
        let slot0 = Arc::new(OnceLock::new());
        let _ = slot0.set(frame0.clone());
        slots_vec.push(slot0);
        for _ in 1..n {
            slots_vec.push(Arc::new(OnceLock::new()));
        }
        let slots: Arc<[Arc<OnceLock<Arc<Pixels>>>]> = slots_vec.into();
        let driver = Arc::new(LazyDriver {
            fallback: frame0.clone(),
            slots: slots.clone(),
            source: Mutex::new(Some(Box::new(source))),
        });

        let first_blob = Blob::new(frame0);
        let mut frames = Vec::with_capacity(n);
        let mut cumulative_ends = Vec::with_capacity(n);
        let mut total_duration_ms = 0u64;

        for (i, &delay_ms) in delays_ms.iter().enumerate() {
            total_duration_ms = total_duration_ms.saturating_add(u64::from(delay_ms));
            cumulative_ends.push(total_duration_ms);
            let blob = if i == 0 {
                first_blob.clone()
            } else {
                Blob::new(Arc::new(LazyFrameBlob {
                    index: i,
                    slot: slots[i].clone(),
                    driver: driver.clone(),
                }))
            };
            frames.push(AnimatedFrame { blob, delay_ms });
        }

        (first_blob, Self { frames, num_plays, total_duration_ms, cumulative_ends })
    }

    /// Returns the composited frame blob to display at `elapsed_ms` since animation start.
    pub fn frame_at(&self, elapsed_ms: f64) -> &Blob<u8> {
        debug_assert!(!self.frames.is_empty());
        if self.frames.len() <= 1 || !elapsed_ms.is_finite() || elapsed_ms <= 0.0 {
            return &self.frames[0].blob;
        }
        let total = self.total_duration_ms as f64;
        if self.num_plays > 0 {
            if total <= 0.0 || elapsed_ms >= total * f64::from(self.num_plays) {
                return &self.frames.last().unwrap().blob;
            }
        }
        if total <= 0.0 {
            return &self.frames.last().unwrap().blob;
        }
        let pos = elapsed_ms % total;
        if self.cumulative_ends.len() == self.frames.len() {
            // Find the first frame whose cumulative end is strictly greater than `pos`
            // (matching `pos < delay` sequentially). Since delays are integer ms,
            // `pos < end_u64` iff `(pos.floor() as u64) < end_u64`.
            let pos_floor = pos.floor() as u64;
            let idx = self.cumulative_ends.partition_point(|&end| end <= pos_floor);
            return &self.frames[idx.min(self.frames.len() - 1)].blob;
        }
        let mut rem = pos;
        for frame in &self.frames {
            let delay = f64::from(frame.delay_ms);
            if rem < delay {
                return &frame.blob;
            }
            rem -= delay;
        }
        &self.frames.last().unwrap().blob
    }
}

/// Quick header check: returns `true` when `bytes` is a PNG containing a valid `acTL` chunk
/// before the first `IDAT` chunk with at least 1 animation frame.
pub(crate) fn is_apng(bytes: &[u8]) -> bool {
    let Some(mut rest) = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n") else {
        return false;
    };
    while rest.len() >= 12 {
        let length = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
        let kind = &rest[4..8];
        if kind == b"IDAT" {
            return false;
        }
        let Some(chunk_end) = 12usize.checked_add(length) else {
            return false;
        };
        if chunk_end > rest.len() {
            return false;
        }
        if kind == b"acTL" && length == 8 {
            let num_frames = u32::from_be_bytes([rest[8], rest[9], rest[10], rest[11]]);
            return num_frames >= 1;
        }
        rest = &rest[chunk_end..];
    }
    false
}

/// Fast APNG chunk header scan: extracts `(num_frames, num_plays, delays_ms)` from `acTL` + `fcTL`
/// chunks without decompressing any `IDAT`/`fdAT` payloads.
fn scan_apng_metadata(bytes: &[u8]) -> Option<(u32, u32, Vec<u32>)> {
    let mut rest = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
    let mut num_frames = 0u32;
    let mut num_plays = 0u32;
    let mut delays = Vec::new();
    while rest.len() >= 12 {
        let length = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
        let kind = &rest[4..8];
        let chunk_end = 12usize.checked_add(length)?;
        if chunk_end > rest.len() {
            break;
        }
        let data = &rest[8..8 + length];
        if kind == b"acTL" && length == 8 {
            num_frames = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
            num_plays = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
            if num_frames == 0 || num_frames > MAX_APNG_FRAMES {
                return None;
            }
            delays.reserve(num_frames as usize);
        } else if kind == b"fcTL" && length == 26 {
            let delay_num = u16::from_be_bytes([data[20], data[21]]);
            let delay_den = u16::from_be_bytes([data[22], data[23]]);
            let den = if delay_den == 0 { 100u64 } else { u64::from(delay_den) };
            let delay_ms = if delay_num == 0 {
                0u32
            } else {
                ((u64::from(delay_num) * 1000 + den / 2) / den).min(u64::from(u32::MAX)) as u32
            };
            delays.push(delay_ms);
            if delays.len() >= MAX_APNG_FRAMES as usize {
                break;
            }
        } else if kind == b"IEND" {
            break;
        }
        rest = &rest[chunk_end..];
    }
    if num_frames == 0 || delays.is_empty() {
        return None;
    }
    delays.truncate(num_frames as usize);
    Some((num_frames, num_plays, delays))
}

/// Maximum number of frames we pre-composite for a single APNG so hostile files cannot exhaust
/// the page raster budget.
const MAX_APNG_FRAMES: u32 = 256;

fn decode_error(msg: impl Into<String>) -> ImageError {
    ImageError::Decoding(image::error::DecodingError::new(
        image::ImageFormat::Png.into(),
        msg.into(),
    ))
}

struct ApngLazySource {
    reader: png::Reader<Cursor<Arc<[u8]>>>,
    canvas: Vec<u8>,
    srgb_canvas: Option<Vec<u8>>,
    srgb_xform: Option<icc::Rgba8Transform>,
    raw_buf: Vec<u8>,
    saved_prev_buf: Vec<u8>,
    saved_prev_srgb_buf: Vec<u8>,
    canvas_w: u32,
    canvas_h: u32,
    next_frame_idx: usize,
    total_frames: usize,
    page: PageRasters,
}

impl ApngLazySource {
    fn decode_next_frame(&mut self) -> Option<Arc<Pixels>> {
        if self.next_frame_idx >= self.total_frames {
            return None;
        }
        let frame_idx = self.next_frame_idx;
        if let Some(needed) = self.reader.output_buffer_size() {
            if self.raw_buf.len() < needed {
                self.raw_buf.resize(needed, 0);
            }
        }
        let output_info = self.reader.next_frame(&mut self.raw_buf).ok()?;
        let fc = *self.reader.info().frame_control()?;
        let fw = output_info.width;
        let fh = output_info.height;
        let fx = fc.x_offset;
        let fy = fc.y_offset;
        if fx.saturating_add(fw) > self.canvas_w || fy.saturating_add(fh) > self.canvas_h {
            return None;
        }

        let is_last_frame = frame_idx + 1 == self.total_frames;
        let has_saved_prev = !is_last_frame && fc.dispose_op == png::DisposeOp::Previous && frame_idx > 0;
        if has_saved_prev {
            extract_region_into(&self.canvas, self.canvas_w, fx, fy, fw, fh, &mut self.saved_prev_buf);
            if let Some(sc) = self.srgb_canvas.as_deref() {
                extract_region_into(sc, self.canvas_w, fx, fy, fw, fh, &mut self.saved_prev_srgb_buf);
            }
        }

        let src = &self.raw_buf[..output_info.buffer_size()];
        blend_subframe(
            &mut self.canvas,
            self.canvas_w,
            src,
            output_info.color_type,
            fx,
            fy,
            fw,
            fh,
            fc.blend_op,
        )
        .ok()?;

        let frame_pixels = if let (Some(xform), Some(srgb_canvas)) =
            (self.srgb_xform.as_ref(), self.srgb_canvas.as_mut())
        {
            // Only copy and ICC-convert the dirty subframe rectangle `(fx, fy, fw, fh)`!
            update_srgb_dirty_rect(&self.canvas, srgb_canvas, self.canvas_w, fx, fy, fw, fh, xform);
            if is_last_frame {
                std::mem::take(srgb_canvas)
            } else {
                srgb_canvas.clone()
            }
        } else if is_last_frame {
            std::mem::take(&mut self.canvas)
        } else {
            self.canvas.clone()
        };

        // Apply disposal operation to the canvas(es) for the NEXT frame.
        if !is_last_frame {
            match fc.dispose_op {
                png::DisposeOp::None => {}
                png::DisposeOp::Background => {
                    clear_region(&mut self.canvas, self.canvas_w, fx, fy, fw, fh);
                    if let Some(srgb_canvas) = self.srgb_canvas.as_mut() {
                        clear_region(srgb_canvas, self.canvas_w, fx, fy, fw, fh);
                    }
                }
                png::DisposeOp::Previous => {
                    if has_saved_prev {
                        restore_region(&mut self.canvas, self.canvas_w, fx, fy, fw, fh, &self.saved_prev_buf);
                        if let Some(srgb_canvas) = self.srgb_canvas.as_mut() {
                            restore_region(srgb_canvas, self.canvas_w, fx, fy, fw, fh, &self.saved_prev_srgb_buf);
                        }
                    } else {
                        clear_region(&mut self.canvas, self.canvas_w, fx, fy, fw, fh);
                        if let Some(srgb_canvas) = self.srgb_canvas.as_mut() {
                            clear_region(srgb_canvas, self.canvas_w, fx, fy, fw, fh);
                        }
                    }
                }
            }
        }

        self.next_frame_idx += 1;
        let charge = self.page.reserve(frame_pixels.capacity()).ok()?;
        Some(Arc::new(Pixels(frame_pixels, charge, Default::default())))
    }
}

impl LazyFrameSource for ApngLazySource {
    fn decode_up_to(&mut self, target_index: usize, slots: &[Arc<OnceLock<Arc<Pixels>>>]) {
        while self.next_frame_idx <= target_index && self.next_frame_idx < slots.len() {
            let idx = self.next_frame_idx;
            match self.decode_next_frame() {
                Some(px) => {
                    let _ = slots[idx].set(px);
                }
                None => break,
            }
        }
    }
}

/// Decodes an APNG into a `Raster` whose `blob` is frame 0 and `animation` lazily decodes
/// frames `1..N` on demand with dirty-rect ICC conversion. Returns `Ok(None)` if the PNG is
/// not actually animated (e.g. missing `acTL`).
pub(crate) fn decode_apng(
    bytes: &[u8],
    first_charge: &mut Option<Reservation>,
) -> ImageResult<Option<Raster>> {
    let owned: Arc<[u8]> = Arc::from(bytes);
    let mut decoder = png::Decoder::new(Cursor::new(owned));
    decoder.set_ignore_text_chunk(true);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|e| decode_error(e.to_string()))?;

    let (canvas_w, canvas_h, num_frames, num_plays, idat_is_frame, icc_profile) = {
        let info = reader.info();
        let Some(ac) = info.animation_control() else {
            return Ok(None);
        };
        if ac.num_frames == 0 || ac.num_frames > MAX_APNG_FRAMES {
            return Ok(None);
        }
        (
            info.width,
            info.height,
            ac.num_frames,
            ac.num_plays,
            info.frame_control().is_some(),
            info.icc_profile.as_deref().map(|b| b.to_vec()),
        )
    };

    let frame_bytes = rgba_bytes(u64::from(canvas_w), u64::from(canvas_h))?;
    let charge_ref = first_charge.as_ref().ok_or_else(limit)?;
    if frame_bytes != charge_ref.1 {
        return Err(limit());
    }

    let srgb_xform = icc::png_cicp_space(bytes)
        .and_then(icc::cicp_transform_to_srgb)
        .or_else(|| icc_profile.as_deref().and_then(icc::transform_to_srgb));
    let page = PageRasters { used: charge_ref.0.clone(), ..Default::default() };

    let buf_size = reader.output_buffer_size().ok_or_else(limit)?;
    let mut raw_buf = vec![0u8; buf_size];

    // If IDAT is not part of the animation, skip the default image so the next call decodes
    // the first animated frame (fcTL + fdAT).
    if !idat_is_frame {
        reader.next_frame(&mut raw_buf).map_err(|e| decode_error(e.to_string()))?;
    }

    // Decode frame 0 eagerly.
    if let Some(needed) = reader.output_buffer_size() {
        if raw_buf.len() < needed {
            raw_buf.resize(needed, 0);
        }
    }
    let output_info = reader.next_frame(&mut raw_buf).map_err(|e| decode_error(e.to_string()))?;
    let fc0 = match reader.info().frame_control() {
        Some(fc) => *fc,
        None => return Err(decode_error("missing fcTL for APNG frame")),
    };
    let (fw, fh, fx, fy) = (output_info.width, output_info.height, fc0.x_offset, fc0.y_offset);
    if fx.saturating_add(fw) > canvas_w || fy.saturating_add(fh) > canvas_h {
        return Err(decode_error("APNG frame exceeds canvas bounds"));
    }

    let mut canvas = vec![0u8; frame_bytes];
    let src = &raw_buf[..output_info.buffer_size()];
    blend_subframe(&mut canvas, canvas_w, src, output_info.color_type, fx, fy, fw, fh, fc0.blend_op)?;

    if num_frames == 1 {
        if let Some(xform) = &srgb_xform {
            icc::apply_srgb_transform(xform, &mut canvas);
        }
        let charge0 = first_charge.take().ok_or_else(limit)?;
        let frame0 = Arc::new(Pixels(canvas, charge0, Default::default()));
        return Ok(Some(Raster {
            width: canvas_w,
            height: canvas_h,
            blob: Blob::new(frame0),
            orientation: 1,
            animation: None,
            density: (1.0, 1.0),
        }));
    }

    let (frame0_pixels, mut srgb_canvas) = if let Some(xform) = &srgb_xform {
        let mut sc = vec![0u8; frame_bytes];
        icc::apply_srgb_transform_copy(xform, &canvas, &mut sc);
        let snap = sc.clone();
        (snap, Some(sc))
    } else {
        (canvas.clone(), None)
    };

    let charge0 = first_charge.take().ok_or_else(limit)?;
    let frame0 = Arc::new(Pixels(frame0_pixels, charge0, Default::default()));

    // Apply frame 0 disposal to `canvas` (and `srgb_canvas`) before handing off to lazy decoder.
    match fc0.dispose_op {
        png::DisposeOp::None => {}
        png::DisposeOp::Background | png::DisposeOp::Previous => {
            clear_region(&mut canvas, canvas_w, fx, fy, fw, fh);
            if let Some(sc) = srgb_canvas.as_mut() {
                clear_region(sc, canvas_w, fx, fy, fw, fh);
            }
        }
    }

    let delays_ms = scan_apng_metadata(bytes)
        .map(|(_, _, d)| d)
        .filter(|d| d.len() >= 2)
        .unwrap_or_else(|| {
            let den = if fc0.delay_den == 0 { 100u64 } else { u64::from(fc0.delay_den) };
            let d0 = if fc0.delay_num == 0 {
                0u32
            } else {
                ((u64::from(fc0.delay_num) * 1000 + den / 2) / den).min(u64::from(u32::MAX)) as u32
            };
            vec![d0; num_frames as usize]
        });

    let total_frames = delays_ms.len();
    let lazy_source = ApngLazySource {
        reader,
        canvas,
        srgb_canvas,
        srgb_xform,
        raw_buf,
        saved_prev_buf: Vec::new(),
        saved_prev_srgb_buf: Vec::new(),
        canvas_w,
        canvas_h,
        next_frame_idx: 1,
        total_frames,
        page,
    };

    let (first_blob, anim) = AnimatedRaster::from_lazy(frame0, &delays_ms, num_plays, lazy_source);
    Ok(Some(Raster {
        width: canvas_w,
        height: canvas_h,
        blob: first_blob,
        orientation: 1,
        animation: Some(Arc::new(anim)),
        density: (1.0, 1.0),
    }))
}

fn update_srgb_dirty_rect(
    src_canvas: &[u8],
    srgb_canvas: &mut [u8],
    canvas_w: u32,
    fx: u32,
    fy: u32,
    fw: u32,
    fh: u32,
    xform: &icc::Rgba8Transform,
) {
    let row_bytes = (fw as usize) * 4;
    if row_bytes == 0 || fh == 0 {
        return;
    }
    if fx == 0 && fw == canvas_w {
        let start = (fy as usize) * (canvas_w as usize) * 4;
        let len = (fh as usize) * row_bytes;
        icc::apply_srgb_transform_copy(xform, &src_canvas[start..start + len], &mut srgb_canvas[start..start + len]);
        return;
    }
    for y in 0..fh {
        let off = (((fy + y) as usize) * (canvas_w as usize) + (fx as usize)) * 4;
        icc::apply_srgb_transform_copy(
            xform,
            &src_canvas[off..off + row_bytes],
            &mut srgb_canvas[off..off + row_bytes],
        );
    }
}

fn extract_region_into(canvas: &[u8], canvas_w: u32, fx: u32, fy: u32, fw: u32, fh: u32, out: &mut Vec<u8>) {
    let row_bytes = (fw as usize) * 4;
    let total = row_bytes * (fh as usize);
    out.resize(total, 0);
    for y in 0..fh {
        let src_off = (((fy + y) as usize) * (canvas_w as usize) + (fx as usize)) * 4;
        let dst_off = (y as usize) * row_bytes;
        out[dst_off..dst_off + row_bytes].copy_from_slice(&canvas[src_off..src_off + row_bytes]);
    }
}

fn restore_region(canvas: &mut [u8], canvas_w: u32, fx: u32, fy: u32, fw: u32, fh: u32, saved: &[u8]) {
    let row_bytes = (fw as usize) * 4;
    for y in 0..fh {
        let dst_off = (((fy + y) as usize) * (canvas_w as usize) + (fx as usize)) * 4;
        let src_off = (y as usize) * row_bytes;
        canvas[dst_off..dst_off + row_bytes].copy_from_slice(&saved[src_off..src_off + row_bytes]);
    }
}

fn clear_region(canvas: &mut [u8], canvas_w: u32, fx: u32, fy: u32, fw: u32, fh: u32) {
    let row_bytes = (fw as usize) * 4;
    for y in 0..fh {
        let dst_off = (((fy + y) as usize) * (canvas_w as usize) + (fx as usize)) * 4;
        canvas[dst_off..dst_off + row_bytes].fill(0);
    }
}

/// Exact integer rounding division by 255: `(x + 128 + ((x + 128) >> 8)) >> 8` for `x <= 65535`.
#[inline(always)]
fn div255(x: u32) -> u8 {
    let t = x + 128;
    ((t + (t >> 8)) >> 8) as u8
}

#[inline(always)]
fn blend_over_pixel(dst: &mut [u8], sr: u8, sg: u8, sb: u8, sa: u8) {
    if sa == 0 {
        return;
    }
    let da = dst[3];
    if sa == 255 || da == 0 {
        dst[0] = sr;
        dst[1] = sg;
        dst[2] = sb;
        dst[3] = sa;
        return;
    }
    let sa_u = u32::from(sa);
    let inv_sa = 255 - sa_u;
    if da == 255 {
        // Fast integer Porter-Duff Over onto opaque destination: out_a = 255, no division needed.
        dst[0] = div255(u32::from(sr) * sa_u + u32::from(dst[0]) * inv_sa);
        dst[1] = div255(u32::from(sg) * sa_u + u32::from(dst[1]) * inv_sa);
        dst[2] = div255(u32::from(sb) * sa_u + u32::from(dst[2]) * inv_sa);
        return;
    }
    // General translucent-over-translucent Porter-Duff Over:
    // a_s = sa * 255, a_d = da * (255 - sa), out_a_255 = a_s + a_d in [1..=65025].
    // Multiply by 1.0f32 / (out_a_255 as f32) once instead of three u32 hardware divisions.
    let a_s = sa_u * 255;
    let a_d = u32::from(da) * inv_sa;
    let out_a_255 = a_s + a_d;
    let inv_out = 1.0f32 / (out_a_255 as f32);
    dst[0] = (((u32::from(sr) * a_s + u32::from(dst[0]) * a_d) as f32) * inv_out + 0.5) as u8;
    dst[1] = (((u32::from(sg) * a_s + u32::from(dst[1]) * a_d) as f32) * inv_out + 0.5) as u8;
    dst[2] = (((u32::from(sb) * a_s + u32::from(dst[2]) * a_d) as f32) * inv_out + 0.5) as u8;
    dst[3] = div255(out_a_255);
}

#[inline]
fn blend_over_rgba_row(s_row: &[u8], d_row: &mut [u8]) {
    let pixels = s_row.len() / 4;
    let mut i = 0usize;
    #[cfg(target_arch = "aarch64")]
    unsafe {
        use std::arch::aarch64::*;
        let sp = s_row.as_ptr();
        let dp = d_row.as_mut_ptr();
        let v255 = vdup_n_u8(255);
        let v128 = vdupq_n_u16(128);
        while i + 8 <= pixels {
            let s = vld4_u8(sp.add(i * 4));
            let sa = s.3;
            // Fast skip: all 8 source pixels fully transparent.
            if vmaxv_u8(sa) == 0 {
                i += 8;
                continue;
            }
            // Fast copy: all 8 source pixels fully opaque.
            if vminv_u8(sa) == 255 {
                vst4_u8(dp.add(i * 4), s);
                i += 8;
                continue;
            }
            let d = vld4_u8(dp.add(i * 4));
            // Fast copy: all 8 dest pixels fully transparent.
            if vmaxv_u8(d.3) == 0 {
                // Only write pixels where sa > 0; for sa == 0 dest is already transparent (0).
                let nz = vtst_u8(sa, sa);
                let out = uint8x8x4_t(
                    vbsl_u8(nz, s.0, d.0),
                    vbsl_u8(nz, s.1, d.1),
                    vbsl_u8(nz, s.2, d.2),
                    vbsl_u8(nz, sa, d.3),
                );
                vst4_u8(dp.add(i * 4), out);
                i += 8;
                continue;
            }
            // Fast NEON Porter-Duff Over onto opaque destination (`da == 255` across all 8 pixels):
            // exact `div255(sr * sa + dr * (255 - sa))` in 16-bit integer NEON, zero division.
            if vminv_u8(d.3) == 255 {
                let inv_sa = vsub_u8(v255, sa);
                #[inline(always)]
                unsafe fn blend_ch(sc: uint8x8_t, dc: uint8x8_t, sa: uint8x8_t, inv_sa: uint8x8_t, v128: uint16x8_t) -> uint8x8_t {
                    unsafe {
                        let prod = vmlal_u8(vmull_u8(sc, sa), dc, inv_sa);
                        let t = vaddq_u16(prod, v128);
                        vshrn_n_u16(vaddq_u16(t, vshrq_n_u16(t, 8)), 8)
                    }
                }
                let out = uint8x8x4_t(
                    blend_ch(s.0, d.0, sa, inv_sa, v128),
                    blend_ch(s.1, d.1, sa, inv_sa, v128),
                    blend_ch(s.2, d.2, sa, inv_sa, v128),
                    v255,
                );
                vst4_u8(dp.add(i * 4), out);
                i += 8;
                continue;
            }
            // Mixed translucent-over-translucent: scalar fallback for these 8 pixels.
            for k in 0..8 {
                let off = (i + k) * 4;
                blend_over_pixel(&mut d_row[off..off + 4], s_row[off], s_row[off + 1], s_row[off + 2], s_row[off + 3]);
            }
            i += 8;
        }
    }
    while i < pixels {
        let off = i * 4;
        blend_over_pixel(&mut d_row[off..off + 4], s_row[off], s_row[off + 1], s_row[off + 2], s_row[off + 3]);
        i += 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn blend_subframe(
    canvas: &mut [u8],
    canvas_w: u32,
    src: &[u8],
    color_type: png::ColorType,
    fx: u32,
    fy: u32,
    fw: u32,
    fh: u32,
    blend_op: png::BlendOp,
) -> ImageResult<()> {
    let channels: usize = match color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return Err(decode_error("unexpected unexpanded indexed APNG")),
    };
    let fw_usize = fw as usize;
    let fh_usize = fh as usize;
    let expected = fw_usize * fh_usize * channels;
    if src.len() < expected {
        return Err(decode_error("truncated APNG subframe"));
    }
    let canvas_stride = (canvas_w as usize) * 4;
    let dst_x_off = (fx as usize) * 4;
    let dst_row_bytes = fw_usize * 4;
    let src_row_bytes = fw_usize * channels;

    match (color_type, blend_op) {
        (png::ColorType::Rgba, png::BlendOp::Source) => {
            for y in 0..fh_usize {
                let s_off = y * src_row_bytes;
                let d_off = ((fy as usize) + y) * canvas_stride + dst_x_off;
                canvas[d_off..d_off + dst_row_bytes].copy_from_slice(&src[s_off..s_off + dst_row_bytes]);
            }
        }
        (png::ColorType::Rgba, png::BlendOp::Over) => {
            for y in 0..fh_usize {
                let s_off = y * src_row_bytes;
                let d_off = ((fy as usize) + y) * canvas_stride + dst_x_off;
                let s_row = &src[s_off..s_off + dst_row_bytes];
                let d_row = &mut canvas[d_off..d_off + dst_row_bytes];
                blend_over_rgba_row(s_row, d_row);
            }
        }
        (png::ColorType::Rgb, _) => {
            // Rgb has alpha = 255 everywhere, so BlendOp::Over is identical to BlendOp::Source.
            for y in 0..fh_usize {
                let s_off = y * src_row_bytes;
                let d_off = ((fy as usize) + y) * canvas_stride + dst_x_off;
                let s_row = &src[s_off..s_off + src_row_bytes];
                let d_row = &mut canvas[d_off..d_off + dst_row_bytes];
                let mut i = 0usize;
                #[cfg(target_arch = "aarch64")]
                unsafe {
                    use std::arch::aarch64::*;
                    let sp = s_row.as_ptr();
                    let dp = d_row.as_mut_ptr();
                    let alpha = vdupq_n_u8(255);
                    while i + 16 <= fw_usize {
                        let rgb = vld3q_u8(sp.add(i * 3));
                        vst4q_u8(dp.add(i * 4), uint8x16x4_t(rgb.0, rgb.1, rgb.2, alpha));
                        i += 16;
                    }
                }
                while i < fw_usize {
                    let s = &s_row[i * 3..i * 3 + 3];
                    let d = &mut d_row[i * 4..i * 4 + 4];
                    d[0] = s[0];
                    d[1] = s[1];
                    d[2] = s[2];
                    d[3] = 255;
                    i += 1;
                }
            }
        }
        (png::ColorType::Grayscale, _) => {
            // Grayscale has alpha = 255 everywhere, so BlendOp::Over is identical to BlendOp::Source.
            for y in 0..fh_usize {
                let s_off = y * src_row_bytes;
                let d_off = ((fy as usize) + y) * canvas_stride + dst_x_off;
                let s_row = &src[s_off..s_off + src_row_bytes];
                let d_row = &mut canvas[d_off..d_off + dst_row_bytes];
                let mut i = 0usize;
                #[cfg(target_arch = "aarch64")]
                unsafe {
                    use std::arch::aarch64::*;
                    let sp = s_row.as_ptr();
                    let dp = d_row.as_mut_ptr();
                    let alpha = vdupq_n_u8(255);
                    while i + 16 <= fw_usize {
                        let g = vld1q_u8(sp.add(i));
                        vst4q_u8(dp.add(i * 4), uint8x16x4_t(g, g, g, alpha));
                        i += 16;
                    }
                }
                while i < fw_usize {
                    let v = s_row[i];
                    let d = &mut d_row[i * 4..i * 4 + 4];
                    d[0] = v;
                    d[1] = v;
                    d[2] = v;
                    d[3] = 255;
                    i += 1;
                }
            }
        }
        (png::ColorType::GrayscaleAlpha, png::BlendOp::Source) => {
            for y in 0..fh_usize {
                let s_off = y * src_row_bytes;
                let d_off = ((fy as usize) + y) * canvas_stride + dst_x_off;
                let s_row = &src[s_off..s_off + src_row_bytes];
                let d_row = &mut canvas[d_off..d_off + dst_row_bytes];
                let mut i = 0usize;
                #[cfg(target_arch = "aarch64")]
                unsafe {
                    use std::arch::aarch64::*;
                    let sp = s_row.as_ptr();
                    let dp = d_row.as_mut_ptr();
                    while i + 16 <= fw_usize {
                        let ga = vld2q_u8(sp.add(i * 2));
                        vst4q_u8(dp.add(i * 4), uint8x16x4_t(ga.0, ga.0, ga.0, ga.1));
                        i += 16;
                    }
                }
                while i < fw_usize {
                    let s = &s_row[i * 2..i * 2 + 2];
                    let d = &mut d_row[i * 4..i * 4 + 4];
                    d[0] = s[0];
                    d[1] = s[0];
                    d[2] = s[0];
                    d[3] = s[1];
                    i += 1;
                }
            }
        }
        (png::ColorType::GrayscaleAlpha, png::BlendOp::Over) => {
            for y in 0..fh_usize {
                let s_off = y * src_row_bytes;
                let d_off = ((fy as usize) + y) * canvas_stride + dst_x_off;
                let s_row = &src[s_off..s_off + src_row_bytes];
                let d_row = &mut canvas[d_off..d_off + dst_row_bytes];
                for (s_px, d_px) in s_row.chunks_exact(2).zip(d_row.chunks_exact_mut(4)) {
                    blend_over_pixel(d_px, s_px[0], s_px[0], s_px[0], s_px[1]);
                }
            }
        }
        (png::ColorType::Indexed, _) => unreachable!(),
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn test_blend_over_rgba_row(s_row: &[u8], d_row: &mut [u8]) {
    blend_over_rgba_row(s_row, d_row);
}

#[cfg(test)]
pub(crate) fn test_blend_over_rgba_row_scalar(s_row: &[u8], d_row: &mut [u8]) {
    for (s_px, d_px) in s_row.chunks_exact(4).zip(d_row.chunks_exact_mut(4)) {
        blend_over_pixel(d_px, s_px[0], s_px[1], s_px[2], s_px[3]);
    }
}
