//! Whole-file audio decoding for Web Audio's `decodeAudioData`: any
//! container and codec Chrome decodes there (WAV, MP3, AAC/M4A, Ogg Vorbis,
//! Opus in Ogg/WebM/MP4, FLAC, plus AIFF, CAF, ALAC) to planar `f32`, and
//! the resampling to the context's rate that the API asks for.
pub mod encode;
pub mod packet;

use std::io::Cursor;
use std::sync::{Arc, LazyLock, Mutex};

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
    let mut out = Channels::with_capacity(frames.filter(|&n| n <= 16_000_000).unwrap_or(0));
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
                // Keep inner Vec capacities across packets; Symphonia resizes them in place.
                buffer.copy_to_vecs_planar::<f32>(&mut planes);
                out.push_planes(&planes);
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
struct Channels {
    planes: Vec<Vec<f32>>,
    reserve_frames: usize,
}

impl Channels {
    fn with_capacity(reserve_frames: usize) -> Self {
        Self { planes: Vec::new(), reserve_frames }
    }
    fn len(&self) -> usize {
        self.planes.first().map_or(0, Vec::len)
    }
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn ensure(&mut self, count: usize) {
        let len = self.len();
        let target = count.min(MAX_CHANNELS);
        while self.planes.len() < target {
            let mut v = Vec::with_capacity(self.reserve_frames.max(len));
            v.resize(len, 0.0);
            self.planes.push(v);
        }
    }
    fn push_planes(&mut self, planes: &[Vec<f32>]) {
        self.ensure(planes.len());
        let frames = planes.iter().map(Vec::len).max().unwrap_or(0);
        for (i, channel) in self.planes.iter_mut().enumerate() {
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
        self.ensure(channels);
        if channels == 1 {
            self.planes[0].extend_from_slice(pcm);
            return;
        }
        let frames = pcm.len() / channels;
        if channels == 2 {
            let (left, right) = self.planes.split_at_mut(1);
            let l = &mut left[0];
            let r = &mut right[0];
            l.reserve(frames);
            r.reserve(frames);
            let mut i = 0;
            #[cfg(target_arch = "aarch64")]
            {
                use std::arch::aarch64::*;
                let l_start = l.len();
                let r_start = r.len();
                let vec_frames = frames & !3;
                if vec_frames > 0 {
                    // SAFETY: reserved `frames` elements in both `l` and `r`; `i + 4 <= vec_frames` keeps 8-float load in bounds.
                    unsafe {
                        let lp = l.as_mut_ptr().add(l_start);
                        let rp = r.as_mut_ptr().add(r_start);
                        let src = pcm.as_ptr();
                        while i < vec_frames {
                            let lr = vld2q_f32(src.add(i * 2));
                            vst1q_f32(lp.add(i), lr.0);
                            vst1q_f32(rp.add(i), lr.1);
                            i += 4;
                        }
                        l.set_len(l_start + vec_frames);
                        r.set_len(r_start + vec_frames);
                    }
                }
            }
            for pair in pcm[i * 2..].chunks_exact(2) {
                l.push(pair[0]);
                r.push(pair[1]);
            }
            return;
        }
        for channel in &mut self.planes {
            channel.reserve(frames);
        }
        for frame in pcm.chunks_exact(channels) {
            for (c, channel) in self.planes.iter_mut().enumerate() {
                channel.push(frame.get(c).copied().unwrap_or(0.0));
            }
        }
    }
    fn truncate(&mut self, frames: usize) {
        for c in &mut self.planes {
            c.truncate(frames);
        }
    }
    fn skip(&mut self, frames: usize) {
        for c in &mut self.planes {
            c.drain(..frames.min(c.len()));
        }
    }
    fn finish(self, sample_rate: u32) -> Result<Decoded, String> {
        if self.is_empty() || sample_rate == 0 {
            return Err("no audio decoded".into());
        }
        Ok(Decoded { sample_rate, channels: self.planes })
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

struct ResampleTable {
    half: isize,
    taps: usize,
    /// When `Some((up, down))`, table has `up` exact rational phases (single dot product, zero lerp).
    /// When `None`, table has `256 + 1` phases for linear phase interpolation.
    exact_ratio: Option<(usize, usize)>,
    weights: Vec<f32>,
}

const RESAMPLE_PHASES: usize = 256;
const RESAMPLE_CACHE_CAP: usize = 16;

static RESAMPLE_CACHE: LazyLock<Mutex<Vec<((u32, u32), Arc<ResampleTable>)>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

fn get_resample_table(from: u32, to: u32) -> Arc<ResampleTable> {
    if let Ok(mut cache) = RESAMPLE_CACHE.lock() {
        if let Some(pos) = cache.iter().position(|(k, _)| *k == (from, to)) {
            let entry = cache.remove(pos);
            let tbl = entry.1.clone();
            cache.push(entry);
            return tbl;
        }
    }
    let ratio = f64::from(from) / f64::from(to);
    let cutoff = if ratio > 1.0 { 1.0 / ratio } else { 1.0 };
    const HALF: f64 = 16.0;
    let half = (HALF / cutoff).ceil() as isize;
    let taps = (2 * half) as usize;

    let g = gcd_u32(from, to);
    let up = (to / g) as usize;
    let down = (from / g) as usize;
    let (exact_ratio, num_rows, denom) = if up <= 512 {
        (Some((up, down)), up, up as f64)
    } else {
        (None, RESAMPLE_PHASES + 1, RESAMPLE_PHASES as f64)
    };

    let mut weights = vec![0.0f32; num_rows * taps];
    for p in 0..num_rows {
        let frac = p as f64 / denom;
        let row = &mut weights[p * taps..(p + 1) * taps];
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
    let tbl = Arc::new(ResampleTable { half, taps, exact_ratio, weights });
    if let Ok(mut cache) = RESAMPLE_CACHE.lock() {
        if cache.len() >= RESAMPLE_CACHE_CAP {
            cache.remove(0);
        }
        cache.push(((from, to), tbl.clone()));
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
    let ratio = f64::from(from) / f64::from(to);
    let out_len = (input.len() as f64 / ratio) as usize;
    let tbl = get_resample_table(from, to);
    let half = tbl.half;
    let taps = tbl.taps;
    let table = &tbl.weights;

    let mut out = Vec::with_capacity(out_len);
    let len_isize = input.len() as isize;
    if let Some((up, down)) = tbl.exact_ratio {
        let mut base: isize = 0;
        let mut phase: usize = 0;
        let step_base = (down / up) as isize;
        let step_phase = down % up;
        for _ in 0..out_len {
            let start = base - half + 1;
            let end = base + half;
            let w = &table[phase * taps..(phase + 1) * taps];
            if start >= 0 && end < len_isize {
                let src = &input[start as usize..start as usize + taps];
                out.push(dot1_f32(src, w));
            } else {
                let mut acc = 0.0f32;
                let mut norm = 0.0f32;
                for (k, &wk) in w.iter().enumerate() {
                    let j = start + k as isize;
                    norm += wk;
                    if j >= 0 && j < len_isize {
                        acc += input[j as usize] * wk;
                    }
                }
                out.push(if norm.abs() > 1e-6 { acc / norm } else { 0.0 });
            }
            base += step_base;
            phase += step_phase;
            if phase >= up {
                phase -= up;
                base += 1;
            }
        }
        return out;
    }

    for i in 0..out_len {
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
            out.push(acc0 + (acc1 - acc0) * alpha);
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
            out.push(if norm.abs() > 1e-6 { acc / norm } else { 0.0 });
        }
    }
    out
}

#[inline]
fn dot1_f32(src: &[f32], w: &[f32]) -> f32 {
    let len = src.len().min(w.len());
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        let mut i = 0;
        // SAFETY: `i + 8 <= len` / `i + 4 <= len` keeps all loads in bounds.
        unsafe {
            let mut acc0 = vdupq_n_f32(0.0);
            let mut acc1 = vdupq_n_f32(0.0);
            while i + 8 <= len {
                acc0 = vfmaq_f32(acc0, vld1q_f32(src.as_ptr().add(i)), vld1q_f32(w.as_ptr().add(i)));
                acc1 = vfmaq_f32(acc1, vld1q_f32(src.as_ptr().add(i + 4)), vld1q_f32(w.as_ptr().add(i + 4)));
                i += 8;
            }
            let mut acc = vaddq_f32(acc0, acc1);
            if i + 4 <= len {
                acc = vfmaq_f32(acc, vld1q_f32(src.as_ptr().add(i)), vld1q_f32(w.as_ptr().add(i)));
                i += 4;
            }
            let mut s = vaddvq_f32(acc);
            while i < len {
                s += *src.get_unchecked(i) * *w.get_unchecked(i);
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
        // SAFETY: `i + 4 <= len` ensures 4-float loads from `src`, `w0`, and `w1` are in bounds.
        unsafe {
            let mut acc0 = vdupq_n_f32(0.0);
            let mut acc1 = vdupq_n_f32(0.0);
            while i + 4 <= len {
                let s = vld1q_f32(src.as_ptr().add(i));
                acc0 = vfmaq_f32(acc0, s, vld1q_f32(w0.as_ptr().add(i)));
                acc1 = vfmaq_f32(acc1, s, vld1q_f32(w1.as_ptr().add(i)));
                i += 4;
            }
            let mut s0 = vaddvq_f32(acc0);
            let mut s1 = vaddvq_f32(acc1);
            while i < len {
                let s = *src.get_unchecked(i);
                s0 += s * *w0.get_unchecked(i);
                s1 += s * *w1.get_unchecked(i);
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
