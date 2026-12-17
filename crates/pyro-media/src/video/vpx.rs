//! VP8 and VP9 through libvpx (`pyro-vpx-sys`, built from `vendor/libvpx`): one thread, one picture per packet.
//!
//! libvpx is a C decoder with a record of heap overflows, most of them on frame size changes, so nothing reaches it that
//! this file has not read first (SECURITY: see also vendor/libvpx/README.pyro.md):
//!
//! * Every frame header is parsed here before libvpx sees the packet: VP8's frame tag, and for VP9 the superframe index
//!   and each frame's uncompressed header, including the reference slots a frame takes its size from. A frame wider or
//!   taller than 8192 (libvpx's own `--size-limit`) or larger than the area cap is refused with no call into libvpx at
//!   all, so nothing is allocated for it, and a stream that changes size more than `MAX_RESIZES` times within
//!   `RESIZE_WINDOW` packets is refused (reference scaling and resizing are where libvpx's historic bugs were).
//! * A VP9 packet without a superframe index is handed over inside one we append, so libvpx decodes exactly the frame
//!   read here: left alone it keeps decoding whatever follows the first frame in the buffer, frames this file never saw.
//! * VP9 frame buffers come from our own pool (`vpx_codec_set_frame_buffer_functions`): no request above the largest
//!   frame the cap allows, no more than `MAX_LIVE_BYTES` at once, and every plane libvpx hands back is checked to lie
//!   inside the allocation it names before a byte is copied. VP8's buffers are libvpx's own; their layout is fixed by
//!   the frame size, so each plane pointer and stride is compared with it exactly.
//! * The decoder context is destroyed on every path (`Drop`), and the first error leaves the decoder waiting for a key frame.
use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::ffi::{c_int, c_void, CStr};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Once;

use pyro_vpx_sys as sys;

use super::packet::Av1Color;
use super::yuv::{self, Matrix, OutputTransfer, Picture, Plane};
use super::{DecodeCounters, Decoded, Decoder};

/// libvpx is built with `--size-limit=8192x8192` (crates/pyro-vpx-sys/build.rs): a larger side is refused here first.
pub(super) const MAX_SIDE: u32 = 8192;
/// More size changes than this within `RESIZE_WINDOW` packets end the stream. Players and encoders step the size a few
/// times in a stream, on key frames, seconds apart: 8 changes in 30 packets (a second of 30 fps video) is far past that,
/// and a stream that wants more costs a frame buffer reallocation each time for nothing a viewer could see.
const MAX_RESIZES: usize = 8;
const RESIZE_WINDOW: u64 = 30;
/// Size changes inside one packet, counting the step from the previous packet's last frame: a VP9 superframe of spatial
/// layers (what WebRTC sends: 320, 640, 1280 and back) has one per layer, libvpx's SVC vectors have 3; more than 5 layers
/// do not exist. A superframe of 8 frames that alternate between two large sizes made 960 changes in 120 packets before
/// this limit counted frames.
const MAX_RESIZES_PER_PACKET: usize = 5;
/// What the decoders of one process may hold in frame buffers and mode information together (VP9's pool, an estimate of
/// libvpx's own allocations for the sizes it was given, VP8's frame buffers). A decoder that cannot get its share fails
/// the packet. 100 live decoders of a 4096x2304 4:4:4 12-bit frame took a process from 57 MB to 8 GB before this.
const PROCESS_BUDGET_BYTES: usize = 2 << 30;
/// libvpx's mode information, motion vector buffers, segmentation maps and loop filter masks outside the VP9 frame buffer
/// pool: about 3.5 bytes a pixel at the WebCodecs cap (33 MB) and 3.4 at 8192x8192 (230 MB), measured from libvpx's own
/// structure sizes.
const VP9_BYTES_PER_PIXEL: u64 = 4;
/// libvpx holds at most 12 VP9 frame buffers (8 references, the new frame and 3 in use by the next); a few more slots
/// would be a bug.
const MAX_SLOTS: usize = 16;
/// Frame buffers alive at once, in bytes. 12 buffers of a 4096x2304 4:2:0 8-bit frame are 170 MB; a stream that needs more
/// than this (12 frames of 8K video) fails instead of exhausting memory.
const MAX_LIVE_BYTES: usize = 1 << 30;
const ALIGN: usize = 32;

// ---- the process-wide memory budget -------------------------------------------------------------------------------

/// A byte budget shared by every decoder of the process (`PROCESS_BUDGET`).
pub(super) struct Budget {
    limit: usize,
    used: AtomicUsize,
}

impl Budget {
    pub(super) const fn new(limit: usize) -> Budget {
        Budget { limit, used: AtomicUsize::new(0) }
    }

    fn charge(&self, bytes: usize) -> bool {
        let mut used = self.used.load(Ordering::Relaxed);
        loop {
            let Some(next) = used.checked_add(bytes).filter(|&n| n <= self.limit) else { return false };
            match self.used.compare_exchange_weak(used, next, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return true,
                Err(now) => used = now,
            }
        }
    }

    fn release(&self, bytes: usize) {
        self.used.fetch_sub(bytes, Ordering::Relaxed);
    }

    pub(super) fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed)
    }
}

pub(super) static PROCESS_BUDGET: Budget = Budget::new(PROCESS_BUDGET_BYTES);

// ---- bit reading -------------------------------------------------------------------------------------------------

type Bad = &'static str;

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Result<u32, Bad> {
        let byte = self.data.get(self.at >> 3).ok_or("truncated frame header")?;
        let bit = (byte >> (7 - (self.at & 7))) & 1;
        self.at += 1;
        Ok(u32::from(bit))
    }

    fn literal(&mut self, bits: u32) -> Result<u32, Bad> {
        let mut value = 0;
        for _ in 0..bits {
            value = (value << 1) | self.bit()?;
        }
        Ok(value)
    }
}

// ---- VP8 ---------------------------------------------------------------------------------------------------------

/// A VP8 frame tag (RFC 6386 section 9.1): key frame or not, and a key frame's size.
struct Vp8Tag {
    key: bool,
    show: bool,
    size: Option<(u32, u32)>,
}

fn vp8_tag(data: &[u8]) -> Result<Vp8Tag, Bad> {
    let tag = data.get(..3).ok_or("truncated VP8 frame")?;
    let show = tag[0] >> 4 & 1 == 1;
    // Versions 4 to 7 are reserved (RFC 6386 section 9.1): they are not frames here.
    if (tag[0] >> 1) & 7 > 3 {
        return Err("VP8 frame with a reserved version");
    }
    if tag[0] & 1 != 0 {
        return Ok(Vp8Tag { key: false, show, size: None });
    }
    let start = data.get(3..10).ok_or("truncated VP8 key frame")?;
    if start[..3] != [0x9d, 0x01, 0x2a] {
        return Err("VP8 key frame without its start code");
    }
    // 14 bits each; the top two are an upscaling hint for the display, which libvpx ignores and so do we.
    let width = u32::from(u16::from_le_bytes([start[3], start[4]]) & 0x3fff);
    let height = u32::from(u16::from_le_bytes([start[5], start[6]]) & 0x3fff);
    if width == 0 || height == 0 {
        return Err("VP8 key frame with an empty size");
    }
    Ok(Vp8Tag { key: true, show, size: Some((width, height)) })
}

/// True for a VP8 key frame, `None` when the data is not a VP8 frame.
pub(super) fn vp8_is_key(data: &[u8]) -> Option<bool> {
    vp8_tag(data).ok().map(|t| t.key)
}

// ---- VP9 ---------------------------------------------------------------------------------------------------------

/// The frames of a packet, as libvpx splits it (`vp9_parse_superframe_index` and `decoder_decode`): (start, length)
/// within the packet. A packet without an index is one frame.
struct Frames {
    ranges: [(usize, usize); 8],
    count: usize,
    indexed: bool,
}

fn vp9_split(data: &[u8]) -> Result<Frames, Bad> {
    let &marker = data.last().ok_or("empty VP9 packet")?;
    let mut frames = Frames { ranges: [(0, data.len()); 8], count: 1, indexed: false };
    if marker & 0xe0 != 0xc0 {
        return Ok(frames);
    }
    let count = usize::from(marker & 7) + 1;
    let magnitude = usize::from((marker >> 3) & 3) + 1;
    let index = 2 + magnitude * count;
    let start_of_index = data.len().checked_sub(index).ok_or("VP9 superframe index does not fit")?;
    if data[start_of_index] != marker {
        return Err("VP9 superframe index marker mismatch");
    }
    let mut at = start_of_index + 1;
    let mut start = 0usize;
    for slot in frames.ranges.iter_mut().take(count) {
        let mut size = 0usize;
        for byte in 0..magnitude {
            size |= usize::from(data[at]) << (8 * byte);
            at += 1;
        }
        // libvpx checks each size against what is left of the whole packet, index included.
        if size == 0 || size > data.len() - start {
            return Err("invalid frame size in VP9 superframe index");
        }
        *slot = (start, size);
        start += size;
    }
    frames.count = count;
    frames.indexed = true;
    Ok(frames)
}

/// One VP9 frame's header (VP9 bitstream specification section 6.2), as far as the size it will have and the reference
/// slots it replaces.
struct Vp9Frame {
    key: bool,
    /// libvpx returns a picture for the last frame of a packet when it is shown (or shows an existing one).
    show: bool,
    /// The reference slots the frame replaces (none for a frame that shows an existing one, whose `size` is that frame's).
    refresh: u8,
    size: (u32, u32),
}

fn sync_code(bits: &mut Bits<'_>) -> Result<(), Bad> {
    if bits.literal(8)? != 0x49 || bits.literal(8)? != 0x83 || bits.literal(8)? != 0x42 {
        return Err("invalid VP9 frame sync code");
    }
    Ok(())
}

fn color_config(bits: &mut Bits<'_>, profile: u32) -> Result<(), Bad> {
    if profile >= 2 {
        bits.bit()?;
    }
    let space = bits.literal(3)?;
    if space != 7 {
        bits.bit()?;
        if profile == 1 || profile == 3 {
            bits.literal(3)?;
        }
    } else if profile == 1 || profile == 3 {
        bits.bit()?;
    }
    Ok(())
}

fn frame_size(bits: &mut Bits<'_>) -> Result<(u32, u32), Bad> {
    Ok((bits.literal(16)? + 1, bits.literal(16)? + 1))
}

fn vp9_frame(data: &[u8], refs: &[Option<(u32, u32)>; 8]) -> Result<Vp9Frame, Bad> {
    let mut bits = Bits { data, at: 0 };
    if bits.literal(2)? != 2 {
        return Err("invalid VP9 frame marker");
    }
    let mut profile = bits.bit()?;
    profile |= bits.bit()? << 1;
    if profile == 3 && bits.bit()? != 0 {
        return Err("unsupported VP9 profile");
    }
    if bits.bit()? == 1 {
        let slot = bits.literal(3)? as usize;
        let size = refs[slot].ok_or("VP9 frame shows an empty reference slot")?;
        return Ok(Vp9Frame { key: false, show: true, refresh: 0, size });
    }
    let key = bits.bit()? == 0;
    let show = bits.bit()? == 1;
    let error_resilient = bits.bit()? == 1;
    if key {
        sync_code(&mut bits)?;
        color_config(&mut bits, profile)?;
        return Ok(Vp9Frame { key, show, refresh: 0xff, size: frame_size(&mut bits)? });
    }
    let intra_only = if show { false } else { bits.bit()? == 1 };
    if !error_resilient {
        bits.literal(2)?;
    }
    if intra_only {
        sync_code(&mut bits)?;
        if profile > 0 {
            color_config(&mut bits, profile)?;
        }
        let refresh = bits.literal(8)? as u8;
        return Ok(Vp9Frame { key, show, refresh, size: frame_size(&mut bits)? });
    }
    let refresh = bits.literal(8)? as u8;
    let mut slots = [0usize; 3];
    for slot in &mut slots {
        *slot = bits.literal(3)? as usize;
        bits.bit()?;
        // libvpx fails the frame when any of its three references is empty.
        refs[*slot].ok_or("VP9 frame refers to an empty reference slot")?;
    }
    let mut size = None;
    for slot in slots {
        if bits.bit()? == 1 {
            size = refs[slot];
            break;
        }
    }
    let size = match size {
        Some(size) => size,
        None => frame_size(&mut bits)?,
    };
    Ok(Vp9Frame { key, show, refresh, size })
}

/// True for a VP9 packet whose first frame is a key frame, `None` when it is not a well-formed VP9 packet.
pub(super) fn vp9_is_key(data: &[u8]) -> Option<bool> {
    let frames = vp9_split(data).ok()?;
    let (start, len) = frames.ranges[0];
    let mut bits = Bits { data: &data[start..start + len], at: 0 };
    if bits.literal(2).ok()? != 2 {
        return None;
    }
    let mut profile = bits.bit().ok()?;
    profile |= bits.bit().ok()? << 1;
    if profile == 3 && bits.bit().ok()? != 0 {
        return None;
    }
    if bits.bit().ok()? == 1 {
        return Some(false);
    }
    Some(bits.bit().ok()? == 0)
}

// ---- what the decoder knows about the stream so far --------------------------------------------------------------

/// Size changes, each stamped with the packet it came in (inline ring buffer, zero heap allocs).
#[derive(Clone, Copy, Default)]
struct Resizes {
    packets: u64,
    recent: [u64; MAX_RESIZES],
    head: usize,
    len: usize,
}

impl Resizes {
    /// One packet with `changes` size changes in it.
    fn note(&mut self, changes: usize) -> Result<(), String> {
        self.packets += 1;
        if changes == 0 {
            return Ok(());
        }
        while self.len > 0 && self.recent[self.head] + RESIZE_WINDOW <= self.packets {
            self.head = (self.head + 1) % MAX_RESIZES;
            self.len -= 1;
        }
        if self.len + changes > MAX_RESIZES {
            return Err(format!("video changes size more than {MAX_RESIZES} times in {RESIZE_WINDOW} packets"));
        }
        for _ in 0..changes {
            let idx = (self.head + self.len) % MAX_RESIZES;
            self.recent[idx] = self.packets;
            self.len += 1;
        }
        Ok(())
    }
}

fn check_size((width, height): (u32, u32), max_area: u64) -> Result<(), String> {
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE || u64::from(width) * u64::from(height) > max_area {
        return Err(format!("video frame size {width}x{height} is not supported"));
    }
    Ok(())
}

#[derive(Clone, Default)]
struct Track {
    /// Reference slot sizes (VP9).
    refs: [Option<(u32, u32)>; 8],
    /// The size of the last frame decoded (VP8: of the last key frame).
    last: Option<(u32, u32)>,
    /// A key frame has been decoded: nothing else can start a stream, and after an error nothing else can resume one.
    started: bool,
    resizes: Resizes,
}

/// What a packet is expected to do, read before libvpx sees it.
struct Plan {
    track: Track,
    frames: Frames,
    /// The size of the picture libvpx returns for the packet; `None` when its last frame is not shown.
    picture: Option<(u32, u32)>,
    /// The largest area of any frame in the packet.
    area: u64,
    /// The size of its last frame, shown or not.
    size: (u32, u32),
}

impl Track {
    /// What is left of the stream's state after an error: the size history, so that errors do not buy a fresh resize
    /// window; the next frame must be a key frame.
    fn after_error(&mut self) {
        *self = Track { resizes: std::mem::take(&mut self.resizes), last: self.last, ..Track::default() };
    }

    fn inspect_vp8(&self, data: &[u8], max_area: u64) -> Result<Plan, String> {
        let tag = vp8_tag(data)?;
        let size = match tag.size {
            Some(size) => {
                check_size(size, max_area)?;
                size
            }
            None if self.started => self.last.ok_or("video needs a key frame first")?,
            None => return Err("video needs a key frame first".into()),
        };
        let mut next = self.clone();
        next.started = true;
        next.resizes.note(usize::from(self.last.is_some_and(|last| last != size)))?;
        next.last = Some(size);
        let frames = Frames { ranges: [(0, data.len()); 8], count: 1, indexed: false };
        Ok(Plan { track: next, frames, picture: tag.show.then_some(size), area: u64::from(size.0) * u64::from(size.1), size })
    }

    fn inspect_vp9(&self, data: &[u8], max_area: u64) -> Result<Plan, String> {
        let frames = vp9_split(data)?;
        let mut next = self.clone();
        let mut last = (self.last.unwrap_or((0, 0)), false);
        let (mut area, mut steps, mut back) = (0u64, 0usize, 0usize);
        for (n, &(start, len)) in frames.ranges.iter().take(frames.count).enumerate() {
            let frame = vp9_frame(&data[start..start + len], &next.refs)?;
            if n == 0 && !self.started && !frame.key {
                return Err("video needs a key frame first".into());
            }
            check_size(frame.size, max_area)?;
            // Every frame counts, not only the packet's last: a superframe can carry several sizes.
            if self.last.is_some() || n > 0 {
                steps += usize::from(last.0 != frame.size);
            }
            // A step to a size that is not larger on both sides is not the next spatial layer. Those count in the window
            // too: packets of `[A, B, A, B, A]` kept the packet's last size steady and so made 750 changes in 150 packets
            // unseen. Layers, which only grow inside a packet, are left to the per-packet limit.
            if n > 0 && last.0 != frame.size && !(frame.size.0 >= last.0.0 && frame.size.1 >= last.0.1) {
                back += 1;
            }
            if steps > MAX_RESIZES_PER_PACKET {
                return Err(format!("video packet changes size more than {MAX_RESIZES_PER_PACKET} times"));
            }
            area = area.max(u64::from(frame.size.0) * u64::from(frame.size.1));
            next.started = true;
            for slot in 0..8 {
                if (frame.refresh >> slot) & 1 == 1 {
                    next.refs[slot] = Some(frame.size);
                }
            }
            last = (frame.size, frame.show);
        }
        let (size, show) = last;
        next.resizes.note(usize::from(self.last.is_some_and(|previous| previous != size)) + back)?;
        next.last = Some(size);
        Ok(Plan { track: next, frames, picture: show.then_some(size), area, size })
    }
}

// ---- VP9 frame buffers -------------------------------------------------------------------------------------------

struct Slot {
    ptr: *mut u8,
    size: usize,
    in_use: bool,
}

/// The frame buffers libvpx decodes VP9 into, owned here so that every request is checked and every plane can be
/// matched with the allocation it points into.
struct Pool {
    slots: Vec<Slot>,
    /// The largest request that can belong to a frame within the area cap.
    max_request: usize,
    live_bytes: usize,
    allocated: u64,
    largest: usize,
    budget: &'static Budget,
}

impl Pool {
    fn new(max_area: u64, budget: &'static Budget) -> Pool {
        // 6 bytes a pixel is 4:4:4 at 16 bits; the slack covers the 160-pixel borders and alignment around the largest
        // sides: (w + 330) * (h + 330) - w * h is at most 5.5 million pixels for w, h <= 8192.
        let pixels = usize::try_from(max_area).unwrap_or(usize::MAX / 8).saturating_add(1 << 23);
        Pool { slots: Vec::new(), max_request: pixels.saturating_mul(6), live_bytes: 0, allocated: 0, largest: 0, budget }
    }

    fn free_slot(&mut self, index: usize) {
        let slot = &mut self.slots[index];
        if !slot.ptr.is_null() {
            if let Ok(layout) = Layout::from_size_align(slot.size, ALIGN) {
                // SAFETY: allocated by `get` with this size and alignment, and not used since (`in_use` is false).
                unsafe { dealloc(slot.ptr, layout) };
            }
            self.live_bytes -= slot.size;
            self.budget.release(slot.size);
            slot.ptr = ptr::null_mut();
            slot.size = 0;
        }
    }

    fn get(&mut self, min: usize, fb: &mut sys::vpx_codec_frame_buffer_t) -> c_int {
        self.largest = self.largest.max(min);
        if min == 0 || min > self.max_request {
            return -1;
        }
        // An idle buffer of about the right size is reused (zeroed again, as libvpx requires); idle ones that do not fit
        // are of no use and go back.
        let reuse = self.slots.iter().position(|s| !s.in_use && !s.ptr.is_null() && s.size >= min && s.size / 4 <= min);
        let index = match reuse {
            Some(index) => {
                // SAFETY: the slot holds `size >= min` bytes.
                unsafe { ptr::write_bytes(self.slots[index].ptr, 0, min) };
                index
            }
            None => {
                for index in 0..self.slots.len() {
                    if !self.slots[index].in_use {
                        self.free_slot(index);
                    }
                }
                if self.live_bytes.saturating_add(min) > MAX_LIVE_BYTES {
                    return -1;
                }
                let Ok(layout) = Layout::from_size_align(min, ALIGN) else { return -1 };
                // The process-wide budget: other decoders hold memory too.
                if !self.budget.charge(min) {
                    return -1;
                }
                // SAFETY: `min` is non-zero.
                let ptr = unsafe { alloc_zeroed(layout) };
                if ptr.is_null() {
                    self.budget.release(min);
                    return -1;
                }
                let index = match self.slots.iter().position(|s| !s.in_use && s.ptr.is_null()) {
                    Some(index) => index,
                    None if self.slots.len() < MAX_SLOTS => {
                        self.slots.push(Slot { ptr: ptr::null_mut(), size: 0, in_use: false });
                        self.slots.len() - 1
                    }
                    None => {
                        // SAFETY: just allocated with this layout.
                        unsafe { dealloc(ptr, layout) };
                        self.budget.release(min);
                        return -1;
                    }
                };
                self.slots[index] = Slot { ptr, size: min, in_use: false };
                self.live_bytes += min;
                self.allocated += 1;
                index
            }
        };
        let slot = &mut self.slots[index];
        slot.in_use = true;
        fb.data = slot.ptr;
        fb.size = slot.size;
        // Non-zero, so that a buffer libvpx never got from us (null) cannot name a slot.
        fb.priv_ = (index + 1) as *mut c_void;
        0
    }

    fn release(&mut self, fb: &sys::vpx_codec_frame_buffer_t) -> c_int {
        let Some(index) = (fb.priv_ as usize).checked_sub(1) else { return -1 };
        match self.slots.get_mut(index) {
            Some(slot) if slot.in_use && slot.ptr == fb.data => {
                slot.in_use = false;
                0
            }
            _ => -1,
        }
    }

    /// The bytes of the buffer a picture says it lives in (`fb_priv`), if there is such a buffer in use.
    fn buffer(&self, fb_priv: *mut c_void) -> Option<(usize, usize)> {
        let slot = self.slots.get((fb_priv as usize).checked_sub(1)?)?;
        (slot.in_use && !slot.ptr.is_null()).then_some((slot.ptr as usize, slot.size))
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        for index in 0..self.slots.len() {
            self.free_slot(index);
        }
    }
}

// A panic must not unwind into libvpx's C frames (undefined behaviour): it is caught and answered as a failed allocation
// or release. Nothing here is known to panic.
unsafe extern "C" fn get_frame_buffer(priv_: *mut c_void, min_size: usize, fb: *mut sys::vpx_codec_frame_buffer_t) -> c_int {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `priv_` is the pool this decoder registered and keeps alive until after `vpx_codec_destroy`; `fb` is not
        // null by libvpx's contract (and checked). Nothing else touches the pool while libvpx runs.
        match unsafe { (priv_.cast::<Pool>().as_mut(), fb.as_mut()) } {
            (Some(pool), Some(fb)) => pool.get(min_size, fb),
            _ => -1,
        }
    }))
    .unwrap_or(-1)
}

unsafe extern "C" fn release_frame_buffer(priv_: *mut c_void, fb: *mut sys::vpx_codec_frame_buffer_t) -> c_int {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: as in `get_frame_buffer`.
        match unsafe { (priv_.cast::<Pool>().as_mut(), fb.as_ref()) } {
            (Some(pool), Some(fb)) => pool.release(fb),
            _ => -1,
        }
    }))
    .unwrap_or(-1)
}

// ---- libvpx's one-time setup, on one thread --------------------------------------------------------------------------

/// A VP8 and a VP9 key frame of 16x16 (made with vpxenc from libvpx v1.17.0).
const VP8_WARM_UP: [u8; 30] = [
    0x10, 0x02, 0x00, 0x9d, 0x01, 0x2a, 0x10, 0x00, 0x10, 0x00, 0x01, 0x07, 0x08, 0x85, 0x85, 0x88, 0x85, 0x84, 0x88, 0x06, 0x02,
    0x00, 0x0c, 0x0d, 0x60, 0x00, 0xfe, 0xf3, 0x62, 0x00,
];
const VP9_WARM_UP: [u8; 26] = [
    0x82, 0x49, 0x83, 0x42, 0x00, 0x00, 0xf0, 0x00, 0xf6, 0x00, 0x38, 0x24, 0x1c, 0x18, 0xa0, 0x00, 0x00, 0x20, 0x00, 0x00, 0x10, 0xbf,
    0xe2, 0x40, 0x00, 0x00,
];

static WARM_UP: Once = Once::new();

/// libvpx sets its run-time CPU dispatch tables and intra predictors up on the first decoder and key frame, behind a flag
/// that is not synchronised in a build without threads (`vpx_ports/vpx_once.h`): two threads making their first decoder
/// together could call a function pointer the other has not finished storing. Here the first decoders of the process,
/// one for each codec, decode a key frame under `Once` before any caller gets one, so the flags are set and every table
/// is written before another thread can see them.
fn warm_up() {
    for (vp9, frame) in [(false, &VP8_WARM_UP[..]), (true, &VP9_WARM_UP[..])] {
        let mut ctx = sys::vpx_codec_ctx_t::zeroed();
        let config = sys::vpx_codec_dec_cfg_t { threads: 1, w: 0, h: 0 };
        // SAFETY: a decoder of libvpx's own allocation, fed a complete key frame, used on this thread and destroyed.
        unsafe {
            let iface = if vp9 { sys::vpx_codec_vp9_dx() } else { sys::vpx_codec_vp8_dx() };
            if sys::vpx_codec_dec_init_ver(&mut ctx, iface, &config, 0, sys::VPX_DECODER_ABI_VERSION) == sys::VPX_CODEC_OK {
                sys::vpx_codec_decode(&mut ctx, frame.as_ptr(), frame.len() as u32, ptr::null_mut(), 0);
                let mut iter: sys::vpx_codec_iter_t = ptr::null();
                sys::vpx_codec_get_frame(&mut ctx, &mut iter);
                sys::vpx_codec_destroy(&mut ctx);
            }
        }
    }
}

// ---- the decoder -------------------------------------------------------------------------------------------------

pub(super) struct Vpx {
    ctx: Box<sys::vpx_codec_ctx_t>,
    vp9: bool,
    /// VP9: the pool libvpx allocates from (`Box::into_raw`; freed in `Drop` after the context is destroyed).
    pool: *mut Pool,
    track: Track,
    max_area: u64,
    /// WebCodecs output (BT.2020 pictures are refused: nothing here converts HDR).
    packet_output: bool,
    webcodecs: bool,
    limited_bt709: bool,
    declared: Option<Av1Color>,
    scratch: Vec<u8>,
    submitted: u64,
    refused: u64,
    budget: &'static Budget,
    /// What this decoder holds of `budget` besides the VP9 pool's frame buffers (the pool charges those itself): an
    /// estimate of libvpx's own allocations for the sizes it has been given, and the pixels it was computed for (VP9
    /// grows to the largest size seen; VP8 reallocates, so its charge follows the current size).
    charged: usize,
    charged_area: u64,
}

/// libvpx's VP8 allocations for a frame of `width` x `height`: four frame buffers with 32-pixel borders (4:2:0, 8-bit)
/// and about a byte a pixel of mode information and loop filter state.
fn vp8_bytes(width: u32, height: u32) -> usize {
    let (w, h) = ((u64::from(width) + 15) & !15, (u64::from(height) + 15) & !15);
    usize::try_from(4 * ((w + 64) * (h + 64) * 3 / 2) + w * h).unwrap_or(usize::MAX)
}

impl Vpx {
    /// `packet`: WebCodecs output rules, with the colour the codec string declared.
    pub(super) fn new(vp9: bool, max_area: u64, packet: Option<Option<Av1Color>>) -> Option<Vpx> {
        Self::with_budget(vp9, max_area, packet, &PROCESS_BUDGET)
    }

    pub(super) fn new_webcodecs(
        vp9: bool,
        max_area: u64,
        color: Option<Av1Color>,
        limited_bt709: bool,
        webcodecs: bool,
    ) -> Option<Vpx> {
        let mut vpx = Self::with_budget(vp9, max_area, Some(color), &PROCESS_BUDGET)?;
        vpx.limited_bt709 = limited_bt709;
        vpx.webcodecs = webcodecs;
        Some(vpx)
    }

    pub(super) fn with_budget(vp9: bool, max_area: u64, packet: Option<Option<Av1Color>>, budget: &'static Budget) -> Option<Vpx> {
        WARM_UP.call_once(warm_up);
        if !sys::abi_matches() {
            return None;
        }
        let mut ctx = Box::new(sys::vpx_codec_ctx_t::zeroed());
        let config = sys::vpx_codec_dec_cfg_t {
            threads: if vp9 { sys::recommended_decode_threads(1920, 1080, true).min(6) } else { 1 },
            w: 0,
            h: 0,
        };
        // SAFETY: the interface functions return static tables; the context is zeroed and ours; libvpx copies the config.
        let result = unsafe {
            let iface = if vp9 { sys::vpx_codec_vp9_dx() } else { sys::vpx_codec_vp8_dx() };
            sys::vpx_codec_dec_init_ver(&mut *ctx, iface, &config, 0, sys::VPX_DECODER_ABI_VERSION)
        };
        if result != sys::VPX_CODEC_OK {
            return None;
        }
        if vp9 && config.threads > 1 {
            // SAFETY: initialized VP9 decoder context.
            unsafe {
                let _ = sys::pyro_vpx_dec_set_row_mt(&mut *ctx, 1);
                let _ = sys::pyro_vpx_dec_set_loop_filter_opt(&mut *ctx, 1);
            }
        }
        // From here `Drop` destroys the context, whatever happens.
        let mut decoder = Vpx {
            ctx,
            vp9,
            pool: ptr::null_mut(),
            track: Track::default(),
            max_area,
            packet_output: packet.is_some(),
            webcodecs: false,
            limited_bt709: false,
            declared: packet.flatten(),
            scratch: Vec::new(),
            submitted: 0,
            refused: 0,
            budget,
            charged: 0,
            charged_area: 0,
        };
        if vp9 {
            decoder.pool = Box::into_raw(Box::new(Pool::new(max_area, budget)));
            // SAFETY: the pool outlives the context (see `Drop`); the callbacks only touch it.
            let result = unsafe {
                sys::vpx_codec_set_frame_buffer_functions(
                    &mut *decoder.ctx,
                    get_frame_buffer,
                    release_frame_buffer,
                    decoder.pool.cast(),
                )
            };
            if result != sys::VPX_CODEC_OK {
                return None;
            }
        }
        Some(decoder)
    }

    pub(super) fn counters(&self) -> DecodeCounters {
        // SAFETY: no libvpx call is running; the pool is ours.
        let pool = unsafe { self.pool.as_ref() };
        DecodeCounters {
            packets_to_codec: self.submitted,
            refused_before_codec: self.refused,
            frame_buffers_allocated: pool.map_or(0, |p| p.allocated),
            largest_frame_buffer: pool.map_or(0, |p| p.largest),
        }
    }

    fn error_text(&self) -> String {
        // SAFETY: libvpx returns a NUL-terminated string that lives as long as the context, or null.
        let text = unsafe {
            let message = sys::vpx_codec_error(&*self.ctx);
            if message.is_null() { None } else { Some(CStr::from_ptr(message).to_string_lossy().into_owned()) }
        };
        text.map_or_else(String::new, |t| t.chars().take(120).collect())
    }

    /// Decodes the packet. Nothing reaches libvpx unless the packet has been read first (`Track::inspect_*`): its
    /// frames' sizes against the caps and the resize rate, and a key frame where the stream needs one. Returns the size
    /// of the picture libvpx must return, if its last frame is shown.
    fn decode(&mut self, sample: &[u8]) -> Result<Option<(u32, u32)>, String> {
        let plan = if self.vp9 { self.track.inspect_vp9(sample, self.max_area) } else { self.track.inspect_vp8(sample, self.max_area) };
        let plan = plan.inspect_err(|_| self.refused += 1)?;
        self.charge(&plan).inspect_err(|_| self.refused += 1)?;
        let data: &[u8] = if self.vp9 && !plan.frames.indexed {
            // One frame, with an index that says so: libvpx decodes the range it names and nothing after it.
            let len = u32::try_from(sample.len()).map_err(|_| "video packet too large")?;
            self.scratch.clear();
            self.scratch.try_reserve(sample.len() + 6).map_err(|_| "video packet too large")?;
            self.scratch.extend_from_slice(sample);
            self.scratch.push(0xd8);
            self.scratch.extend_from_slice(&len.to_le_bytes());
            self.scratch.push(0xd8);
            &self.scratch
        } else {
            sample
        };
        let len = u32::try_from(data.len()).map_err(|_| "video packet too large")?;
        self.submitted += 1;
        // SAFETY: `data` is `len` readable bytes; libvpx does not keep the pointer past the call.
        let result = unsafe { sys::vpx_codec_decode(&mut *self.ctx, data.as_ptr(), len, ptr::null_mut(), 0) };
        if result != sys::VPX_CODEC_OK {
            // libvpx saw the packet's sizes whether or not it liked the rest: its size changes count.
            self.track.resizes = plan.track.resizes;
            return Err(format!("{} decode error {result}: {}", if self.vp9 { "VP9" } else { "VP8" }, self.error_text()));
        }
        self.track = plan.track;
        Ok(plan.picture)
    }

    /// Takes from the process budget what libvpx will allocate outside the VP9 pool for the sizes in the packet, before it
    /// sees them. A decoder that cannot is refused like any other decode error.
    fn charge(&mut self, plan: &Plan) -> Result<(), String> {
        let wanted = if self.vp9 {
            let area = plan.area.max(self.charged_area);
            (area, usize::try_from(area.saturating_mul(VP9_BYTES_PER_PIXEL)).unwrap_or(usize::MAX))
        } else {
            let (w, h) = plan.size;
            (u64::from(w) * u64::from(h), vp8_bytes(w, h))
        };
        if wanted.1 > self.charged {
            if !self.budget.charge(wanted.1 - self.charged) {
                return Err("video decoders hold too much memory".into());
            }
        } else if self.vp9 {
            return Ok(());
        } else {
            self.budget.release(self.charged - wanted.1);
        }
        (self.charged_area, self.charged) = wanted;
        Ok(())
    }

    /// The picture libvpx has ready, if any. It stays valid until the next `vpx_codec_decode`.
    fn picture(&mut self) -> Option<&sys::vpx_image_t> {
        let mut iter: sys::vpx_codec_iter_t = ptr::null();
        // SAFETY: the context is initialised; the image it returns is read before the next call.
        unsafe { sys::vpx_codec_get_frame(&mut *self.ctx, &mut iter).as_ref() }
    }

    /// Converts the picture libvpx returned. `Ok(None)`: a format or colour description this decoder does not convert.
    /// `Err`: the picture does not fit what was read from the stream (a decoder bug), which ends the stream.
    fn convert(&self, img: &sys::vpx_image_t, size: (u32, u32)) -> Result<Option<(u32, u32, Vec<u8>, Option<Vec<u8>>, Option<&'static str>)>, String> {
        let bad = |what: &str| Err(format!("libvpx returned an inconsistent picture ({what})"));
        let (width, height) = (img.d_w, img.d_h);
        if (width, height) != size {
            return bad("size");
        }
        let (w, h) = (width as usize, height as usize);
        let high = img.fmt & sys::VPX_IMG_FMT_HIGHBITDEPTH != 0;
        let (shift_x, shift_y) = match img.fmt & !sys::VPX_IMG_FMT_HIGHBITDEPTH {
            sys::VPX_IMG_FMT_I420 => (1, 1),
            sys::VPX_IMG_FMT_I422 => (1, 0),
            sys::VPX_IMG_FMT_I444 => (0, 0),
            sys::VPX_IMG_FMT_I440 => (0, 1),
            _ => return Ok(None),
        };
        if (img.x_chroma_shift, img.y_chroma_shift) != (shift_x, shift_y) {
            return bad("chroma shifts");
        }
        let depth = img.bit_depth;
        if high != (depth > 8) || !matches!(depth, 8 | 10 | 12) {
            return bad("bit depth");
        }
        let sample = if high { 2 } else { 1 };
        let chroma_w = (w + shift_x as usize) >> shift_x;
        let chroma_h = (h + shift_y as usize) >> shift_y;
        let planes = [(w, h), (chroma_w, chroma_h), (chroma_w, chroma_h)];
        let mut slices: [&[u8]; 3] = [&[], &[], &[]];
        let mut strides = [0usize; 3];
        // The allocation the picture lives in: ours for VP9, the layout `vp8_yv12_realloc_frame_buffer` makes for VP8.
        let vp8_layout = if self.vp9 { None } else { Some(vp8_layout(w, h, img.img_data as usize)?) };
        // SAFETY: the pool is ours and no libvpx call is running.
        let pool_buffer = if self.vp9 { unsafe { self.pool.as_ref() }.and_then(|p| p.buffer(img.fb_priv)) } else { None };
        if self.vp9 && pool_buffer.is_none() {
            return bad("buffer");
        }
        for (i, &(cols, rows)) in planes.iter().enumerate() {
            let stride = usize::try_from(img.stride[i]).ok().filter(|&s| s > 0).ok_or("libvpx returned an inconsistent picture (stride)")?;
            let row_bytes = cols * sample;
            if stride < row_bytes || img.planes[i].is_null() {
                return bad("plane");
            }
            // The last row needs only its visible bytes.
            let need = stride.checked_mul(rows - 1).and_then(|n| n.checked_add(row_bytes)).ok_or("libvpx returned an inconsistent picture (plane size)")?;
            let start = img.planes[i] as usize;
            let inside = match (pool_buffer, &vp8_layout) {
                (Some((base, size)), _) => start >= base && start - base <= size && need <= size - (start - base),
                (None, Some(layout)) => start == layout.planes[i] && stride == layout.strides[i] && need <= layout.total - (start - layout.base),
                (None, None) => false,
            };
            if !inside {
                return bad("plane outside its buffer");
            }
            strides[i] = stride;
            // SAFETY: `need` bytes from the plane pointer lie inside the allocation (checked above), which libvpx does not
            // touch until the next decode call, and `Plane` reads them as bytes.
            slices[i] = unsafe { std::slice::from_raw_parts(img.planes[i], need) };
        }
        let Some((matrix, full_range, transfer)) = self.colour(img, height) else { return Ok(None) };
        let native_bt709 = self.webcodecs
            && !full_range
            && (self.limited_bt709 || (self.vp9 && img.cs == sys::VPX_CS_BT_709 && img.range == 0));
        if native_bt709 {
            let yuv_format = match ((shift_x, shift_y), depth) {
                ((1, 1), 8) => Some("I420"),
                ((0, 0), 8) => Some("I444"),
                ((1, 1), 10) => Some("I420P10"),
                ((1, 1), 12) => Some("I420P12"),
                ((0, 0), 10) => Some("I444P10"),
                ((0, 0), 12) => Some("I444P12"),
                _ => None,
            };
            if let Some(fmt_name) = yuv_format {
                let total: usize = planes.iter().map(|&(cols, rows)| cols * rows * sample).sum();
                let mut out = Vec::with_capacity(total);
                for (i, &(cols, rows)) in planes.iter().enumerate() {
                    let row_bytes = cols * sample;
                    let stride = strides[i];
                    let src = slices[i];
                    for r in 0..rows {
                        let start = r * stride;
                        out.extend_from_slice(&src[start..start + row_bytes]);
                    }
                }
                return Ok(Some((width, height, out, None, Some(fmt_name))));
            }
        }
        let picture = Picture {
            width: w,
            height: h,
            y: Plane { data: slices[0], stride: strides[0] },
            uv: Some((Plane { data: slices[1], stride: strides[1] }, Plane { data: slices[2], stride: strides[2] })),
            ss: (shift_x, shift_y),
            depth,
            full_range,
            matrix,
        };
        if matrix == Matrix::Bt2020 {
            let (srgb, p3) = yuv::to_rgba_bt2020(&picture);
            Ok(Some((width, height, srgb, Some(p3), None)))
        } else {
            Ok(Some((width, height, yuv::to_rgba(&picture, transfer), None, None)))
        }
    }

    /// The matrix, range and output transfer of a picture; `None` for a colour description that is not converted
    /// (SMPTE 240M, and for WebCodecs BT.2020, whose transfer curve a VP9 stream does not say).
    ///
    /// A stream that says nothing (every VP8 stream, and VP9 with colour space "unknown"), measured in Chrome 158 on
    /// vp8.webm and vp9.mp4: WebCodecs frames are BT.709 limited range and the canvas applies the matrix only, no
    /// BT.709-to-sRGB curve (unlike this crate's H.264 and AV1 packets); a `<video>` frame drawn to a canvas takes the
    /// matrix by resolution, BT.601 below 720 lines, which is also what H.264 and AV1 media elements do here.
    fn colour(&self, img: &sys::vpx_image_t, height: u32) -> Option<(Matrix, bool, OutputTransfer)> {
        let unspecified = if self.packet_output { Matrix::Bt709 } else { Matrix::untagged(height) };
        if !self.vp9 {
            // A VP8 frame header carries no colour description (RFC 6386 section 9.2: a "color space" bit that
            // changes nothing in the decoder).
            let transfer = if !self.packet_output && unspecified == Matrix::Bt601 {
                OutputTransfer::Bt601ToSrgb
            } else {
                OutputTransfer::Preserve
            };
            return Some((unspecified, false, transfer));
        }
        let matrix = match img.cs {
            sys::VPX_CS_BT_601 | sys::VPX_CS_SMPTE_170 => Matrix::Bt601,
            sys::VPX_CS_BT_709 => Matrix::Bt709,
            sys::VPX_CS_BT_2020 if !self.packet_output => Matrix::Bt2020,
            sys::VPX_CS_UNKNOWN => match self.declared {
                Some(c) if !c.bt709_matrix => Matrix::Bt601,
                Some(_) => Matrix::Bt709,
                None => unspecified,
            },
            _ => return None,
        };
        let transfer = if !self.packet_output && matrix == Matrix::Bt601 {
            OutputTransfer::Bt601ToSrgb
        } else {
            OutputTransfer::Preserve
        };
        Some((matrix, img.range == sys::VPX_CR_FULL_RANGE, transfer))
    }
}

/// Where VP8's decoder puts a frame of `w` x `h` (`vp8_yv12_realloc_frame_buffer`, border 32): each plane's start and
/// stride, and the allocation's size.
struct Vp8Layout {
    base: usize,
    planes: [usize; 3],
    strides: [usize; 3],
    total: usize,
}

fn vp8_layout(w: usize, h: usize, base: usize) -> Result<Vp8Layout, String> {
    const BORDER: usize = 32;
    let aligned_w = (w + 15) & !15;
    let aligned_h = (h + 15) & !15;
    let y_stride = (aligned_w + 2 * BORDER + 31) & !31;
    let y_plane = (aligned_h + 2 * BORDER) * y_stride;
    let uv_stride = y_stride >> 1;
    let uv_plane = ((aligned_h >> 1) + BORDER) * uv_stride;
    if base == 0 {
        return Err("libvpx returned an inconsistent picture (no buffer)".into());
    }
    Ok(Vp8Layout {
        base,
        planes: [
            base + BORDER * y_stride + BORDER,
            base + y_plane + BORDER / 2 * uv_stride + BORDER / 2,
            base + y_plane + uv_plane + BORDER / 2 * uv_stride + BORDER / 2,
        ],
        strides: [y_stride, uv_stride, uv_stride],
        total: y_plane + 2 * uv_plane,
    })
}

impl Decoder for Vpx {
    fn feed(
        &mut self,
        sample: &[u8],
        tag: u64,
        want: &mut dyn FnMut(u64, u32, u32) -> bool,
        out: &mut Vec<Decoded>,
    ) -> Result<(), String> {
        if sample.is_empty() {
            return Ok(());
        }
        let result = self.decode(sample).and_then(|expected| {
            let Some(img) = self.picture().map(ptr::from_ref) else { return Ok(()) };
            // SAFETY: the picture stays valid until the next decode call, which comes after this borrow ends.
            let img = unsafe { &*img };
            // A picture for a packet whose last frame is hidden is libvpx disagreeing with the header read here.
            let Some(size) = expected else { return Err("libvpx returned a picture for a hidden frame".into()) };
            let (image, display_p3, native_yuv) = if want(tag, img.d_w, img.d_h) {
                match self.convert(img, size)? {
                    Some((w, h, bytes, p3, fmt)) => (Some((w, h, bytes)), p3, fmt),
                    None => (None, None, None),
                }
            } else {
                (None, None, None)
            };
            out.push(Decoded { tag, image, display_p3, native_yuv });
            Ok(())
        });
        if result.is_err() {
            self.track.after_error();
        }
        result
    }

    fn finish(&mut self, _: &mut dyn FnMut(u64, u32, u32) -> bool, _: &mut Vec<Decoded>) -> Result<(), String> {
        // Both decoders return each picture with the packet that makes it: nothing is held back.
        Ok(())
    }

    fn counters(&self) -> Option<DecodeCounters> {
        Some(Vpx::counters(self))
    }
}

impl Drop for Vpx {
    fn drop(&mut self) {
        // SAFETY: the context was initialised; this is its one destroy. It releases the frame buffers through the pool,
        // which is therefore freed after it.
        unsafe { sys::vpx_codec_destroy(&mut *self.ctx) };
        self.budget.release(self.charged);
        if !self.pool.is_null() {
            // SAFETY: from `Box::into_raw` in `new`, freed once.
            drop(unsafe { Box::from_raw(self.pool) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(width: u32, height: u32) -> Vec<u8> {
        // A VP8 key frame header: tag (key, version 0, shown, partition 0 of 0 bytes), start code, 14-bit sizes.
        let mut v = vec![0x10, 0, 0, 0x9d, 0x01, 0x2a];
        v.extend_from_slice(&(width as u16).to_le_bytes());
        v.extend_from_slice(&(height as u16).to_le_bytes());
        v
    }

    #[test]
    fn vp8_tag_reads_key_frames_and_sizes() {
        let tag = vp8_tag(&bits(320, 240)).unwrap();
        assert!(tag.key);
        assert_eq!(tag.size, Some((320, 240)));
        // The upscaling bits are not part of the size.
        let mut scaled = bits(320, 240);
        scaled[7] |= 0xc0;
        assert_eq!(vp8_tag(&scaled).unwrap().size, Some((320, 240)));
        assert!(!vp8_tag(&[0x11, 0, 0]).unwrap().key);
        assert!(vp8_tag(&[0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0]).is_err());
        assert!(vp8_tag(&bits(0, 5)).is_err());
        assert!(vp8_tag(&[0x10]).is_err());
    }

    #[test]
    fn superframe_index_is_read_like_libvpx() {
        // Two frames of 3 and 2 bytes, one-byte sizes: marker 0b11000001, sizes, marker.
        let mut data = vec![1, 2, 3, 4, 5, 0xc1, 3, 2, 0xc1];
        let f = vp9_split(&data).unwrap();
        assert!(f.indexed);
        assert_eq!(&f.ranges[..f.count], &[(0, 3), (3, 2)]);
        // A last byte that looks like a marker without the matching first byte is corrupt.
        data[5] = 0;
        assert!(vp9_split(&data).is_err());
        // A packet without an index is one frame.
        let f = vp9_split(&[0x82, 0x49, 0x83]).unwrap();
        assert_eq!((f.count, f.indexed), (1, false));
        // A size larger than the packet, or zero.
        assert!(vp9_split(&[1, 0xc0, 9, 0xc0]).is_err());
        assert!(vp9_split(&[1, 0xc0, 0, 0xc0]).is_err());
    }

    #[test]
    fn resizes_are_counted_over_a_window_of_packets() {
        let mut r = Resizes::default();
        for _ in 0..MAX_RESIZES {
            r.note(1).unwrap();
        }
        assert!(r.note(1).is_err());
        // Several changes in one packet count one each.
        let mut r = Resizes::default();
        r.note(MAX_RESIZES / 2).unwrap();
        r.note(MAX_RESIZES / 2).unwrap();
        assert!(r.note(1).is_err());
        assert!(Resizes::default().note(MAX_RESIZES + 1).is_err());
        // Packets without a change age the old ones out.
        let mut r = Resizes::default();
        for _ in 0..MAX_RESIZES {
            r.note(1).unwrap();
        }
        for _ in 0..RESIZE_WINDOW {
            r.note(0).unwrap();
        }
        r.note(1).unwrap();
    }

    #[test]
    fn size_checks_cover_each_side_and_the_area() {
        assert!(check_size((8192, 8192), 1 << 26).is_ok());
        assert!(check_size((8193, 1), 1 << 26).is_err());
        assert!(check_size((8192, 8192), 1 << 25).is_err());
        assert!(check_size((0, 1), 1 << 26).is_err());
    }

    // ---- conformance with libvpx's own test vectors ----------------------------------------------------------------

    fn md5(data: &[u8]) -> String {
        const SHIFTS: [u32; 64] = [
            7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 4,
            11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
        ];
        let k: Vec<u32> = (0..64).map(|i| ((f64::from(i) + 1.0).sin().abs() * 4_294_967_296.0) as u32).collect();
        let mut state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
        let mut message = data.to_vec();
        message.push(0x80);
        while message.len() % 64 != 56 {
            message.push(0);
        }
        message.extend_from_slice(&(data.len() as u64 * 8).to_le_bytes());
        for chunk in message.chunks(64) {
            let words: Vec<u32> = chunk.chunks(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect();
            let [mut a, mut b, mut c, mut d] = state;
            for i in 0..64 {
                let (f, g) = match i / 16 {
                    0 => ((b & c) | (!b & d), i),
                    1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                    2 => (b ^ c ^ d, (3 * i + 5) % 16),
                    _ => (c ^ (b | !d), (7 * i) % 16),
                };
                let f = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(words[g]);
                a = d;
                d = c;
                c = b;
                b = b.wrapping_add(f.rotate_left(SHIFTS[i]));
            }
            for (s, v) in state.iter_mut().zip([a, b, c, d]) {
                *s = s.wrapping_add(v);
            }
        }
        state.iter().flat_map(|s| s.to_le_bytes()).map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn md5_matches_the_known_answers() {
        assert_eq!(md5(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5(b"The quick brown fox jumps over the lazy dog"), "9e107d9d372bb6826bd81d3542a419d6");
    }

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!("{}/tests/fixtures/vpx/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    /// The packets of an IVF, WebM or MP4 file, in decode order.
    fn packets(data: &[u8]) -> Vec<Vec<u8>> {
        if data.starts_with(b"DKIF") {
            let mut at = usize::from(u16::from_le_bytes([data[6], data[7]]));
            let mut out = Vec::new();
            while at + 12 <= data.len() {
                let size = u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
                at += 12;
                out.push(data[at..at + size].to_vec());
                at += size;
            }
            return out;
        }
        let track = super::super::demux::video_track(data).unwrap();
        track.samples.iter().map(|s| data[s.offset..s.offset + s.size].to_vec()).collect()
    }

    /// MD5 of each shown picture's planes as libvpx's test harness adds them (`test/md5_helper.h`): the visible rows of
    /// each plane, 16-bit little-endian samples for high bit depth. Also checks that the headers read here agreed with
    /// libvpx about every frame: the size of each picture, and whether there is one.
    fn picture_hashes(vp9: bool, packets: &[Vec<u8>]) -> Vec<String> {
        let mut decoder = Vpx::new(vp9, super::super::MAX_AREA, None).unwrap();
        let mut hashes = Vec::new();
        for (n, packet) in packets.iter().enumerate() {
            let expected = decoder.decode(packet).unwrap_or_else(|e| panic!("packet {n}: {e}"));
            let picture = decoder.picture().map(|img| {
                let sample = if img.fmt & sys::VPX_IMG_FMT_HIGHBITDEPTH != 0 { 2 } else { 1 };
                let mut bytes = Vec::new();
                for plane in 0..3 {
                    let (cols, rows) = if plane == 0 {
                        (img.d_w as usize, img.d_h as usize)
                    } else {
                        (
                            (img.d_w as usize + img.x_chroma_shift as usize) >> img.x_chroma_shift,
                            (img.d_h as usize + img.y_chroma_shift as usize) >> img.y_chroma_shift,
                        )
                    };
                    for row in 0..rows {
                        // SAFETY: a row of the plane libvpx returned, inside its frame buffer.
                        bytes.extend_from_slice(unsafe {
                            std::slice::from_raw_parts(img.planes[plane].add(row * img.stride[plane] as usize), cols * sample)
                        });
                    }
                }
                ((img.d_w, img.d_h), md5(&bytes))
            });
            assert_eq!(expected, picture.as_ref().map(|p| p.0), "packet {n}: picture size read from the headers");
            hashes.extend(picture.map(|p| p.1));
        }
        hashes
    }

    fn expected_hashes(name: &str) -> Vec<String> {
        let text = String::from_utf8(fixture(&format!("{name}.md5"))).unwrap();
        text.lines().map(|l| l.split_whitespace().next().unwrap().to_owned()).collect()
    }

    #[test]
    fn decodes_libvpx_test_vectors_bit_exactly() {
        for (name, vp9) in [
            ("vp80-00-comprehensive-001.ivf", false),
            ("vp90-2-02-size-08x08.webm", true),
            ("vp90-2-05-resize.ivf", true),
            // Three spatial layers in every superframe (320x180, 640x360, 1280x720): size changes inside a packet.
            ("vp90-2-22-svc_1280x720_3.ivf", true),
            ("vp90-2-21-resize_inter_320x180_5_1-2.webm", true),
            ("vp91-2-04-yuv444.webm", true),
            ("vp91-2-04-yuv422.webm", true),
            ("vp91-2-04-yuv440.webm", true),
            ("vp92-2-20-10bit-yuv420.webm", true),
            ("vp92-2-20-12bit-yuv420.webm", true),
            ("vp93-2-20-10bit-yuv422.webm", true),
            ("vp93-2-20-12bit-yuv444.webm", true),
        ] {
            let got = picture_hashes(vp9, &packets(&fixture(name)));
            assert_eq!(got, expected_hashes(name), "{name}");
        }
    }

    #[test]
    fn decoders_share_a_process_wide_budget() {
        // What one decoder of each codec holds after its key frame, measured against a budget nothing reaches.
        static UNLIMITED: Budget = Budget::new(usize::MAX / 2);
        for (name, vp9) in [("vp8.webm", false), ("vp9.mp4", true)] {
            let key = packets(&fixture(name))[0].clone();
            let mut one = Vpx::with_budget(vp9, 4096 * 2304, None, &UNLIMITED).unwrap();
            one.decode(&key).unwrap();
            let cost = UNLIMITED.used();
            assert!(cost > 100_000, "{name}: a decoder holds {cost} bytes");
            drop(one);
            assert_eq!(UNLIMITED.used(), 0, "{name}: dropping a decoder gives its budget back");
            // A budget for three of them: the fourth fails its first packet, the others are not touched, and when one
            // is dropped its share goes to the next.
            let limited: &'static Budget = Box::leak(Box::new(Budget::new(cost * 3 + cost / 2)));
            let mut live: Vec<Vpx> = Vec::new();
            for n in 0..3 {
                let mut d = Vpx::with_budget(vp9, 4096 * 2304, None, limited).unwrap();
                d.decode(&key).unwrap_or_else(|e| panic!("{name}: decoder {n}: {e}"));
                live.push(d);
            }
            assert_eq!(limited.used(), 3 * cost, "{name}");
            let mut fourth = Vpx::with_budget(vp9, 4096 * 2304, None, limited).unwrap();
            assert!(fourth.decode(&key).is_err(), "{name}: a fourth decoder past the budget");
            assert!(limited.used() <= 3 * cost + cost / 2, "{name}: the failed decoder holds {}", limited.used());
            live[0].decode(&key).unwrap();
            drop(live.remove(1));
            fourth.decode(&key).unwrap_or_else(|e| panic!("{name}: after another decoder was dropped: {e}"));
            drop(fourth);
            drop(live);
            assert_eq!(limited.used(), 0, "{name}: everything is given back");
        }
    }

    #[test]
    fn a_larger_frame_charges_the_difference_and_a_vp8_resize_gives_back() {
        static B: Budget = Budget::new(usize::MAX / 2);
        let small = packets(&fixture("vp90-2-02-size-08x08.webm"))[0].clone();
        let big = packets(&fixture("vp9.mp4"))[0].clone();
        let mut d = Vpx::with_budget(true, 4096 * 2304, None, &B).unwrap();
        d.decode(&small).unwrap();
        let after_small = B.used();
        d.decode(&big).unwrap();
        let after_big = B.used();
        assert!(after_big > after_small);
        // VP9 keeps what it grew to; going back to the small size gives nothing back (libvpx keeps its arrays).
        d.decode(&small).unwrap();
        assert_eq!(B.used(), after_big);
        drop(d);
        assert_eq!(B.used(), 0);
        // VP8 reallocates on each key frame size: its charge follows the size.
        let a = packets(&fixture("vp8.webm"))[0].clone();
        let mut d = Vpx::with_budget(false, 4096 * 2304, None, &B).unwrap();
        d.decode(&a).unwrap();
        let at_320 = B.used();
        let mut small_key = a.clone();
        small_key[6..8].copy_from_slice(&64u16.to_le_bytes());
        small_key[8..10].copy_from_slice(&48u16.to_le_bytes());
        let _ = d.decode(&small_key);
        assert!(B.used() < at_320, "a smaller VP8 key frame size lowers the charge");
        drop(d);
        assert_eq!(B.used(), 0);
    }

    #[test]
    fn pool_refuses_what_the_cap_cannot_need_and_checks_releases() {
        let mut pool = Pool::new(64 * 64, &PROCESS_BUDGET);
        let mut fb = sys::vpx_codec_frame_buffer_t { data: ptr::null_mut(), size: 0, priv_: ptr::null_mut() };
        assert_eq!(pool.get(usize::MAX / 2, &mut fb), -1);
        assert_eq!(pool.get(0, &mut fb), -1);
        assert_eq!(pool.get(10_000, &mut fb), 0);
        assert!(fb.size >= 10_000 && !fb.data.is_null());
        // SAFETY: the pool allocated at least `size` bytes there.
        assert!(unsafe { std::slice::from_raw_parts(fb.data, 10_000) }.iter().all(|&b| b == 0));
        let first = (fb.data, fb.priv_);
        assert_eq!(pool.buffer(fb.priv_).map(|(_, s)| s), Some(fb.size));
        // A release naming another buffer, or twice, fails.
        let bogus = sys::vpx_codec_frame_buffer_t { data: fb.data, size: fb.size, priv_: (fb.priv_ as usize + 1) as *mut c_void };
        assert_eq!(pool.release(&bogus), -1);
        assert_eq!(pool.release(&fb), 0);
        assert_eq!(pool.release(&fb), -1);
        // The idle buffer is reused, zeroed again.
        // SAFETY: as above.
        unsafe { first.0.write(7) };
        assert_eq!(pool.get(9_000, &mut fb), 0);
        assert_eq!((fb.data, fb.priv_), first);
        // SAFETY: as above.
        assert_eq!(unsafe { fb.data.read() }, 0);
        assert_eq!(pool.allocated, 1);
    }
}
