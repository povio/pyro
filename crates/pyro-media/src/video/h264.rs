//! H.264 through OpenH264 (Cisco's decoder, built from source by
//! `openh264-sys2`): length-prefixed samples become Annex B access units,
//! each tagged with its sample through the decoder's input timestamp, which
//! comes back on the picture (OpenH264 reorders B-frames itself).
use std::ptr::null_mut;

use openh264::decoder::Decoder as OpenH264;
use openh264_sys2::{
    DECODER_OPTION, DECODER_OPTION_END_OF_STREAM, DECODER_OPTION_ERROR_CON_IDC,
    DECODER_OPTION_NUM_OF_FRAMES_REMAINING_IN_BUFFER, ERROR_CON_DISABLE, ERROR_CON_SLICE_COPY, SBufferInfo, videoFormatI420,
    dsDataErrorConcealed, dsRefLost,
};

use super::yuv::{self, Matrix, Picture, Plane};
use super::{Decoded, Decoder};

pub(super) struct H264 {
    decoder: OpenH264,
    length_size: usize,
    packet_mode: bool,
    native_planes: bool,
    /// WebCodecs optimizeForLatency: release each picture at once instead of keeping the newest back,
    /// when the stream's SPS says it has no reordering.
    low_latency: bool,
    no_reorder: bool,
    /// WebCodecs: read each SPS (colour description, reordering depth).
    follow_sps: bool,
    /// The stream's SPS signals limited-range BT.709 (video_signal_type): its pictures keep their native
    /// planes and the frame reports that colour space, as Chrome does.
    vui_native: bool,
    /// The stream's SPS colour description (matrix, full range), as H.264 Annex E gives it: element
    /// playback converts a picture with them (Chrome), not with the size-based guess.
    vui_colour: Option<(Matrix, bool)>,
    parameter_sets: Vec<u8>,
    /// Annex B scratch.
    unit: Vec<u8>,
    /// A first access unit went through the decoder already.
    started: bool,
    /// The stream was entered at a recovery point: slice-copy concealment is on until the next IDR picture.
    concealing: bool,
}

impl H264 {
    pub(super) fn new(length_size: usize, parameter_sets: Vec<u8>) -> Option<H264> {
        let decoder = OpenH264::new().ok()?;
        let vui_colour = sps_colour(&parameter_sets);
        Some(H264 { decoder, length_size, packet_mode: false, native_planes: false, low_latency: false, no_reorder: false, follow_sps: false, vui_native: false, vui_colour, parameter_sets, unit: Vec::new(), started: false, concealing: false })
    }

    pub(super) fn packets(length_size: usize, parameter_sets: Vec<u8>, native_planes: bool, webcodecs: bool, low_latency: bool) -> Option<Self> {
        let mut decoder = Self::new(length_size, parameter_sets)?;
        decoder.packet_mode = true;
        decoder.native_planes = native_planes;
        decoder.follow_sps = webcodecs;
        decoder.low_latency = low_latency;
        Some(decoder)
    }

    fn take(
        &mut self,
        info: &SBufferInfo,
        dst: &[*mut u8; 3],
        want: &mut dyn FnMut(u64, u32, u32) -> bool,
        out: &mut Vec<Decoded>,
    ) {
        if info.iBufferStatus != 1 || dst.iter().any(|p| p.is_null()) {
            return;
        }
        let tag = info.uiOutYuvTimeStamp;
        // SAFETY: iBufferStatus == 1 identifies a completed system-memory picture.
        let buf = unsafe { info.UsrData.sSystemBuffer };
        let native = self.native_i420();
        let image =
            if want(tag, buf.iWidth as u32, buf.iHeight as u32) { convert(info, dst, self.packet_mode, native, self.vui_colour) } else { None };
        out.push(Decoded { tag, image, display_p3: None, native_yuv: None });
    }

    fn apply_sps(&mut self, nal: &[u8]) {
        let info = super::sps::parse(trim_zeros(nal));
        if let Some(colour) = info.and_then(sps_colour_of) {
            self.vui_colour = Some(colour);
        }
        if self.follow_sps {
            self.vui_native = info.is_some_and(|i| i.bt709_limited);
            self.no_reorder = info.is_some_and(|i| i.reorder.map_or(i.profile == 66, |n| n == 0));
        }
    }

    /// Reads the SPS NAL units of an Annex B access unit (WebCodecs only).
    fn scan_sps(&mut self, unit: &[u8]) {
        let mut at = 0;
        while let Some(start) = super::packet::find_start_code(&unit[at..]).map(|p| at + p + 3) {
            let end = super::packet::find_start_code(&unit[start..]).map_or(unit.len(), |p| start + p);
            let nal = &unit[start..end];
            if nal.first().is_some_and(|b| b & 0x1f == 7) {
                // Trailing zero bytes belong to the next start code, not the SPS.
                self.apply_sps(nal);
            }
            at = end;
        }
    }

    /// Sets OpenH264's error concealment level (`ERROR_CON_*`).
    fn set_concealment(&mut self, mut idc: DECODER_OPTION) {
        // SAFETY: the option is an int the decoder reads.
        unsafe {
            self.decoder.raw_api().set_option(DECODER_OPTION_ERROR_CON_IDC, (&raw mut idc).cast());
        }
    }

    fn remaining(&mut self) -> usize {
        let mut n: DECODER_OPTION = 0;
        // SAFETY: the option is an int the decoder writes.
        unsafe {
            self.decoder.raw_api().get_option(DECODER_OPTION_NUM_OF_FRAMES_REMAINING_IN_BUFFER, (&raw mut n).cast());
        }
        usize::try_from(n).unwrap_or(0)
    }
}

/// Whether an Annex B access unit has an IDR slice, and whether it has a recovery point SEI.
fn annex_b_random_access(unit: &[u8]) -> (bool, bool) {
    let (mut idr, mut recovery) = (false, false);
    let mut at = 0;
    while let Some(start) = super::packet::find_start_code(&unit[at..]).map(|p| at + p + 3) {
        let end = super::packet::find_start_code(&unit[start..]).map_or(unit.len(), |p| start + p);
        let nal = trim_zeros(&unit[start..end]);
        match nal.first().map(|b| b & 0x1f) {
            Some(5) => idr = true,
            Some(6) if super::packet::sei_recovery_point(nal) => recovery = true,
            _ => {}
        }
        at = end;
    }
    (idr, recovery)
}

/// The matrix and range of an SPS, when its VUI names a matrix this converter
/// knows (1: BT.709, 5/6: BT.601, 9: BT.2020).
fn sps_colour_of(info: super::sps::SpsInfo) -> Option<(Matrix, bool)> {
    let matrix = match info.matrix? {
        1 => Matrix::Bt709,
        5 | 6 => Matrix::Bt601,
        9 => Matrix::Bt2020,
        _ => return None,
    };
    Some((matrix, info.full_range))
}

/// The matrix and range of the first SPS of an Annex B parameter-set blob.
fn sps_colour(annex_b: &[u8]) -> Option<(Matrix, bool)> {
    let mut at = 0;
    while let Some(start) = super::packet::find_start_code(&annex_b[at..]).map(|p| at + p + 3) {
        let end = super::packet::find_start_code(&annex_b[start..]).map_or(annex_b.len(), |p| start + p);
        let nal = trim_zeros(&annex_b[start..end]);
        if nal.first().is_some_and(|b| b & 0x1f == 7) {
            return super::sps::parse(nal).and_then(sps_colour_of);
        }
        at = end;
    }
    None
}

fn trim_zeros(mut nal: &[u8]) -> &[u8] {
    while let [rest @ .., 0] = nal {
        nal = rest;
    }
    nal
}

fn convert(info: &SBufferInfo, dst: &[*mut u8; 3], packet_output: bool, native_planes: bool, vui_colour: Option<(Matrix, bool)>) -> Option<(u32, u32, Vec<u8>)> {
    // SAFETY: a ready buffer describes its system-memory planes.
    let buf = unsafe { info.UsrData.sSystemBuffer };
    if buf.iFormat != videoFormatI420 {
        return None;
    }
    let (w, h) = (usize::try_from(buf.iWidth).ok()?, usize::try_from(buf.iHeight).ok()?);
    let (ys, cs) = (usize::try_from(buf.iStride[0]).ok()?, usize::try_from(buf.iStride[1]).ok()?);
    let ch = h.div_ceil(2);
    // SAFETY: OpenH264's planes hold `stride * rows` bytes until the next call.
    let plane = |p: *mut u8, stride: usize, rows: usize| Plane {
        data: unsafe { std::slice::from_raw_parts(p as *const u8, stride * rows) },
        stride,
    };
    if native_planes {
        // The decoder owns padded rows until its next call. Retain the visible
        // samples only, in WebCodecs Y, U, V order, without an RGB conversion.
        let cw = w.div_ceil(2);
        if ys < w || cs < cw || w == 0 || h == 0 { return None; }
        let mut data = Vec::new();
        data.try_reserve_exact(w * h + 2 * cw * ch).ok()?;
        for (ptr, stride, rows, width) in [(dst[0], ys, h, w), (dst[1], cs, ch, cw), (dst[2], cs, ch, cw)] {
            for row in plane(ptr, stride, rows).data.chunks_exact(stride) {
                data.extend_from_slice(&row[..width]);
            }
        }
        return Some((w as u32, h as u32, data));
    }
    let picture = Picture {
        width: w,
        height: h,
        y: plane(dst[0], ys, h),
        uv: Some((plane(dst[1], cs, ch), plane(dst[2], cs, ch))),
        ss: (1, 1),
        depth: 8,
        // Follow the SPS's colour description when it has one, else the height-based guess.
        full_range: vui_colour.is_some_and(|(_, full)| full),
        matrix: vui_colour.map_or_else(|| Matrix::untagged(h as u32), |(matrix, _)| matrix),
    };
    // OpenH264's I420 output here exposes no frame VUI. Infer limited
    // range, BT.601 for SD / BT.709 for HD, and a BT.709 video transfer.
    let transfer = if packet_output { yuv::OutputTransfer::Bt709ToSrgb } else { yuv::OutputTransfer::Preserve };
    Some((w as u32, h as u32, yuv::to_rgba(&picture, transfer)))
}

impl Decoder for H264 {
    fn feed(
        &mut self,
        sample: &[u8],
        tag: u64,
        want: &mut dyn FnMut(u64, u32, u32) -> bool,
        out: &mut Vec<Decoded>,
    ) -> Result<(), String> {
        self.unit.clear();
        let mut idr = false;
        let mut recovery = false;
        let ps_len = self.parameter_sets.len();
        let need_sps = self.follow_sps || self.vui_colour.is_none();
        if self.length_size != 0 {
            self.unit.reserve(ps_len + sample.len() + 16);
            if ps_len != 0 {
                self.unit.extend_from_slice(&self.parameter_sets);
            }
            // Container samples use length-prefixed NAL units. Packet callers
            // validate framing before this step; Player retains its existing
            // tolerance for a partial final sample.
            let mut at = 0;
            while at + self.length_size <= sample.len() {
                let len = sample[at..at + self.length_size].iter().fold(0usize, |v, &b| (v << 8) | usize::from(b));
                at += self.length_size;
                let Some(nal) = sample.get(at..at + len) else { break };
                let nal_type = nal.first().map_or(0, |b| b & 0x1f);
                idr |= nal_type == 5;
                // A recovery point picture starts decoding like an IDR one: it needs the parameter sets.
                recovery |= nal_type == 6 && super::packet::sei_recovery_point(nal);
                if need_sps && nal_type == 7 {
                    self.apply_sps(nal);
                }
                self.unit.extend_from_slice(&[0, 0, 0, 1]);
                self.unit.extend_from_slice(nal);
                at += len;
            }
        } else if self.packet_mode && (!self.started || self.concealing) {
            (idr, recovery) = annex_b_random_access(sample);
        }
        // A recovery point is a random access point (H.264 7.4.1.2.4; Chrome treats it as a key frame, WPT
        // videoDecoder-h264-sei), but OpenH264 refuses to start on a non-IDR picture while it conceals nothing
        // (dsRefLost, UpdateAccessUnit) and holds output back until a complete IDR picture (`bFreezeOutput`).
        // Slice-copy concealment lifts both; it stays on, like the pictures before the recovery completes, until
        // the next IDR picture, so that later errors are errors again.
        if self.packet_mode {
            if self.concealing && idr {
                self.set_concealment(ERROR_CON_DISABLE);
                self.concealing = false;
            } else if !self.started && recovery && !idr {
                self.set_concealment(ERROR_CON_SLICE_COPY);
                self.concealing = true;
            }
        }
        let mut dst = [null_mut::<u8>(); 3];
        let mut info = SBufferInfo { uiInBsTimeStamp: tag, ..Default::default() };
        if self.length_size == 0 && need_sps {
            self.scan_sps(sample);
        }
        let unit = if self.length_size == 0 {
            sample
        } else if idr || recovery {
            &self.unit
        } else {
            &self.unit[ps_len..]
        };
        // SAFETY: the decoder reads `unit` and writes plane pointers and info.
        let state = unsafe {
            self.decoder.raw_api().decode_frame_no_delay(unit.as_ptr(), unit.len() as i32, dst.as_mut_ptr(), &mut info)
        };
        // Media elements may show a concealed picture. WebCodecs reports
        // a bitstream decoding error instead.
        self.started = true;
        let tolerated = if self.concealing { dsRefLost | dsDataErrorConcealed } else { 0 };
        if self.packet_mode && state & !(openh264_sys2::dsFramePending | tolerated) != 0 {
            return Err(format!("H.264 decode error {state}"));
        }
        self.take(&info, &dst, want, out);
        if self.packet_mode && self.low_latency && self.no_reorder {
            // OpenH264 keeps the newest picture back until the next one arrives. A stream without
            // reordering can release it now (WebCodecs optimizeForLatency).
            let mut dst = [null_mut::<u8>(); 3];
            let mut info = SBufferInfo::default();
            // SAFETY: as in `finish`; a decode call has just marked the stream end for the flush.
            unsafe { self.decoder.raw_api().flush_frame(dst.as_mut_ptr(), &mut info) };
            self.take(&info, &dst, want, out);
        }
        Ok(())
    }

    fn native_i420(&self) -> bool {
        self.native_planes || self.vui_native
    }

    fn finish(&mut self, want: &mut dyn FnMut(u64, u32, u32) -> bool, out: &mut Vec<Decoded>) -> Result<(), String> {
        let mut end: DECODER_OPTION = 1;
        // SAFETY: the option is an int the decoder reads.
        unsafe {
            self.decoder.raw_api().set_option(DECODER_OPTION_END_OF_STREAM, (&raw mut end).cast());
        }
        for _ in 0..self.remaining().max(1) {
            let mut dst = [null_mut::<u8>(); 3];
            let mut info = SBufferInfo::default();
            // SAFETY: as in `feed`.
            unsafe { self.decoder.raw_api().flush_frame(dst.as_mut_ptr(), &mut info) };
            self.take(&info, &dst, want, out);
        }
        Ok(())
    }
}
