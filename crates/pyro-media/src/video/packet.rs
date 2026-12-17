//! Packet input for WebCodecs. The caller owns the timestamp/duration map and
//! gives each access unit a tag so reordered output keeps its input metadata.
use super::{Decoded, Decoder};

const MAX_PACKET_BYTES: usize = 16 << 20;
const MAX_CONFIG_BYTES: usize = 1 << 20;
const MAX_UNITS: usize = 4096;
const MAX_PICTURE_PIXELS: u32 = 4096 * 2304;
const MAX_OUTPUT_PIXELS: u64 = 32 << 20;

#[derive(Clone, Debug)]
pub struct PacketConfig(Format);

#[derive(Clone, Debug)]
enum Format {
    Av1(Option<Av1Color>),
    Avc { length_size: usize, parameter_sets: Vec<u8>, limited_bt709: bool, webcodecs: bool, low_latency: bool },
    /// VP8 or VP9 (libvpx); `color`: what a `vp09` string with a colour description declares.
    Vpx { vp9: bool, color: Option<Av1Color>, limited_bt709: bool, webcodecs: bool },
}

/// Explicit SDR codec parameters used when the AV1 sequence (or a VP9 frame header) leaves a
/// transfer or matrix unspecified. A signaled bitstream value takes precedence.
#[derive(Clone, Copy, Debug)]
pub(super) struct Av1Color {
    pub srgb_transfer: bool,
    pub bt709_matrix: bool,
}

pub enum PacketPixels {
    Rgba(Vec<u8>),
    I420LimitedBt709(Vec<u8>),
    YuvLimitedBt709 { format: &'static str, data: Vec<u8> },
}

pub struct PacketFrame {
    pub tag: u64,
    pub width: u32,
    pub height: u32,
    pub pixels: PacketPixels,
}

pub struct PacketDecoder {
    config: PacketConfig,
    backend: Option<Box<dyn Decoder>>,
}

fn decimal(field: &str, digits: usize) -> Option<u8> {
    if field.len() != digits || !field.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    field.parse().ok()
}

// AV1 codec parameter syntax. This bounded path supports Main profile
// 8- and 10-bit streams, including monochrome and subsampled 4:2:0.
fn av1_codec(codec: &str) -> Option<Format> {
    let mut fields = codec.strip_prefix("av01.")?.split('.');
    if fields.next()? != "0" {
        return None;
    }
    let level_tier = fields.next()?;
    let bytes = level_tier.as_bytes();
    if bytes.len() != 3 || !bytes[..2].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let level = decimal(&level_tier[..2], 2)?;
    if level > 23 || !matches!(bytes[2], b'M' | b'H') || (bytes[2] == b'H' && level < 8) {
        return None;
    }
    if !matches!(fields.next()?, "08" | "10") {
        return None;
    }
    let color = if let Some(mono) = fields.next() {
        if !matches!(mono, "0" | "1") || !matches!(fields.next()?, "110" | "111" | "112") {
            return None;
        }
        // The packet output is sRGB. Only advertise declared primaries
        // matching sRGB, transfer curves we convert, and supported matrices.
        if fields.next()? != "01" {
            return None;
        }
        let srgb_transfer = match fields.next()? {
            "01" => false,
            "13" => true,
            _ => return None,
        };
        let bt709_matrix = match fields.next()? {
            "01" => true,
            "05" | "06" => false,
            _ => return None,
        };
        if !matches!(fields.next()?, "0" | "1") || fields.next().is_some() {
            return None;
        }
        Some(Av1Color { srgb_transfer, bt709_matrix })
    } else {
        None
    };
    Some(Format::Av1(color))
}

// VP9 codec parameter syntax (VP Codec ISO Media File Format Binding): vp09.PP.LL.DD[.CC[.cp.tc.mc.FF]]. Chrome 158's
// WebCodecs (measured with isConfigSupported over about 100 strings) takes decimal fields of one to three digits, the
// first three required and every later one optional from the end, a profile 0 to 3, a level of the VP9 level table, a bit
// depth of 8, 10 or 12, chroma 0 to 3 and a full-range flag of 0 or 1. No whitespace, no case folding, no trailing field
// after the ninth. One departure from Chrome: the binding's profile pairing is enforced (profiles 0 and 1 are 8-bit, 2 and
// 3 are 10 or 12-bit, profiles 0 and 2 have chroma 0 or 1, profiles 1 and 3 chroma 2 or 3 when it is given), as WPT's
// webcodecs/vp9-codec-string-profile-constraints expects: Chrome answers "supported" for those inconsistent strings and
// fails that page, which passed here before VP9 was supported at all.
fn vp09_codec(rest: &str) -> Option<Format> {
    let number = |field: Option<&str>| -> Option<Option<u32>> {
        match field {
            None => Some(None),
            Some(f) if (1..=3).contains(&f.len()) && f.bytes().all(|b| b.is_ascii_digit()) => Some(f.parse().ok()),
            Some(_) => None,
        }
    };
    let mut fields = rest.split('.');
    let profile = number(fields.next())??;
    let level = number(fields.next())??;
    let depth = number(fields.next())??;
    if profile > 3 || !matches!(level, 10 | 11 | 20 | 21 | 30 | 31 | 40 | 41 | 50 | 51 | 52 | 60 | 61 | 62) {
        return None;
    }
    if !(if profile < 2 { depth == 8 } else { matches!(depth, 10 | 12) }) {
        return None;
    }
    let chroma = number(fields.next())?;
    let primaries = number(fields.next())?;
    let transfer = number(fields.next())?;
    let matrix = number(fields.next())?;
    let range = number(fields.next())?;
    if fields.next().is_some() || chroma.is_some_and(|c| c > 3) || range.is_some_and(|r| r > 1) {
        return None;
    }
    if chroma.is_some_and(|c| if profile % 2 == 0 { c > 1 } else { c < 2 }) {
        return None;
    }
    // The output is SDR RGB, so a string that declares HDR or wide-gamut colour is not supported (as for AV1, where Chrome
    // says yes and we say no): primaries BT.709, unspecified, BT.470BG or SMPTE 170M, transfer BT.709, unspecified, BT.601
    // or sRGB, matrix BT.709, unspecified, BT.470BG or SMPTE 170M.
    if !primaries.is_none_or(|p| matches!(p, 1 | 2 | 5 | 6))
        || !transfer.is_none_or(|t| matches!(t, 1 | 2 | 6 | 13))
        || !matrix.is_none_or(|m| matches!(m, 1 | 2 | 5 | 6))
    {
        return None;
    }
    // The matrix a stream that does not say takes: BT.709 (Chrome), BT.601 only when the string says so.
    let color = matrix.map(|m| Av1Color { srgb_transfer: transfer == Some(13), bt709_matrix: matches!(m, 1 | 2) });
    Some(Format::Vpx { vp9: true, color, limited_bt709: false, webcodecs: false })
}

impl PacketConfig {
    /// Returns the supported configuration for an AV1 low-overhead temporal
    /// unit, VP8 or VP9 packet, or H.264 access unit. Without an AVC description, chunks use
    /// Annex B start codes. AV1 carries its sequence header in the stream.
    pub fn parse(codec: &str, description: Option<&[u8]>) -> Option<Self> {
        if codec.starts_with("av01.") {
            return av1_codec(codec).filter(|_| super::AV1).map(Self);
        }
        if matches!(codec, "vp8" | "vp8.0") {
            return super::VPX.then_some(Self(Format::Vpx { vp9: false, color: None, limited_bt709: false, webcodecs: false }));
        }
        if let Some(rest) = codec.strip_prefix("vp09.") {
            return vp09_codec(rest).filter(|_| super::VPX).map(Self);
        }
        let hex = codec.strip_prefix("avc1.").or_else(|| codec.strip_prefix("avc3."))?;
        if !super::H264 || hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let profile = u8::from_str_radix(&hex[..2], 16).ok()?;
        let level = u8::from_str_radix(&hex[4..], 16).ok()?;
        // The level only bounds resource use; OpenH264 decodes the stream by
        // its SPS whatever level_idc says, and Chrome accepts every non-zero
        // level_idc (WPT's MSE helpers probe avc1.4D4001).
        if !matches!(profile, 66 | 77 | 100) || level == 0 {
            return None;
        }
        let (length_size, parameter_sets) = match description {
            None => (0, Vec::new()),
            Some(config) => {
                if config.len() > MAX_CONFIG_BYTES || config.first() != Some(&1) {
                    return None;
                }
                let (size, sets) = super::demux::avc_config(config)?;
                if size == 3 {
                    return None;
                }
                (size, sets)
            }
        };
        Some(Self(Format::Avc { length_size, parameter_sets, limited_bt709: false, webcodecs: false, low_latency: false }))
    }

    /// Keep native AVC planes for an explicit limited-range BT.709 override.
    pub fn with_limited_bt709(mut self) -> Option<Self> {
        match &mut self.0 {
            Format::Avc { limited_bt709, .. } => *limited_bt709 = true,
            Format::Vpx { color, limited_bt709, .. } => {
                *limited_bt709 = true;
                if color.is_none() {
                    *color = Some(Av1Color { srgb_transfer: false, bt709_matrix: true });
                }
            }
            Format::Av1(color) => {
                if color.is_none() {
                    *color = Some(Av1Color { srgb_transfer: false, bt709_matrix: true });
                }
            }
        }
        Some(self)
    }

    /// WebCodecs output rules for H.264 and VPX: a stream whose bitstream or config signals
    /// limited-range BT.709 keeps its native planes and the frame reports that colour space;
    /// with `low_latency` (`optimizeForLatency`) an H.264 stream without reordering is output
    /// picture by picture. Media Source decoding does not use this.
    pub fn for_webcodecs(mut self, low_latency: bool) -> Self {
        match &mut self.0 {
            Format::Avc { webcodecs, low_latency: latency, .. } => {
                *webcodecs = true;
                *latency = low_latency;
            }
            Format::Vpx { webcodecs, .. } => {
                *webcodecs = true;
            }
            Format::Av1(_) => {}
        }
        self
    }

    fn limited_bt709(&self) -> bool {
        matches!(&self.0, Format::Avc { limited_bt709: true, .. })
    }

    fn backend(&self) -> Option<Box<dyn Decoder>> {
        match &self.0 {
            #[cfg(feature = "av1")]
            Format::Av1(color) => Some(Box::new(super::av1::Av1::open(Some(MAX_PICTURE_PIXELS), *color)?)),
            #[cfg(feature = "h264")]
            Format::Avc { length_size, parameter_sets, limited_bt709, webcodecs, low_latency } => {
                Some(Box::new(super::h264::H264::packets(*length_size, parameter_sets.clone(), *limited_bt709, *webcodecs, *low_latency)?))
            }
            #[cfg(feature = "vpx")]
            Format::Vpx { vp9, color, limited_bt709, webcodecs } => {
                Some(Box::new(super::vpx::Vpx::new_webcodecs(*vp9, u64::from(MAX_PICTURE_PIXELS), *color, *limited_bt709, *webcodecs)?))
            }
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    pub fn decoder(&self) -> Option<PacketDecoder> {
        Some(PacketDecoder { config: self.clone(), backend: Some(self.backend()?) })
    }

    /// True when the access unit can start decoding from this configuration.
    pub fn is_key(&self, data: &[u8]) -> bool {
        self.inspect(data) == Some(true)
    }

    fn inspect(&self, data: &[u8]) -> Option<bool> {
        if data.is_empty() || data.len() > MAX_PACKET_BYTES {
            return None;
        }
        match &self.0 {
            Format::Av1(_) => av1_unit(data),
            #[cfg(feature = "vpx")]
            Format::Vpx { vp9, .. } => {
                if *vp9 {
                    super::vpx::vp9_is_key(data)
                } else {
                    super::vpx::vp8_is_key(data)
                }
            }
            #[cfg(not(feature = "vpx"))]
            Format::Vpx { .. } => None,
            Format::Avc { length_size, parameter_sets, .. } => {
                let mut first_vcl_is_key = None;
                let mut sps = !parameter_sets.is_empty();
                let mut pps = !parameter_sets.is_empty();
                let mut recovery = false;
                let mut visit = |nal: &[u8]| {
                    let header = *nal.first()?;
                    if header & 0x80 != 0 {
                        return None;
                    }
                    match header & 0x1f {
                        // A recovery point SEI before the first slice makes a non-IDR picture a random
                        // access point (Chrome, WPT videoDecoder-h264-sei).
                        1..=5 if first_vcl_is_key.is_none() => {
                            first_vcl_is_key = Some((header & 0x1f == 5 || recovery) && sps && pps)
                        }
                        6 => recovery |= sei_recovery_point(nal),
                        7 => sps = true,
                        8 => pps = true,
                        _ => {}
                    }
                    Some(())
                };
                if *length_size == 0 {
                    annex_b(data, &mut visit)?;
                } else {
                    let mut rest = data;
                    for _ in 0..MAX_UNITS {
                        let (prefix, sample) = rest.split_at_checked(*length_size)?;
                        let len = prefix.iter().fold(0usize, |v, &b| (v << 8) | b as usize);
                        let (nal, tail) = sample.split_at_checked(len)?;
                        visit(nal)?;
                        rest = tail;
                        if rest.is_empty() {
                            break;
                        }
                    }
                    if !rest.is_empty() {
                        return None;
                    }
                }
                Some(first_vcl_is_key == Some(true))
            }
        }
    }
}

/// True when an SEI NAL unit (header byte included) carries a recovery point message
/// (payloadType 6, ISO/IEC 14496-10 7.3.2.3.1). Malformed lengths read as "no".
pub(super) fn sei_recovery_point(nal: &[u8]) -> bool {
    // The payload type and size bytes are RBSP bytes: the emulation prevention bytes (00 00 03) of the NAL unit
    // are not part of them (7.4.1), or one in the first bytes shifts every later read.
    let rbsp = remove_emulation_prevention(nal.get(1..).unwrap_or_default());
    let mut rest = &rbsp[..];
    // The last byte of the RBSP is the trailing-bits 0x80.
    while rest.len() > 1 {
        let mut kind = 0usize;
        let mut size = 0usize;
        for value in [&mut kind, &mut size] {
            loop {
                let Some((&b, tail)) = rest.split_first() else { return false };
                rest = tail;
                *value += usize::from(b);
                if b != 0xff {
                    break;
                }
            }
        }
        if kind == 6 {
            return true;
        }
        let Some(tail) = rest.get(size..) else { return false };
        rest = tail;
    }
    false
}

/// A NAL unit's payload without its emulation prevention bytes: the 03 of every 00 00 03.
fn remove_emulation_prevention(data: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if !data.windows(3).any(|w| w == [0, 0, 3]) {
        return std::borrow::Cow::Borrowed(data);
    }
    let mut out = Vec::with_capacity(data.len());
    let mut zeros = 0;
    for &b in data {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    std::borrow::Cow::Owned(out)
}

/// Fast Annex B 3-byte start code `[0, 0, 1]` search using 16-byte NEON (or 8-byte SWAR).
pub(super) fn find_start_code(data: &[u8]) -> Option<usize> {
    if data.len() < 3 {
        return None;
    }
    let mut pos = 2usize;
    let len = data.len();
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        let ptr = data.as_ptr();
        // SAFETY: `pos + 16 <= len` keeps the 16-byte load in bounds; `pos >= 2` keeps `pos - 2` in bounds.
        unsafe {
            let ones = vdupq_n_u8(1);
            while pos + 16 <= len {
                let v = vld1q_u8(ptr.add(pos));
                let eq = vceqq_u8(v, ones);
                if vmaxvq_u8(eq) != 0 {
                    for j in 0..16 {
                        let idx = pos + j;
                        if *ptr.add(idx) == 1 && *ptr.add(idx - 1) == 0 && *ptr.add(idx - 2) == 0 {
                            return Some(idx - 2);
                        }
                    }
                }
                pos += 16;
            }
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        const ONES: u64 = 0x0101_0101_0101_0101;
        const HIGHS: u64 = 0x8080_8080_8080_8080;
        while pos + 8 <= len {
            let word = u64::from_ne_bytes(data[pos..pos + 8].try_into().unwrap());
            let x = word ^ ONES;
            if x.wrapping_sub(ONES) & !x & HIGHS != 0 {
                for j in 0..8 {
                    let idx = pos + j;
                    if data[idx] == 1 && data[idx - 1] == 0 && data[idx - 2] == 0 {
                        return Some(idx - 2);
                    }
                }
            }
            pos += 8;
        }
    }
    while pos < len {
        if data[pos] == 1 && data[pos - 1] == 0 && data[pos - 2] == 0 {
            return Some(pos - 2);
        }
        pos += 1;
    }
    None
}

// ISO/IEC 14496-10 Annex B: the three-byte start-code prefix may be
// preceded by zero bytes (including the zero_byte of a four-byte prefix).
fn annex_b(mut data: &[u8], visit: &mut impl FnMut(&[u8]) -> Option<()>) -> Option<()> {
    let first = find_start_code(data)?;
    if data[..first].iter().any(|&b| b != 0) {
        return None;
    }
    data = &data[first + 3..];
    for _ in 0..MAX_UNITS {
        let Some(next) = find_start_code(data) else { return visit(data) };
        visit(&data[..next])?;
        data = &data[next + 3..];
    }
    None
}

// AV1 low-overhead OBU ordering: a random-access temporal unit contains
// a sequence header followed by a KEY_FRAME, including reduced still headers.
fn av1_unit(mut data: &[u8]) -> Option<bool> {
    let mut sequence = None;
    let mut first_frame_key = None;
    for _ in 0..MAX_UNITS {
        let (&header, mut payload) = data.split_first()?;
        if header & 0x81 != 0 {
            return None;
        }
        if header & 4 != 0 {
            payload = payload.get(1..)?;
        }
        let (obu, rest) = if header & 2 == 0 {
            (payload, &[][..])
        } else {
            let mut length = 0u64;
            let mut length_bytes = 0;
            for &b in payload.iter().take(8) {
                length |= u64::from(b & 127) << (7 * length_bytes);
                length_bytes += 1;
                if b & 128 == 0 {
                    break;
                }
            }
            if length_bytes == 0 || payload[length_bytes - 1] & 128 != 0 {
                return None;
            }
            payload[length_bytes..].split_at_checked(usize::try_from(length).ok()?)?
        };
        match (header >> 3) & 15 {
            1 => sequence = Some(*obu.first()? & 8 != 0),
            3 | 6 if first_frame_key.is_none() => {
                // Non-reduced header: show_existing_frame=0, frame_type=KEY_FRAME,
                // show_frame=1. Reduced still pictures imply these values.
                let first = *obu.first()?;
                first_frame_key = Some(sequence.is_some_and(|reduced| reduced || first & 0xf0 == 0x10));
            }
            _ => {}
        }
        data = rest;
        if data.is_empty() {
            return Some(first_frame_key == Some(true));
        }
    }
    None
}

impl PacketDecoder {
    pub fn decode(&mut self, data: &[u8], tag: u64) -> Result<Vec<PacketFrame>, String> {
        self.config.inspect(data).ok_or("Unsupported video access unit framing")?;
        if self.backend.is_none() {
            self.backend = self.config.backend();
        }
        let backend = self.backend.as_mut().ok_or("Could not start video decoder")?;
        let decoded = collect(|want, out| backend.feed(data, tag, want, out))?;
        packet_frames(self.config.limited_bt709() || backend.native_i420(), decoded)
    }

    /// Decodes `data` into the codec state, converting and returning only pictures whose tag
    /// satisfies `want_tag`. Intermediate reference pictures skip YUV->RGBA conversion completely.
    pub fn decode_matching(
        &mut self,
        data: &[u8],
        tag: u64,
        mut want_tag: impl FnMut(u64) -> bool,
    ) -> Result<Vec<PacketFrame>, String> {
        self.config.inspect(data).ok_or("Unsupported video access unit framing")?;
        if self.backend.is_none() {
            self.backend = self.config.backend();
        }
        let backend = self.backend.as_mut().ok_or("Could not start video decoder")?;
        let decoded = collect_matching(|want, out| backend.feed(data, tag, want, out), &mut want_tag)?;
        packet_frames_filtered(self.config.limited_bt709() || backend.native_i420(), decoded)
    }

    /// Decodes `data` to advance reference-frame state without converting any output picture.
    pub fn decode_discard(&mut self, data: &[u8], tag: u64) -> Result<(), String> {
        let _ = self.decode_matching(data, tag, |_| false)?;
        Ok(())
    }

    /// What the decoder did so far (VP8/VP9 only), for tests: packets that reached libvpx and packets refused before it.
    pub fn counters(&self) -> Option<super::DecodeCounters> {
        self.backend.as_ref()?.counters()
    }

    /// Drains delayed pictures in display order. A subsequent decode opens a
    /// fresh codec context; the caller must supply a key access unit first.
    pub fn flush(&mut self) -> Result<Vec<PacketFrame>, String> {
        let Some(mut backend) = self.backend.take() else { return Ok(Vec::new()) };
        let decoded = collect(|want, out| backend.finish(want, out))?;
        packet_frames(self.config.limited_bt709() || backend.native_i420(), decoded)
    }

    /// Drains delayed pictures, converting and returning only those matching `want_tag`.
    pub fn flush_matching(&mut self, mut want_tag: impl FnMut(u64) -> bool) -> Result<Vec<PacketFrame>, String> {
        let Some(mut backend) = self.backend.take() else { return Ok(Vec::new()) };
        let decoded = collect_matching(|want, out| backend.finish(want, out), &mut want_tag)?;
        packet_frames_filtered(self.config.limited_bt709() || backend.native_i420(), decoded)
    }
}

fn collect(
    run: impl FnOnce(&mut dyn FnMut(u64, u32, u32) -> bool, &mut Vec<Decoded>) -> Result<(), String>,
) -> Result<Vec<Decoded>, String> {
    let mut remaining = MAX_OUTPUT_PIXELS;
    let mut out = Vec::new();
    run(
        &mut |_, width, height| {
            let pixels = u64::from(width) * u64::from(height);
            if pixels == 0 || pixels > u64::from(MAX_PICTURE_PIXELS) || pixels > remaining {
                return false;
            }
            remaining -= pixels;
            true
        },
        &mut out,
    )?;
    Ok(out)
}

fn collect_matching(
    run: impl FnOnce(&mut dyn FnMut(u64, u32, u32) -> bool, &mut Vec<Decoded>) -> Result<(), String>,
    want_tag: &mut dyn FnMut(u64) -> bool,
) -> Result<Vec<Decoded>, String> {
    let mut remaining = MAX_OUTPUT_PIXELS;
    let mut out = Vec::new();
    run(
        &mut |tag, width, height| {
            if !want_tag(tag) {
                return false;
            }
            let pixels = u64::from(width) * u64::from(height);
            if pixels == 0 || pixels > u64::from(MAX_PICTURE_PIXELS) || pixels > remaining {
                return false;
            }
            remaining -= pixels;
            true
        },
        &mut out,
    )?;
    Ok(out)
}

fn packet_frames_filtered(native: bool, decoded: Vec<Decoded>) -> Result<Vec<PacketFrame>, String> {
    let mut out = Vec::new();
    for frame in decoded {
        let Some((width, height, bytes)) = frame.image else { continue };
        let pixels = match frame.native_yuv {
            Some("I420") => PacketPixels::I420LimitedBt709(bytes),
            Some(format) => PacketPixels::YuvLimitedBt709 { format, data: bytes },
            None if native => PacketPixels::I420LimitedBt709(bytes),
            None => PacketPixels::Rgba(bytes),
        };
        out.push(PacketFrame { tag: frame.tag, width, height, pixels });
    }
    Ok(out)
}

/// `native`: the decoder kept limited-range BT.709 I420 planes instead of converting to RGBA.
fn packet_frames(native: bool, decoded: Vec<Decoded>) -> Result<Vec<PacketFrame>, String> {
    decoded
        .into_iter()
        .map(|frame| {
            let (width, height, bytes) = frame.image.ok_or("Unsupported video picture or output size")?;
            let pixels = match frame.native_yuv {
                Some("I420") => PacketPixels::I420LimitedBt709(bytes),
                Some(format) => PacketPixels::YuvLimitedBt709 { format, data: bytes },
                None if native => PacketPixels::I420LimitedBt709(bytes),
                None => PacketPixels::Rgba(bytes),
            };
            Ok(PacketFrame { tag: frame.tag, width, height, pixels })
        })
        .collect()
}
