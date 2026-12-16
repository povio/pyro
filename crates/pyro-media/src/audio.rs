//! Whole-file audio decoding for Web Audio's `decodeAudioData`: any
//! container and codec Chrome decodes there (WAV, MP3, AAC/M4A, Ogg Vorbis,
//! Opus in Ogg/WebM/MP4, FLAC, plus AIFF, CAF, ALAC) to planar `f32`, and
//! the resampling to the context's rate that the API asks for.
pub mod encode;
pub mod packet;

use std::io::Cursor;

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
                planes.clear();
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
struct Channels(Vec<Vec<f32>>);

impl Channels {
    fn len(&self) -> usize {
        self.0.first().map_or(0, Vec::len)
    }
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn ensure(&mut self, count: usize) {
        let len = self.len();
        while self.0.len() < count.min(MAX_CHANNELS) {
            self.0.push(vec![0.0; len]);
        }
    }
    fn push_planes(&mut self, planes: &[Vec<f32>]) {
        self.ensure(planes.len());
        let frames = planes.iter().map(Vec::len).max().unwrap_or(0);
        for (i, channel) in self.0.iter_mut().enumerate() {
            match planes.get(i) {
                Some(p) => {
                    channel.extend_from_slice(p);
                    channel.resize(channel.len() + frames - p.len(), 0.0);
                }
                None => channel.resize(channel.len() + frames, 0.0),
            }
        }
    }
    fn push_interleaved(&mut self, pcm: &[f32], channels: usize) {
        self.ensure(channels);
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

/// Resamples one channel from `from` Hz to `to` Hz with a windowed-sinc
/// filter (Chrome resamples `decodeAudioData` results to the context's
/// rate). The result has `floor(len * to / from)` frames, as Chrome's.
pub fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || input.is_empty() || from == 0 || to == 0 {
        return input.to_vec();
    }
    let ratio = f64::from(from) / f64::from(to);
    let out_len = (input.len() as f64 / ratio) as usize;
    // Cut-off at the lower Nyquist frequency when downsampling.
    let cutoff = if ratio > 1.0 { 1.0 / ratio } else { 1.0 };
    const HALF: f64 = 16.0;
    const PHASES: usize = 256;
    let half = (HALF / cutoff).ceil() as isize;
    let taps = (2 * half) as usize;
    // Polyphase filter bank: `(PHASES + 1)` phases of `taps` contiguous weights.
    let mut table = vec![0.0f32; (PHASES + 1) * taps];
    for p in 0..=PHASES {
        let frac = p as f64 / PHASES as f64;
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

    let mut out = Vec::with_capacity(out_len);
    let len_isize = input.len() as isize;
    for i in 0..out_len {
        let center = i as f64 * ratio;
        let base = center.floor() as isize;
        let phase_f = (center - base as f64) * PHASES as f64;
        let p = (phase_f as usize).min(PHASES - 1);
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
