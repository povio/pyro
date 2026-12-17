//! Raster tracks for WebCodecs ImageDecoder. Metadata is read without
//! decoding pixels; a GIF frame is composited by the image crate up to the
//! requested index. JPEG orientation is metadata, not a rotation of the bytes.

use std::cell::RefCell;
use std::io::Cursor;
use std::sync::Arc;

use image::{AnimationDecoder, DynamicImage, ImageDecoder, Limits};
use pyro_raster::{PageRasters, Reservation};

#[derive(Clone)]
struct SharedBytes(Arc<[u8]>);

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

struct AnimCursor {
    kind: ImageType,
    bytes: SharedBytes,
    hash: u64,
    finished: bool,
    color_convert: bool,
    metadata: Metadata,
    timings: Vec<Option<(i64, Option<u64>)>>,
    icc_profile: Option<Vec<u8>>,
    animated_webp: bool,
    frames: Option<image::Frames<'static>>,
    next_index: u32,
}

const ANIM_CACHE_CAP: usize = 4;
const ANIM_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;

thread_local! {
    static ANIM_CACHE: RefCell<Vec<AnimCursor>> = const { RefCell::new(Vec::new()) };
}

fn fast_bytes_hash(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325 ^ (bytes.len() as u64);
    let mix = |h: &mut u64, slice: &[u8]| {
        for &b in slice {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x100000001b3);
        }
    };
    if bytes.len() <= 192 {
        mix(&mut h, bytes);
    } else {
        mix(&mut h, &bytes[..64]);
        let mid = bytes.len() / 2;
        mix(&mut h, &bytes[mid - 32..mid + 32]);
        mix(&mut h, &bytes[bytes.len() - 64..]);
    }
    h
}

/// Drops this thread's cached animated image decoder cursors.
pub fn release_thread() {
    ANIM_CACHE.with(|cell| {
        if let Ok(mut c) = cell.try_borrow_mut() {
            c.clear();
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageType {
    Png,
    Jpeg,
    Gif,
    Webp,
    Jxl,
    Avif,
}

impl ImageType {
    pub fn from_mime(mime: &str) -> Option<Self> {
        if mime.eq_ignore_ascii_case("image/png") {
            Some(Self::Png)
        } else if mime.eq_ignore_ascii_case("image/jpeg") {
            Some(Self::Jpeg)
        } else if mime.eq_ignore_ascii_case("image/gif") {
            Some(Self::Gif)
        } else if mime.eq_ignore_ascii_case("image/webp") {
            Some(Self::Webp)
        } else if mime.eq_ignore_ascii_case("image/jxl") {
            Some(Self::Jxl)
        } else if mime.eq_ignore_ascii_case("image/avif") && pyro_raster::avif_supported() {
            Some(Self::Avif)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Metadata {
    pub width: u32,
    pub height: u32,
    pub orientation: u8,
    pub frame_count: u32,
    pub animated: bool,
    pub repetition_count: f64,
}

impl Metadata {
    fn still(width: u32, height: u32, orientation: u8) -> Result<Self, String> {
        if !crate::valid_size(width, height) {
            return Err("unsupported image dimensions".into());
        }
        Ok(Self { width, height, orientation, frame_count: 1, animated: false, repetition_count: 0.0 })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameFormat {
    Rgba,
    I420,
}

pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub format: FrameFormat,
    /// Tightly packed RGBA8 or I420 bytes in the image's stored pixel order.
    pub data: Vec<u8>,
    pub orientation: u8,
    pub timestamp: i64,
    pub duration: Option<u64>,
    /// Travels with the output pixels while they are retained.
    pub reservation: Reservation,
}

struct Track {
    metadata: Metadata,
    // Frame timing is present when the requested frame's data is complete.
    ready: Option<(i64, Option<u64>)>,
}

fn incomplete<T>(finished: bool) -> Result<Option<T>, String> {
    if finished {
        Err("incomplete image data".into())
    } else {
        Ok(None)
    }
}

fn signature(bytes: &[u8], sig: &[u8]) -> Result<(), String> {
    let len = bytes.len().min(sig.len());
    if bytes[..len] != sig[..len] {
        return Err("image data does not match its declared type".into());
    }
    Ok(())
}

/// Discover a track and the known frame count from the supplied prefix.
/// An unfinished prefix without sufficient metadata returns None.
pub fn metadata(kind: ImageType, bytes: &[u8], finished: bool) -> Result<Option<Metadata>, String> {
    Ok(track(kind, bytes, finished, 0)?.map(|track| track.metadata))
}

fn track(kind: ImageType, bytes: &[u8], finished: bool, index: u32) -> Result<Option<Track>, String> {
    if !pyro_raster::capture::charge(bytes.len().div_ceil(64)) {
        return Err("image exceeds processing budget".into());
    }
    match kind {
        ImageType::Png => png_track(bytes, finished),
        ImageType::Gif => gif_track(bytes, finished, index),
        ImageType::Webp => webp_track(bytes, finished, index),
        ImageType::Jxl => jxl_track(bytes, finished, index),
        ImageType::Avif => avif_track(bytes, finished, index),
        ImageType::Jpeg => {
            signature(bytes, &[0xff, 0xd8])?;
            let (w, h, orientation) = match pyro_raster::jpeg_geometry(bytes) {
                Ok(geometry) => geometry,
                Err(_) if !finished => return Ok(None),
                Err(e) => return Err(e.to_string()),
            };
            let metadata = Metadata::still(w, h, orientation)?;
            Ok(Some(Track { metadata, ready: jpeg_ended(bytes).then_some((0, None)) }))
        }
    }
}

// Walk lengths rather than searching for EOI inside arbitrary metadata or
// entropy-coded bytes. JPEG permits further scans and trailing data after EOI.
fn jpeg_ended(bytes: &[u8]) -> bool {
    let mut pos = 2;
    let mut entropy = false;
    while let Some(&b) = bytes.get(pos) {
        if b != 0xff {
            if !entropy {
                return false;
            }
            pos += 1;
            continue;
        }
        while bytes.get(pos) == Some(&0xff) {
            pos += 1;
        }
        let Some(&marker) = bytes.get(pos) else { return false };
        pos += 1;
        match marker {
            0xd9 => return true,
            0x00 | 0xd0..=0xd7 if entropy => continue,
            0x01 => continue,
            _ => {
                let Some(len) = bytes.get(pos..pos + 2) else { return false };
                let len = usize::from(u16::from_be_bytes([len[0], len[1]]));
                if len < 2 || len > bytes.len() - pos {
                    return false;
                }
                pos += len;
                entropy = marker == 0xda;
            }
        }
    }
    false
}

fn png_track(bytes: &[u8], finished: bool) -> Result<Option<Track>, String> {
    signature(bytes, b"\x89PNG\r\n\x1a\n")?;
    if bytes.len() < 33 {
        return incomplete(finished);
    }
    if &bytes[8..16] != b"\x00\x00\x00\x0dIHDR" {
        return Err("missing PNG image header".into());
    }
    let dim = |p: usize| u32::from_be_bytes(bytes[p..p + 4].try_into().expect("PNG header"));
    let mut metadata = Metadata::still(dim(16), dim(20), 1)?;
    let mut has_data = false;
    let mut pos = 33;
    while let Some(header) = bytes.get(pos..pos + 8) {
        let length = u32::from_be_bytes(header[..4].try_into().expect("PNG chunk length")) as usize;
        let kind = &header[4..8];
        if kind == b"acTL" {
            return Err("animated PNG decoding is unavailable".into());
        }
        has_data |= kind == b"IDAT";
        let Some(next) = pos.checked_add(12).and_then(|p| p.checked_add(length)) else {
            return Err("invalid PNG chunk length".into());
        };
        if next > bytes.len() {
            break;
        }
        if kind == b"eXIf" {
            if let Some(exif) = image::metadata::Orientation::from_exif_chunk(&bytes[pos + 8..next - 4]) {
                metadata.orientation = exif.to_exif();
            }
        }
        if kind == b"IEND" {
            if !has_data || length != 0 {
                return Err("invalid PNG image end".into());
            }
            return Ok(Some(Track { metadata, ready: Some((0, None)) }));
        }
        pos = next;
    }
    if !has_data {
        return incomplete(finished);
    }
    Ok(Some(Track { metadata, ready: None }))
}

fn le16(bytes: &[u8]) -> u32 {
    u32::from(u16::from_le_bytes([bytes[0], bytes[1]]))
}

/// Return the byte after the zero-sized terminator, or None if more bytes
/// are needed. No per-block storage is retained.
fn subblocks(bytes: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        let n = usize::from(*bytes.get(pos)?);
        pos += 1;
        if n == 0 {
            return Some(pos);
        }
        if n > bytes.len() - pos {
            return None;
        }
        pos += n;
    }
}

fn gif_track(bytes: &[u8], finished: bool, index: u32) -> Result<Option<Track>, String> {
    if signature(bytes, b"GIF87a").is_err() {
        signature(bytes, b"GIF89a")?;
    }
    if bytes.len() < 13 {
        return incomplete(finished);
    }
    let (width, height) = (le16(&bytes[6..8]), le16(&bytes[8..10]));
    let mut metadata = Metadata::still(width, height, 1)?;
    let table = |flag: u8| if flag & 0x80 != 0 { 3usize << ((flag & 7) + 1) } else { 0 };
    let mut pos = 13 + table(bytes[10]);
    let mut count = 0u32;
    let mut repeat = 0.0;
    let mut timestamp = 0i64;
    let mut delay = 0u64;
    let mut ready = None;
    let mut ended = false;
    while let Some(&block) = bytes.get(pos) {
        pos += 1;
        match block {
            0x3b => {
                ended = true;
                break;
            }
            0x21 => {
                let Some(&label) = bytes.get(pos) else { break };
                pos += 1;
                let Some(end) = subblocks(bytes, pos) else { break };
                let extension = &bytes[pos..end];
                match label {
                    // Delay is in hundredths of a second. An explicit zero
                    // stays zero in WebCodecs, including for the first frame.
                    0xf9 if extension.len() == 6 && extension[0] == 4 => {
                        delay = u64::from(le16(&extension[2..4])) * 10_000;
                    }
                    0xff if extension.len() >= 17
                        && extension[0] == 11
                        && matches!(&extension[1..12], b"NETSCAPE2.0" | b"ANIMEXTS1.0")
                        && extension[12..14] == [3, 1] =>
                    {
                        let n = le16(&extension[14..16]);
                        repeat = if n == 0 { f64::INFINITY } else { f64::from(n) };
                    }
                    // A plain-text rendering block consumes its graphics control.
                    0x01 => delay = 0,
                    _ => {}
                }
                pos = end;
            }
            0x2c => {
                let Some(desc) = bytes.get(pos..pos + 9) else { break };
                let (left, top, w, h) = (le16(desc), le16(&desc[2..]), le16(&desc[4..]), le16(&desc[6..]));
                if w == 0 || h == 0 || left + w > width || top + h > height {
                    return Err("GIF image outside its logical screen".into());
                }
                pos += 9 + table(desc[8]);
                let frame = count;
                count = count.checked_add(1).ok_or("too many GIF frames")?;
                if bytes.get(pos).is_none() {
                    break;
                }
                let Some(end) = subblocks(bytes, pos + 1) else { break };
                if frame == index {
                    ready = Some((timestamp, Some(delay)));
                }
                timestamp += delay as i64;
                delay = 0;
                pos = end;
            }
            _ => return Err("unknown GIF block".into()),
        }
    }
    if count == 0 || (finished && !ended) {
        return incomplete(finished);
    }
    metadata.animated = count > 1 || (!ended && repeat != 0.0);
    metadata.frame_count = count;
    metadata.repetition_count = if metadata.animated { repeat } else { 0.0 };
    if ended && !metadata.animated {
        ready = ready.map(|_| (0, None));
    }
    Ok(Some(Track { metadata, ready }))
}

fn webp_track(bytes: &[u8], finished: bool, index: u32) -> Result<Option<Track>, String> {
    signature(bytes, b"RIFF")?;
    if bytes.len() < 12 {
        return incomplete(finished);
    }
    if &bytes[8..12] != b"WEBP" {
        return Err("image data does not match its declared type".into());
    }
    let mut decoder = match image::codecs::webp::WebPDecoder::new(Cursor::new(bytes)) {
        Ok(d) => d,
        Err(_) if !finished => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let (width, height) = decoder.dimensions();
    let orientation = decoder.orientation().map_or(1, |o| o.to_exif());
    let mut metadata = Metadata::still(width, height, orientation)?;
    if !decoder.has_animation() {
        return Ok(Some(Track { metadata, ready: (index == 0).then_some((0, None)) }));
    }
    let mut count = 0u32;
    let mut timestamp = 0i64;
    let mut ready = None;
    let mut pos = 12usize;
    while let Some(hdr) = bytes.get(pos..pos + 8) {
        let fourcc = &hdr[..4];
        let size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        let padded = size + (size & 1);
        let Some(payload_end) = pos.checked_add(8).and_then(|p| p.checked_add(size)) else {
            return Err("invalid WebP chunk length".into());
        };
        if payload_end > bytes.len() {
            if !finished {
                return Ok(None);
            }
            return Err("incomplete WebP chunk".into());
        }
        if fourcc == b"ANMF" {
            if size < 16 {
                return Err("invalid WebP ANMF chunk".into());
            }
            let payload = &bytes[pos + 8..payload_end];
            let dur_ms = u32::from_le_bytes([payload[12], payload[13], payload[14], 0]);
            let delay = u64::from(dur_ms) * 1000;
            if count == index {
                ready = Some((timestamp, Some(delay)));
            }
            timestamp += delay as i64;
            count = count.checked_add(1).ok_or("too many WebP frames")?;
        }
        let Some(next) = pos.checked_add(8).and_then(|p| p.checked_add(padded)) else {
            return Err("invalid WebP chunk length".into());
        };
        pos = next.min(bytes.len());
    }
    if !finished && pos < bytes.len() {
        return Ok(None);
    }
    if count == 0 {
        return incomplete(finished);
    }
    metadata.animated = count > 1;
    metadata.frame_count = count;
    metadata.repetition_count = if metadata.animated { f64::INFINITY } else { 0.0 };
    if !metadata.animated {
        ready = ready.map(|_| (0, None));
    }
    Ok(Some(Track { metadata, ready }))
}

fn jxl_track(bytes: &[u8], finished: bool, index: u32) -> Result<Option<Track>, String> {
    let Some(track) = pyro_raster::jxl_track(bytes, finished)? else {
        return Ok(None);
    };
    let mut metadata = Metadata::still(track.width, track.height, track.orientation)?;
    metadata.animated = track.animated;
    metadata.frame_count = u32::try_from(track.frames.len()).map_err(|_| "too many JPEG XL frames")?;
    metadata.repetition_count = track.repetition_count;
    let ready = track.frames.get(index as usize).copied();
    Ok(Some(Track { metadata, ready }))
}

fn avif_track(bytes: &[u8], finished: bool, index: u32) -> Result<Option<Track>, String> {
    let Some(track) = pyro_raster::avif_track(bytes, finished)? else {
        return Ok(None);
    };
    let mut metadata = Metadata::still(track.width, track.height, track.orientation)?;
    metadata.animated = track.animated;
    metadata.frame_count = u32::try_from(track.frames.len()).map_err(|_| "too many AVIF frames")?;
    metadata.repetition_count = track.repetition_count;
    let ready = track.frames.get(index as usize).copied();
    Ok(Some(Track { metadata, ready }))
}

fn gif_track_all(bytes: &[u8], finished: bool) -> Result<Option<(Metadata, Vec<Option<(i64, Option<u64>)>>)>, String> {
    if signature(bytes, b"GIF87a").is_err() {
        signature(bytes, b"GIF89a")?;
    }
    if bytes.len() < 13 {
        return incomplete(finished);
    }
    let (width, height) = (le16(&bytes[6..8]), le16(&bytes[8..10]));
    let mut metadata = Metadata::still(width, height, 1)?;
    let table = |flag: u8| if flag & 0x80 != 0 { 3usize << ((flag & 7) + 1) } else { 0 };
    let mut pos = 13 + table(bytes[10]);
    let mut count = 0u32;
    let mut repeat = 0.0;
    let mut timestamp = 0i64;
    let mut delay = 0u64;
    let mut timings: Vec<Option<(i64, Option<u64>)>> = Vec::new();
    let mut ended = false;
    while let Some(&block) = bytes.get(pos) {
        pos += 1;
        match block {
            0x3b => {
                ended = true;
                break;
            }
            0x21 => {
                let Some(&label) = bytes.get(pos) else { break };
                pos += 1;
                let Some(end) = subblocks(bytes, pos) else { break };
                let extension = &bytes[pos..end];
                match label {
                    0xf9 if extension.len() == 6 && extension[0] == 4 => {
                        delay = u64::from(le16(&extension[2..4])) * 10_000;
                    }
                    0xff if extension.len() >= 17
                        && extension[0] == 11
                        && matches!(&extension[1..12], b"NETSCAPE2.0" | b"ANIMEXTS1.0")
                        && extension[12..14] == [3, 1] =>
                    {
                        let n = le16(&extension[14..16]);
                        repeat = if n == 0 { f64::INFINITY } else { f64::from(n) };
                    }
                    0x01 => delay = 0,
                    _ => {}
                }
                pos = end;
            }
            0x2c => {
                let Some(desc) = bytes.get(pos..pos + 9) else { break };
                let (left, top, w, h) = (le16(desc), le16(&desc[2..]), le16(&desc[4..]), le16(&desc[6..]));
                if w == 0 || h == 0 || left + w > width || top + h > height {
                    return Err("GIF image outside its logical screen".into());
                }
                pos += 9 + table(desc[8]);
                count = count.checked_add(1).ok_or("too many GIF frames")?;
                if bytes.get(pos).is_none() {
                    timings.push(None);
                    break;
                }
                let Some(end) = subblocks(bytes, pos + 1) else {
                    timings.push(None);
                    break;
                };
                timings.push(Some((timestamp, Some(delay))));
                timestamp += delay as i64;
                delay = 0;
                pos = end;
            }
            _ => return Err("unknown GIF block".into()),
        }
    }
    if count == 0 || (finished && !ended) {
        return incomplete(finished);
    }
    metadata.animated = count > 1 || (!ended && repeat != 0.0);
    metadata.frame_count = count;
    metadata.repetition_count = if metadata.animated { repeat } else { 0.0 };
    if ended && !metadata.animated {
        for t in &mut timings {
            *t = t.map(|_| (0, None));
        }
    }
    Ok(Some((metadata, timings)))
}

fn webp_track_all(
    bytes: &[u8],
    finished: bool,
) -> Result<Option<(Metadata, Vec<Option<(i64, Option<u64>)>>, bool)>, String> {
    signature(bytes, b"RIFF")?;
    if bytes.len() < 12 {
        return incomplete(finished);
    }
    if &bytes[8..12] != b"WEBP" {
        return Err("image data does not match its declared type".into());
    }
    let mut decoder = match image::codecs::webp::WebPDecoder::new(Cursor::new(bytes)) {
        Ok(d) => d,
        Err(_) if !finished => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let (width, height) = decoder.dimensions();
    let orientation = decoder.orientation().map_or(1, |o| o.to_exif());
    let mut metadata = Metadata::still(width, height, orientation)?;
    if !decoder.has_animation() {
        return Ok(Some((metadata, vec![Some((0, None))], false)));
    }
    let mut count = 0u32;
    let mut timestamp = 0i64;
    let mut timings: Vec<Option<(i64, Option<u64>)>> = Vec::new();
    let mut pos = 12usize;
    while let Some(hdr) = bytes.get(pos..pos + 8) {
        let fourcc = &hdr[..4];
        let size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        let padded = size + (size & 1);
        let Some(payload_end) = pos.checked_add(8).and_then(|p| p.checked_add(size)) else {
            return Err("invalid WebP chunk length".into());
        };
        if payload_end > bytes.len() {
            if !finished {
                return Ok(None);
            }
            return Err("incomplete WebP chunk".into());
        }
        if fourcc == b"ANMF" {
            if size < 16 {
                return Err("invalid WebP ANMF chunk".into());
            }
            let payload = &bytes[pos + 8..payload_end];
            let dur_ms = u32::from_le_bytes([payload[12], payload[13], payload[14], 0]);
            let delay = u64::from(dur_ms) * 1000;
            timings.push(Some((timestamp, Some(delay))));
            timestamp += delay as i64;
            count = count.checked_add(1).ok_or("too many WebP frames")?;
        }
        let Some(next) = pos.checked_add(8).and_then(|p| p.checked_add(padded)) else {
            return Err("invalid WebP chunk length".into());
        };
        pos = next.min(bytes.len());
    }
    if !finished && pos < bytes.len() {
        return Ok(None);
    }
    if count == 0 {
        return incomplete(finished);
    }
    metadata.animated = count > 1;
    metadata.frame_count = count;
    metadata.repetition_count = if metadata.animated { f64::INFINITY } else { 0.0 };
    if !metadata.animated {
        for t in &mut timings {
            *t = t.map(|_| (0, None));
        }
    }
    Ok(Some((metadata, timings, true)))
}

fn decode_animated_cached(
    kind: ImageType,
    bytes: &[u8],
    finished: bool,
    index: u32,
    color_convert: bool,
    page: &PageRasters,
) -> Result<Option<DecodedFrame>, String> {
    let hash = fast_bytes_hash(bytes);
    let mut cursor_opt: Option<AnimCursor> = ANIM_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let pos = cache.iter().position(|e| {
            e.kind == kind
                && e.finished == finished
                && e.color_convert == color_convert
                && e.hash == hash
                && e.bytes.as_ref() == bytes
        })?;
        Some(cache.remove(pos))
    });

    if cursor_opt.is_none() {
        if !pyro_raster::capture::charge(bytes.len().div_ceil(64)) {
            return Err("image exceeds processing budget".into());
        }
        let (metadata, timings, animated_webp) = match kind {
            ImageType::Gif => {
                let Some((m, t)) = gif_track_all(bytes, finished)? else { return Ok(None) };
                (m, t, false)
            }
            ImageType::Webp => {
                let Some((m, t, anim)) = webp_track_all(bytes, finished)? else { return Ok(None) };
                (m, t, anim)
            }
            _ => unreachable!(),
        };
        cursor_opt = Some(AnimCursor {
            kind,
            bytes: SharedBytes(Arc::from(bytes)),
            hash,
            finished,
            color_convert,
            metadata,
            timings,
            icc_profile: None,
            animated_webp,
            frames: None,
            next_index: 0,
        });
    }

    let mut cursor = cursor_opt.unwrap();
    let put_back = |cursor: AnimCursor| {
        ANIM_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            if cache.len() >= ANIM_CACHE_CAP {
                cache.remove(0);
            }
            cache.push(cursor);
        });
    };

    if index >= cursor.metadata.frame_count {
        put_back(cursor);
        return if finished { Err("image frame index out of range".into()) } else { Ok(None) };
    }
    let Some(Some((timestamp, duration))) = cursor.timings.get(index as usize).copied() else {
        put_back(cursor);
        return incomplete(finished);
    };
    let Metadata { width, height, mut orientation, .. } = cursor.metadata;
    let size = width as usize * height as usize * 4;
    let scratch = size.checked_mul(4).and_then(|n| n.checked_add(64 << 10)).ok_or("image scratch size overflow")?;
    let steps = if cursor.frames.is_some() && index >= cursor.next_index {
        (index - cursor.next_index) as usize + 1
    } else {
        index as usize + 1
    };
    let work = size.div_ceil(64).checked_mul(steps).ok_or("image work size overflow")?;
    if !pyro_raster::capture::charge(work) {
        put_back(cursor);
        return Err("image exceeds processing budget".into());
    }
    let reservation = match page.reserve(size) {
        Ok(r) => r,
        Err(e) => {
            put_back(cursor);
            return Err(e.to_string());
        }
    };
    let _scratch = match page.reserve(scratch) {
        Ok(s) => s,
        Err(e) => {
            put_back(cursor);
            return Err(e.to_string());
        }
    };
    let mut limits = Limits::default();
    limits.max_image_width = Some(crate::MAX_SIDE);
    limits.max_image_height = Some(crate::MAX_SIDE);
    limits.max_alloc = Some(scratch as u64);

    let decoded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Vec<u8>, String> {
        match kind {
            ImageType::Gif => {
                if cursor.frames.is_none() || index < cursor.next_index {
                    let mut decoder = image::codecs::gif::GifDecoder::new(Cursor::new(cursor.bytes.clone()))
                        .map_err(|e| e.to_string())?;
                    decoder.set_limits(limits).map_err(|e| e.to_string())?;
                    cursor.frames = Some(decoder.into_frames());
                    cursor.next_index = 0;
                }
                let frames = cursor.frames.as_mut().unwrap();
                while cursor.next_index < index {
                    frames.next().ok_or("missing preceding GIF frame")?.map_err(|e| e.to_string())?;
                    cursor.next_index += 1;
                }
                let rgba = frames.next().ok_or("missing GIF frame")?.map_err(|e| e.to_string())?.into_buffer();
                cursor.next_index += 1;
                if rgba.dimensions() != (width, height) || rgba.as_raw().len() != size {
                    return Err("decoded dimensions differ from image header".into());
                }
                Ok(rgba.into_raw())
            }
            ImageType::Webp => {
                if !cursor.animated_webp {
                    let mut decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(cursor.bytes.clone()))
                        .map_err(|e| e.to_string())?;
                    decoder.set_limits(limits).map_err(|e| e.to_string())?;
                    let profile = if color_convert { decoder.icc_profile().map_err(|e| e.to_string())? } else { None };
                    orientation = decoder.orientation().map_or(1, |o| o.to_exif());
                    let mut rgba = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?.into_rgba8();
                    if let Some(profile) = profile {
                        pyro_raster::apply_icc_to_srgb(&profile, &mut rgba);
                    }
                    if rgba.dimensions() != (width, height) || rgba.as_raw().len() != size {
                        return Err("decoded dimensions differ from image header".into());
                    }
                    return Ok(rgba.into_raw());
                }
                if cursor.frames.is_none() || index < cursor.next_index {
                    let mut decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(cursor.bytes.clone()))
                        .map_err(|e| e.to_string())?;
                    decoder.set_limits(limits).map_err(|e| e.to_string())?;
                    cursor.icc_profile = if color_convert {
                        decoder.icc_profile().map_err(|e| e.to_string())?
                    } else {
                        None
                    };
                    cursor.metadata.orientation = decoder.orientation().map_or(1, |o| o.to_exif());
                    orientation = cursor.metadata.orientation;
                    cursor.frames = Some(decoder.into_frames());
                    cursor.next_index = 0;
                }
                let frames = cursor.frames.as_mut().unwrap();
                while cursor.next_index < index {
                    frames.next().ok_or("missing preceding WebP frame")?.map_err(|e| e.to_string())?;
                    cursor.next_index += 1;
                }
                let mut rgba = frames.next().ok_or("missing WebP frame")?.map_err(|e| e.to_string())?.into_buffer();
                cursor.next_index += 1;
                if let Some(profile) = cursor.icc_profile.as_deref() {
                    pyro_raster::apply_icc_to_srgb(profile, &mut rgba);
                }
                if rgba.dimensions() != (width, height) || rgba.as_raw().len() != size {
                    return Err("decoded dimensions differ from image header".into());
                }
                Ok(rgba.into_raw())
            }
            _ => unreachable!(),
        }
    }))
    .map_err(|_| "image decoder failed");

    match decoded {
        Ok(Ok(data)) => {
            put_back(cursor);
            Ok(Some(DecodedFrame {
                width,
                height,
                format: FrameFormat::Rgba,
                data,
                orientation,
                timestamp,
                duration,
                reservation,
            }))
        }
        Ok(Err(e)) => {
            cursor.frames = None;
            cursor.next_index = 0;
            put_back(cursor);
            Err(e)
        }
        Err(e) => Err(e.into()),
    }
}

/// Decode one complete frame. A pending frame in an unfinished stream
/// returns None. The optional target size is a codec hint; these paths
/// produce the original coded dimensions, as permitted by WebCodecs.
pub fn decode(
    kind: ImageType,
    bytes: &[u8],
    finished: bool,
    index: u32,
    _desired_size: Option<(u32, u32)>,
    color_convert: bool,
    page: &PageRasters,
) -> Result<Option<DecodedFrame>, String> {
    if matches!(kind, ImageType::Gif | ImageType::Webp) && bytes.len() <= ANIM_CACHE_MAX_BYTES {
        return decode_animated_cached(kind, bytes, finished, index, color_convert, page);
    }
    let Some(track) = track(kind, bytes, finished, index)? else { return Ok(None) };
    if index >= track.metadata.frame_count {
        return if finished { Err("image frame index out of range".into()) } else { Ok(None) };
    }
    let Some((timestamp, duration)) = track.ready else { return incomplete(finished) };
    let Metadata { width, height, mut orientation, .. } = track.metadata;
    let size = width as usize * height as usize * 4;
    let scratch = size.checked_mul(4).and_then(|n| n.checked_add(64 << 10)).ok_or("image scratch size overflow")?;
    let work = size.div_ceil(64).checked_mul(index as usize + 1).ok_or("image work size overflow")?;
    if !pyro_raster::capture::charge(work) {
        return Err("image exceeds processing budget".into());
    }
    let reservation = page.reserve(size).map_err(|e| e.to_string())?;
    let _scratch = page.reserve(scratch).map_err(|e| e.to_string())?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(crate::MAX_SIDE);
    limits.max_image_height = Some(crate::MAX_SIDE);
    limits.max_alloc = Some(scratch as u64);

    let mut format = FrameFormat::Rgba;
    let data = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Vec<u8>, String> {
        Ok(match kind {
            ImageType::Jpeg => {
                if let Some((yuv, yuv_w, yuv_h, exif)) = pyro_raster::decode_jpeg_yuv420_with_budget(bytes, size + scratch)
                    .map_err(|e| e.to_string())?
                {
                    if (yuv_w, yuv_h) != (width, height) {
                        return Err("decoded dimensions differ from image header".into());
                    }
                    orientation = exif.to_exif();
                    format = FrameFormat::I420;
                    yuv
                } else {
                    let (image, exif) = pyro_raster::decode_jpeg_with_budget(bytes, size + scratch, color_convert)
                        .map_err(|e| e.to_string())?;
                    orientation = exif.to_exif();
                    let rgba = image.into_rgba8();
                    if rgba.dimensions() != (width, height) || rgba.as_raw().len() != size {
                        return Err("decoded dimensions differ from image header".into());
                    }
                    rgba.into_raw()
                }
            }
            ImageType::Png => {
                let mut decoder = image::codecs::png::PngDecoder::with_limits(Cursor::new(bytes), limits)
                    .map_err(|e| e.to_string())?;
                let profile = if color_convert { decoder.icc_profile().map_err(|e| e.to_string())? } else { None };
                orientation = decoder.orientation().map_err(|e| e.to_string())?.to_exif();
                let mut rgba = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?.into_rgba8();
                if let Some(profile) = profile {
                    pyro_raster::apply_icc_to_srgb(&profile, &mut rgba);
                }
                if rgba.dimensions() != (width, height) || rgba.as_raw().len() != size {
                    return Err("decoded dimensions differ from image header".into());
                }
                rgba.into_raw()
            }
            ImageType::Gif => {
                let mut decoder = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
                decoder.set_limits(limits).map_err(|e| e.to_string())?;
                // The shipped GIF decoder applies palettes, transparency and the
                // previous frame's disposal before yielding a full canvas.
                let mut frames = decoder.into_frames();
                for _ in 0..index {
                    frames.next().ok_or("missing preceding GIF frame")?.map_err(|e| e.to_string())?;
                }
                let rgba = frames.next().ok_or("missing GIF frame")?.map_err(|e| e.to_string())?.into_buffer();
                if rgba.dimensions() != (width, height) || rgba.as_raw().len() != size {
                    return Err("decoded dimensions differ from image header".into());
                }
                rgba.into_raw()
            }
            ImageType::Webp => {
                let mut decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
                decoder.set_limits(limits).map_err(|e| e.to_string())?;
                let profile = if color_convert { decoder.icc_profile().map_err(|e| e.to_string())? } else { None };
                orientation = decoder.orientation().map_or(1, |o| o.to_exif());
                let mut rgba = if decoder.has_animation() {
                    let mut frames = decoder.into_frames();
                    for _ in 0..index {
                        frames.next().ok_or("missing preceding WebP frame")?.map_err(|e| e.to_string())?;
                    }
                    frames.next().ok_or("missing WebP frame")?.map_err(|e| e.to_string())?.into_buffer()
                } else {
                    DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?.into_rgba8()
                };
                if let Some(profile) = profile {
                    pyro_raster::apply_icc_to_srgb(&profile, &mut rgba);
                }
                if rgba.dimensions() != (width, height) || rgba.as_raw().len() != size {
                    return Err("decoded dimensions differ from image header".into());
                }
                rgba.into_raw()
            }
            ImageType::Jxl => {
                let (w, h, o, rgba) =
                    pyro_raster::decode_jxl_frame(bytes, index, size + scratch).map_err(|e| e.to_string())?;
                orientation = o;
                if (w, h) != (width, height) || rgba.len() != size {
                    return Err("decoded dimensions differ from image header".into());
                }
                rgba
            }
            ImageType::Avif => {
                let (w, h, o, rgba) =
                    pyro_raster::decode_avif_frame(bytes, index, size + scratch).map_err(|e| e.to_string())?;
                orientation = o;
                if (w, h) != (width, height) || rgba.len() != size {
                    return Err("decoded dimensions differ from image header".into());
                }
                rgba
            }
        })
    }))
    .map_err(|_| "image decoder failed")??;
    Ok(Some(DecodedFrame { width, height, format, data, orientation, timestamp, duration, reservation }))
}
