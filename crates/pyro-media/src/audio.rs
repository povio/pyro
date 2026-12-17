//! Whole-file audio decoding for Web Audio's `decodeAudioData`: any
//! container and codec Chrome decodes there (WAV, MP3, AAC/M4A, Ogg Vorbis,
//! Opus in Ogg/WebM/MP4, FLAC, plus AIFF, CAF, ALAC) to planar `f32`, and
//! the resampling to the context's rate that the API asks for.
pub mod encode;
pub mod packet;

use std::io::Cursor;
use std::sync::{Arc, LazyLock, Mutex};

use symphonia::core::audio::{Audio, GenericAudioBufferRef};
use symphonia::core::codecs::audio::well_known::CODEC_ID_OPUS;
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

/// Decoded audio: planar channels at `sample_rate`.
#[derive(Debug, Clone)]
pub struct Decoded {
    pub sample_rate: u32,
    pub channels: Vec<Vec<f32>>,
}

impl Decoded {
    /// Frames per channel.
    pub fn len(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Most channels Web Audio buffers hold.
pub const MAX_CHANNELS: usize = 32;
/// Decoded frames past which decoding stops (about 6 h at 48 kHz): a
/// pathological file cannot exhaust memory.
const MAX_FRAMES: usize = 1 << 30;

/// Decodes the first audio track of `bytes`, whatever the container.
pub fn decode(bytes: &[u8]) -> Result<Decoded, String> {
    let source = MediaSourceStream::new(Box::new(Cursor::new(bytes.to_vec())), Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(&Hint::new(), source, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| format!("unrecognized audio data: {e}"))?;
    let track = format.default_track(TrackType::Audio).ok_or("no audio track")?;
    let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or("no audio track")?.clone();
    let track_id = track.id;
    // The Opus pre-skip, from OpusHead when the container has no delay.
    let delay = track.delay.map(|d| d as usize).or_else(|| {
        let head = params.extra_data.as_deref()?;
        (head.starts_with(b"OpusHead") && head.len() >= 12)
            .then(|| usize::from(u16::from_le_bytes([head[10], head[11]])))
    });
    let delay = delay.unwrap_or(0);
    let frames = track.num_frames.and_then(|n| usize::try_from(n).ok());
    let mut out = Channels::default();
    if let (Some(ch), Some(n)) = (params.channels.as_ref().map(|c| c.count()), frames) {
        if ch > 0 && n > 0 {
            out.reserve(ch, n.min(1 << 24));
        }
    }
    if params.codec == CODEC_ID_OPUS {
        let mut opus = Opus::new(&params)?;
        let mut trimmed = false;
        while let Some(packet) = format.next_packet().map_err(|e| e.to_string())? {
            if packet.track_id != track_id {
                continue;
            }
            trimmed |= packet.trim_start.get() > 0;
            let frames = opus.decode(&packet.data)?;
            let start = (packet.trim_start.get() as usize).min(frames);
            let end = frames.saturating_sub(packet.trim_end.get() as usize).max(start);
            out.push_interleaved(&opus.pcm[start * opus.channels..end * opus.channels], opus.channels);
            if out.len() > MAX_FRAMES {
                break;
            }
        }
        // Containers that do not trim the pre-skip on packets (WebM, MP4).
        if !trimmed && delay > 0 {
            out.skip(delay);
        }
        return out.finish(48_000);
    }
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|e| format!("unsupported audio codec: {e}"))?;
    let mut rate = params.sample_rate.unwrap_or(0);
    let mut planes: Vec<Vec<f32>> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            // A truncated file decodes up to where it ends.
            Err(Error::IoError(_)) if !out.is_empty() => break,
            Err(e) => return Err(e.to_string()),
        };
        if packet.track_id != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(buffer) => {
                rate = buffer.spec().rate();
                match buffer {
                    GenericAudioBufferRef::F32(buf) => {
                        out.push_f32_planes(buf);
                    }
                    other => {
                        other.copy_to_vecs_planar::<f32>(&mut planes);
                        out.push_planes(&planes);
                    }
                }
            }
            // A damaged packet is skipped, as Chrome's FFmpeg does.
            Err(Error::DecodeError(_)) => {}
            Err(Error::IoError(_)) => break,
            Err(e) => return Err(e.to_string()),
        }
        if out.len() > MAX_FRAMES {
            break;
        }
    }
    // A container that knows its length (Ogg granule positions) trims the
    // padding of the last packet.
    if let Some(n) = frames.filter(|&n| n > 0 && n < out.len()) {
        out.truncate(n);
    }
    out.finish(rate)
}

#[derive(Default)]
struct Channels(Vec<Vec<f32>>);

impl Channels {
    fn len(&self) -> usize {
        self.0.first().map_or(0, Vec::len)
    }
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn reserve(&mut self, count: usize, frames: usize) {
        let count = count.min(MAX_CHANNELS);
        while self.0.len() < count {
            self.0.push(Vec::with_capacity(frames));
        }
    }
    fn ensure(&mut self, count: usize) {
        let len = self.len();
        while self.0.len() < count.min(MAX_CHANNELS) {
            self.0.push(vec![0.0; len]);
        }
    }
    fn push_f32_planes(&mut self, buf: &symphonia::core::audio::AudioBuffer<f32>) {
        let count = buf.num_planes();
        let frames = buf.samples_planar();
        self.ensure(count);
        for (i, channel) in self.0.iter_mut().enumerate() {
            if let Some(p) = buf.plane(i) {
                channel.extend_from_slice(p);
                if p.len() < frames {
                    channel.resize(channel.len() + frames - p.len(), 0.0);
                }
            } else {
                channel.resize(channel.len() + frames, 0.0);
            }
        }
    }
    fn push_planes(&mut self, planes: &[Vec<f32>]) {
        self.ensure(planes.len());
        let frames = planes.iter().map(Vec::len).max().unwrap_or(0);
        for (i, channel) in self.0.iter_mut().enumerate() {
            match planes.get(i) {
                Some(p) => {
                    channel.extend_from_slice(p);
                    if p.len() < frames {
                        channel.resize(channel.len() + frames - p.len(), 0.0);
                    }
                }
                None => channel.resize(channel.len() + frames, 0.0),
            }
        }
    }
    fn push_interleaved(&mut self, pcm: &[f32], channels: usize) {
        if channels == 0 {
            return;
        }
        let frames = pcm.len() / channels;
        if frames == 0 {
            return;
        }
        self.ensure(channels);
        if channels == 1 && self.0.len() == 1 {
            self.0[0].extend_from_slice(&pcm[..frames]);
            return;
        }
        if channels == 2 && self.0.len() == 2 {
            let (left, right) = self.0.split_at_mut(1);
            let ch0 = &mut left[0];
            let ch1 = &mut right[0];
            ch0.reserve(frames);
            ch1.reserve(frames);
            let mut i = 0;
            #[cfg(target_arch = "aarch64")]
            {
                use std::arch::aarch64::*;
                let old_len = ch0.len();
                let vec_frames = frames & !3;
                if vec_frames > 0 {
                    // SAFETY: `ch0` and `ch1` have reserved `frames` additional elements, and
                    // `i + 4 <= vec_frames <= frames` keeps `2 * (i + 4) <= pcm.len()` in bounds.
                    unsafe {
                        let dst0 = ch0.as_mut_ptr().add(old_len);
                        let dst1 = ch1.as_mut_ptr().add(old_len);
                        let src = pcm.as_ptr();
                        while i < vec_frames {
                            let lr = vld2q_f32(src.add(i * 2));
                            vst1q_f32(dst0.add(i), lr.0);
                            vst1q_f32(dst1.add(i), lr.1);
                            i += 4;
                        }
                        ch0.set_len(old_len + vec_frames);
                        ch1.set_len(old_len + vec_frames);
                    }
                }
            }
            for pair in pcm[i * 2..frames * 2].chunks_exact(2) {
                ch0.push(pair[0]);
                ch1.push(pair[1]);
            }
            return;
        }
        for channel in &mut self.0 {
            channel.reserve(frames);
        }
        for frame in pcm.chunks_exact(channels) {
            for (c, channel) in self.0.iter_mut().enumerate() {
                channel.push(frame.get(c).copied().unwrap_or(0.0));
            }
        }
    }
    fn truncate(&mut self, frames: usize) {
        for c in &mut self.0 {
            c.truncate(frames);
        }
    }
    fn skip(&mut self, frames: usize) {
        for c in &mut self.0 {
            c.drain(..frames.min(c.len()));
        }
    }
    fn finish(self, sample_rate: u32) -> Result<Decoded, String> {
        if self.is_empty() || sample_rate == 0 {
            return Err("no audio decoded".into());
        }
        Ok(Decoded { sample_rate, channels: self.0 })
    }
}

/// Opus packets (any container) through `opus-decoder`, at 48 kHz.
struct Opus {
    decoder: opus_pure::OpusDecoder,
    channels: usize,
    pcm: Vec<f32>,
}

impl Opus {
    fn new(params: &AudioCodecParameters) -> Result<Opus, String> {
        let channels = params.channels.as_ref().map_or(2, |c| c.count()).max(1);
        if channels > 2 {
            return Err("multichannel Opus is not supported".into());
        }
        let decoder = opus_pure::OpusDecoder::new(48_000, channels).map_err(|e| format!("{e:?}"))?;
        // 120 ms at 48 kHz is the longest Opus packet.
        Ok(Opus { decoder, channels, pcm: vec![0.0; 5760 * channels] })
    }
    /// Decodes one packet into `pcm` (interleaved); returns its frames.
    fn decode(&mut self, packet: &[u8]) -> Result<usize, String> {
        match self.decoder.decode(packet, 5760, &mut self.pcm) {
            Ok(frames) => Ok(frames),
            // A damaged packet is concealed.
            Err(_) => Ok(self.decoder.decode(&[], 960, &mut self.pcm).unwrap_or(0)),
        }
    }
}

struct PolyphaseTable {
    half: isize,
    taps: usize,
    /// When `exact`, `table` has `phases * taps` entries for rational phases `p / phases`.
    /// Otherwise, `table` has `(PHASES + 1) * taps` entries for linear interpolation.
    exact: bool,
    table: Vec<f32>,
}

const RESAMPLE_HALF: f64 = 16.0;
const RESAMPLE_PHASES: usize = 256;
const RESAMPLE_EXACT_MAX: usize = 256;

fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

fn build_polyphase_table(from_r: u32, to_r: u32) -> PolyphaseTable {
    let ratio = f64::from(from_r) / f64::from(to_r);
    let cutoff = if ratio > 1.0 { 1.0 / ratio } else { 1.0 };
    let half = (RESAMPLE_HALF / cutoff).ceil() as isize;
    let taps = (2 * half) as usize;
    let exact = (to_r as usize) <= RESAMPLE_EXACT_MAX;
    let phases = if exact { to_r as usize } else { RESAMPLE_PHASES };
    let rows = if exact { phases } else { phases + 1 };
    let mut table = vec![0.0f32; rows * taps];
    for p in 0..rows {
        let frac = p as f64 / phases as f64;
        let row = &mut table[p * taps..(p + 1) * taps];
        let mut sum = 0.0f64;
        for (k, w) in row.iter_mut().enumerate() {
            let x = frac + (half as f64 - 1.0 - k as f64);
            let val = cutoff * sinc(cutoff * x) * window(x / half as f64);
            *w = val as f32;
            sum += val;
        }
        if sum.abs() > 1e-12 {
            let inv = (1.0 / sum) as f32;
            for w in row.iter_mut() {
                *w *= inv;
            }
        }
    }
    PolyphaseTable { half, taps, exact, table }
}

static RESAMPLE_CACHE: LazyLock<Mutex<Vec<((u32, u32), Arc<PolyphaseTable>)>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

fn cached_polyphase_table(from_r: u32, to_r: u32) -> Arc<PolyphaseTable> {
    // Non-exact upsampling all shares the same cutoff = 1.0 table; key it as (0, 0).
    let key = if (to_r as usize) <= RESAMPLE_EXACT_MAX {
        (from_r, to_r)
    } else if from_r < to_r {
        (0, 0)
    } else {
        (from_r, to_r)
    };
    if let Ok(cache) = RESAMPLE_CACHE.lock() {
        if let Some((_, tbl)) = cache.iter().find(|(k, _)| *k == key) {
            return Arc::clone(tbl);
        }
    }
    let tbl = Arc::new(build_polyphase_table(from_r, to_r));
    if let Ok(mut cache) = RESAMPLE_CACHE.lock() {
        if !cache.iter().any(|(k, _)| *k == key) {
            if cache.len() >= 16 {
                cache.remove(0);
            }
            cache.push((key, Arc::clone(&tbl)));
        }
    }
    tbl
}

/// Resamples one channel from `from` Hz to `to` Hz with a windowed-sinc
/// filter (Chrome resamples `decodeAudioData` results to the context's
/// rate). The result has `floor(len * to / from)` frames, as Chrome's.
pub fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || input.is_empty() || from == 0 || to == 0 {
        return input.to_vec();
    }
    let g = gcd_u32(from, to);
    let from_r = from / g;
    let to_r = to / g;
    let ratio = f64::from(from) / f64::from(to);
    let out_len = (input.len() as f64 / ratio) as usize;
    let bank = cached_polyphase_table(from_r, to_r);
    let half = bank.half;
    let taps = bank.taps;
    let table = &bank.table;

    let mut out = vec![0.0f32; out_len];
    let len_isize = input.len() as isize;

    if bank.exact {
        let to_u = to_r as usize;
        let step_int = (from_r / to_r) as isize;
        let step_rem = (from_r % to_r) as usize;
        let mut base = 0isize;
        let mut num = 0usize;

        // Leading edge: `base - half + 1 < 0`
        let mut i = 0usize;
        while i < out_len {
            let start = base - half + 1;
            let end = base + half;
            if start >= 0 && end < len_isize {
                break;
            }
            let w = &table[num * taps..(num + 1) * taps];
            let mut acc = 0.0f32;
            let mut norm = 0.0f32;
            for (k, &wk) in w.iter().enumerate() {
                let j = start + k as isize;
                norm += wk;
                if j >= 0 && j < len_isize {
                    acc += input[j as usize] * wk;
                }
            }
            out[i] = if norm.abs() > 1e-6 { acc / norm } else { 0.0 };
            base += step_int;
            num += step_rem;
            if num >= to_u {
                num -= to_u;
                base += 1;
            }
            i += 1;
        }

        // Interior: guaranteed `start >= 0 && start + taps <= input.len()`
        let max_base = len_isize - half - 1;
        while i < out_len && base <= max_base {
            let start = (base - half + 1) as usize;
            let w = &table[num * taps..(num + 1) * taps];
            out[i] = dot1_f32(&input[start..start + taps], w);
            base += step_int;
            num += step_rem;
            if num >= to_u {
                num -= to_u;
                base += 1;
            }
            i += 1;
        }

        // Trailing edge
        while i < out_len {
            let start = base - half + 1;
            let w = &table[num * taps..(num + 1) * taps];
            let mut acc = 0.0f32;
            let mut norm = 0.0f32;
            for (k, &wk) in w.iter().enumerate() {
                let j = start + k as isize;
                norm += wk;
                if j >= 0 && j < len_isize {
                    acc += input[j as usize] * wk;
                }
            }
            out[i] = if norm.abs() > 1e-6 { acc / norm } else { 0.0 };
            base += step_int;
            num += step_rem;
            if num >= to_u {
                num -= to_u;
                base += 1;
            }
            i += 1;
        }
        return out;
    }

    for (i, slot) in out.iter_mut().enumerate() {
        let center = i as f64 * ratio;
        let base = center.floor() as isize;
        let phase_f = (center - base as f64) * RESAMPLE_PHASES as f64;
        let p = (phase_f as usize).min(RESAMPLE_PHASES - 1);
        let alpha = (phase_f - p as f64) as f32;
        let start = base - half + 1;
        let end = base + half;
        let w0 = &table[p * taps..(p + 1) * taps];
        let w1 = &table[(p + 1) * taps..(p + 2) * taps];

        if start >= 0 && end < len_isize {
            let src = &input[start as usize..start as usize + taps];
            let (acc0, acc1) = dot2_f32(src, w0, w1);
            *slot = acc0 + (acc1 - acc0) * alpha;
        } else {
            let mut acc = 0.0f32;
            let mut norm = 0.0f32;
            for (k, (&a, &b)) in w0.iter().zip(w1).enumerate() {
                let j = start + k as isize;
                let w = a + (b - a) * alpha;
                norm += w;
                if j >= 0 && j < len_isize {
                    acc += input[j as usize] * w;
                }
            }
            *slot = if norm.abs() > 1e-6 { acc / norm } else { 0.0 };
        }
    }
    out
}

#[inline(always)]
fn dot1_f32(src: &[f32], w: &[f32]) -> f32 {
    let len = src.len().min(w.len());
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        let mut i = 0;
        // SAFETY: `i + 16 <= len` / `i + 4 <= len` keeps all loads in bounds.
        unsafe {
            let sp = src.as_ptr();
            let wp = w.as_ptr();
            let mut a0 = vdupq_n_f32(0.0);
            let mut a1 = vdupq_n_f32(0.0);
            let mut a2 = vdupq_n_f32(0.0);
            let mut a3 = vdupq_n_f32(0.0);
            while i + 16 <= len {
                a0 = vfmaq_f32(a0, vld1q_f32(sp.add(i)), vld1q_f32(wp.add(i)));
                a1 = vfmaq_f32(a1, vld1q_f32(sp.add(i + 4)), vld1q_f32(wp.add(i + 4)));
                a2 = vfmaq_f32(a2, vld1q_f32(sp.add(i + 8)), vld1q_f32(wp.add(i + 8)));
                a3 = vfmaq_f32(a3, vld1q_f32(sp.add(i + 12)), vld1q_f32(wp.add(i + 12)));
                i += 16;
            }
            let mut acc = vaddq_f32(vaddq_f32(a0, a1), vaddq_f32(a2, a3));
            while i + 4 <= len {
                acc = vfmaq_f32(acc, vld1q_f32(sp.add(i)), vld1q_f32(wp.add(i)));
                i += 4;
            }
            let mut s = vaddvq_f32(acc);
            while i < len {
                s += *sp.add(i) * *wp.add(i);
                i += 1;
            }
            return s;
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut s = 0.0f32;
        for (&x, &wk) in src[..len].iter().zip(&w[..len]) {
            s += x * wk;
        }
        s
    }
}

#[inline]
fn dot2_f32(src: &[f32], w0: &[f32], w1: &[f32]) -> (f32, f32) {
    let len = src.len().min(w0.len()).min(w1.len());
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        let mut i = 0;
        // SAFETY: `i + 8 <= len` / `i + 4 <= len` ensures loads from `src`, `w0`, and `w1` are in bounds.
        unsafe {
            let sp = src.as_ptr();
            let w0p = w0.as_ptr();
            let w1p = w1.as_ptr();
            let mut acc0a = vdupq_n_f32(0.0);
            let mut acc0b = vdupq_n_f32(0.0);
            let mut acc1a = vdupq_n_f32(0.0);
            let mut acc1b = vdupq_n_f32(0.0);
            while i + 8 <= len {
                let s0 = vld1q_f32(sp.add(i));
                let s1 = vld1q_f32(sp.add(i + 4));
                acc0a = vfmaq_f32(acc0a, s0, vld1q_f32(w0p.add(i)));
                acc1a = vfmaq_f32(acc1a, s0, vld1q_f32(w1p.add(i)));
                acc0b = vfmaq_f32(acc0b, s1, vld1q_f32(w0p.add(i + 4)));
                acc1b = vfmaq_f32(acc1b, s1, vld1q_f32(w1p.add(i + 4)));
                i += 8;
            }
            let mut acc0 = vaddq_f32(acc0a, acc0b);
            let mut acc1 = vaddq_f32(acc1a, acc1b);
            while i + 4 <= len {
                let s = vld1q_f32(sp.add(i));
                acc0 = vfmaq_f32(acc0, s, vld1q_f32(w0p.add(i)));
                acc1 = vfmaq_f32(acc1, s, vld1q_f32(w1p.add(i)));
                i += 4;
            }
            let mut s0 = vaddvq_f32(acc0);
            let mut s1 = vaddvq_f32(acc1);
            while i < len {
                let s = *sp.add(i);
                s0 += s * *w0p.add(i);
                s1 += s * *w1p.add(i);
                i += 1;
            }
            return (s0, s1);
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut s0 = 0.0f32;
        let mut s1 = 0.0f32;
        for ((&s, &a), &b) in src[..len].iter().zip(&w0[..len]).zip(&w1[..len]) {
            s0 += s * a;
            s1 += s * b;
        }
        (s0, s1)
    }
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 {
        1.0
    } else {
        let px = std::f64::consts::PI * x;
        px.sin() / px
    }
}

/// Blackman window over [-1, 1].
fn window(x: f64) -> f64 {
    if x.abs() >= 1.0 {
        return 0.0;
    }
    let t = std::f64::consts::PI * (x + 1.0);
    0.42 - 0.5 * t.cos() + 0.08 * (2.0 * t).cos()
}
