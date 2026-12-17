//! Streaming WebCodecs audio encoding with the shipped Opus implementation.
//! An input AudioData need not be one codec packet. Sample history, fractional
//! resampling phase, and incomplete packet data live across encode calls.

use bytes::Bytes;
use opus_pure::{Application, Bandwidth, OpusHead, OpusMSEncoder, RateControl, Repacketizer, Signal};

pub struct EncoderConfig {
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub bitrate: Option<u32>,
    pub constant_bitrate: bool,
    pub frame_duration: u32,
    pub complexity: u8,
    pub packet_loss: u8,
    pub fec: bool,
    pub dtx: bool,
    pub signal: String,
    pub application: String,
    pub format: String,
}

pub struct EncodedPacket {
    pub timestamp: i64,
    pub duration: u64,
    pub data: Bytes,
}

fn native_duration(us: u32) -> bool {
    matches!(us, 2500 | 5000 | 10000 | 20000 | 40000 | 60000 | 80000 | 100000 | 120000)
}

fn coding_rate(rate: u32) -> u32 {
    match rate {
        8000 | 12000 | 16000 | 24000 | 48000 => rate,
        _ => 48000,
    }
}

fn elementary_duration(duration: u32) -> u32 {
    if native_duration(duration) {
        duration
    } else if duration % 5000 == 0 {
        5000
    } else {
        2500
    }
}

fn packet_bytes(bitrate: u32, duration: u32) -> u64 {
    (u64::from(bitrate) * u64::from(duration) + 4_000_000) / 8_000_000
}

fn supports_bitrate(config: &EncoderConfig) -> bool {
    // opus-pure clamps each underlying encoder to 500..=300000 bps/channel.
    // Family 0/1 allocates one bitrate unit per channel, two per coupled stream.
    let bitrate = config.bitrate.unwrap_or(64000 * config.channels);
    if !(500..=300000 * config.channels).contains(&bitrate) || (config.channels > 2 && bitrate / config.channels < 500)
    {
        return false;
    }
    if !config.constant_bitrate {
        return true;
    }
    let largest_stream = bitrate / config.channels * config.channels.min(2);
    let duration = elementary_duration(config.frame_duration);
    let frames = u64::from(coding_rate(config.sample_rate)) * u64::from(duration) / 1_000_000;
    // OpusMSEncoder's internal per-stream buffer is independent of the public
    // output buffer. An undersized buffer silently clips a CBR target.
    let capacity = (1500 + frames).min(opus_pure::MAX_PACKET_BYTES as u64);
    let smallest_stream = if config.channels > 2 { bitrate / config.channels } else { largest_stream };
    packet_bytes(largest_stream, duration) <= capacity && packet_bytes(smallest_stream, duration) >= 1
}

pub struct PacketEncoder {
    encoder: OpusMSEncoder,
    description: Vec<u8>,
    input_rate: u32,
    channels: usize,
    duration: u32,
    packet_frames: usize,
    subframe_frames: usize,
    dtx: bool,
    resampler: Option<Resampler>,
    pending: Vec<f32>,
    scratch: Vec<u8>,
    framer: Repacketizer,
    origin: Option<i64>,
    input_frames: u64,
    packet_index: u64,
}

impl PacketEncoder {
    pub fn supports(config: &EncoderConfig) -> bool {
        // Bound input resampling rates to the normal audio range supported by
        // this encoder. The Opus coding clock itself always uses an Opus rate.
        config.codec == "opus"
            && (3000..=384000).contains(&config.sample_rate)
            && (1..=8).contains(&config.channels)
            && matches!(config.format.as_str(), "opus" | "ogg")
            && (config.channels <= 2 || config.format == "ogg")
            && matches!(config.application.as_str(), "audio" | "voip" | "lowdelay")
            && matches!(config.signal.as_str(), "auto" | "voice" | "music")
            && config.complexity <= 10
            && config.packet_loss <= 100
            && (2500..=120000).contains(&config.frame_duration)
            && config.frame_duration % 2500 == 0
            // Multistream framing has separate TOCs. Only single-stream
            // packets can use the elementary repacketizer below.
            && (config.channels <= 2 || native_duration(config.frame_duration))
            && (!config.dtx || config.channels <= 2)
            && supports_bitrate(config)
    }

    pub fn new(config: &EncoderConfig) -> Result<Self, String> {
        if !Self::supports(config) {
            return Err("unsupported audio encoder configuration".into());
        }
        let rate = coding_rate(config.sample_rate);
        let channels = config.channels as usize;
        let family = u8::from(channels > 2);
        let application = match config.application.as_str() {
            "voip" => Application::Voip,
            "lowdelay" => Application::RestrictedLowDelay,
            _ => Application::Audio,
        };
        let mut encoder = OpusMSEncoder::new(rate as i32, channels, family, application).map_err(|e| e.to_string())?;
        if let Some(bitrate) = config.bitrate {
            encoder.set_bitrate(bitrate as i32);
        }
        let sub_duration = elementary_duration(config.frame_duration);
        for stream in encoder.streams_mut() {
            stream.rate_control = if config.constant_bitrate { RateControl::Cbr } else { RateControl::Vbr };
            stream.complexity = i32::from(config.complexity);
            stream.use_dtx = config.dtx;
            stream.use_inband_fec = config.fec;
            stream.packet_loss_perc = i32::from(config.packet_loss);
            stream.signal_type = match config.signal.as_str() {
                "voice" => Some(Signal::Voice),
                "music" => Some(Signal::Music),
                _ => None,
            };
            if sub_duration != config.frame_duration {
                // A single Opus packet has one TOC configuration. These short
                // CELT frames must keep the same bandwidth across the packet.
                stream.force_bandwidth = Some(match rate {
                    8000 => Bandwidth::Narrowband,
                    12000 | 16000 => Bandwidth::Wideband,
                    24000 => Bandwidth::Superwideband,
                    _ => Bandwidth::Fullband,
                });
            }
        }
        let head = OpusHead::for_ms_encoder(&encoder, config.sample_rate);
        let mut description = Vec::with_capacity(21 + channels);
        description.extend_from_slice(b"OpusHead");
        description.extend_from_slice(&[1, head.channel_count]);
        description.extend_from_slice(&head.pre_skip.to_le_bytes());
        description.extend_from_slice(&head.input_sample_rate.to_le_bytes());
        description.extend_from_slice(&head.output_gain_q8.to_le_bytes());
        description.push(head.mapping_family);
        if family != 0 {
            description.extend_from_slice(&[head.stream_count, head.coupled_count]);
            description.extend_from_slice(&head.channel_mapping);
        }
        let frames = |us| (u64::from(rate) * u64::from(us) / 1_000_000) as usize;
        let packet_frames = frames(config.frame_duration);
        let subframe_frames = frames(sub_duration);
        // The shipped multistream encoder uses up to (1500 + frames) bytes
        // per stream plus its self-delimited length field.
        let buffer_size = encoder.nb_streams() * (1500 + subframe_frames + 2);
        Ok(Self {
            encoder,
            description,
            input_rate: config.sample_rate,
            channels,
            duration: config.frame_duration,
            packet_frames,
            subframe_frames,
            dtx: config.dtx,
            resampler: (rate != config.sample_rate).then(|| Resampler::new(config.sample_rate, rate, channels)),
            pending: Vec::new(),
            scratch: vec![0; buffer_size],
            framer: Repacketizer::new(),
            origin: None,
            input_frames: 0,
            packet_index: 0,
        })
    }

    pub fn description(&self) -> Option<&[u8]> {
        Some(&self.description)
    }

    /// Consume complete interleaved PCM frames. Start a new timed segment
    /// when the caller supplies a real discontinuity (allowing quantization
    /// to integer microseconds at ordinary AudioData boundaries).
    pub fn encode(
        &mut self,
        timestamp: i64,
        rate: u32,
        channels: u32,
        pcm: &[f32],
    ) -> Result<Vec<EncodedPacket>, String> {
        if rate != self.input_rate
            || channels as usize != self.channels
            || pcm.is_empty()
            || pcm.len() % self.channels != 0
        {
            return Err("audio input does not match the encoder configuration".into());
        }
        let mut packets = Vec::new();
        if let Some(origin) = self.origin {
            let elapsed = i128::from(self.input_frames) * 1_000_000 / i128::from(self.input_rate);
            if (i128::from(timestamp) - i128::from(origin) - elapsed).abs() > 1 {
                packets = self.flush()?;
            }
        }
        self.origin.get_or_insert(timestamp);
        self.input_frames =
            self.input_frames.checked_add((pcm.len() / self.channels) as u64).ok_or("audio stream is too long")?;
        for block in pcm.chunks(1024 * self.channels) {
            if let Some(resampler) = &mut self.resampler {
                resampler.push(block, false, &mut self.pending);
            } else {
                self.pending.extend_from_slice(block);
            }
            self.emit(&mut packets)?;
        }
        Ok(packets)
    }

    /// Drain the resampler and enough padding to recover the encoder’s
    /// lookahead after OpusHead pre-skip. An empty flush emits nothing.
    pub fn flush(&mut self) -> Result<Vec<EncodedPacket>, String> {
        if self.origin.is_none() {
            return Ok(Vec::new());
        }
        if let Some(resampler) = &mut self.resampler {
            resampler.push(&[], true, &mut self.pending);
            resampler.reset();
        }
        let frames = self.pending.len() / self.channels + self.encoder.streams()[0].lookahead();
        let padded = frames.div_ceil(self.packet_frames) * self.packet_frames;
        self.pending.resize(padded * self.channels, 0.0);
        let mut packets = Vec::new();
        self.emit(&mut packets)?;
        self.encoder.reset_state().map_err(|e| e.to_string())?;
        self.input_frames = 0;
        self.packet_index = 0;
        self.origin = None;
        Ok(packets)
    }

    fn emit(&mut self, outputs: &mut Vec<EncodedPacket>) -> Result<(), String> {
        let stride = self.packet_frames * self.channels;
        let mut consumed = 0;
        while let Some(samples) = self.pending.get(consumed..consumed + stride) {
            let packet = if self.packet_frames == self.subframe_frames {
                let n =
                    self.encoder.encode(samples, self.packet_frames, &mut self.scratch).map_err(|e| e.to_string())?;
                if self.dtx && n == 1 {
                    // A TOC-only packet is an actual codec DTX indication.
                    // Skip its transmission while still advancing media time.
                    None
                } else {
                    Some(Bytes::copy_from_slice(&self.scratch[..n]))
                }
            } else {
                self.framer.clear();
                let mut all_dtx = self.dtx;
                for part in samples.chunks_exact(self.subframe_frames * self.channels) {
                    let n = self
                        .encoder
                        .encode(part, self.subframe_frames, &mut self.scratch)
                        .map_err(|e| e.to_string())?;
                    all_dtx &= n == 1;
                    self.framer.cat(&self.scratch[..n]).map_err(|e| e.to_string())?;
                }
                if all_dtx { None } else { Some(Bytes::from(self.framer.out().map_err(|e| e.to_string())?)) }
            };
            if let Some(data) = packet {
                let time = i128::from(self.origin.expect("timed input"))
                    + i128::from(self.packet_index) * i128::from(self.duration);
                let timestamp = i64::try_from(time).map_err(|_| "encoded timestamp out of range")?;
                outputs.push(EncodedPacket { timestamp, duration: u64::from(self.duration), data });
            }
            self.packet_index += 1;
            consumed += stride;
        }
        self.pending.drain(..consumed);
        Ok(())
    }
}

/// Windowed-sinc conversion on a continuous input timeline. Keep the filter
/// wing across calls so splitting an AudioData does not reset phase or emit
/// edge transients. Downsampling narrows the passband before decimation.
struct Resampler {
    from_r: u64,
    to_r: u64,
    step_int: i64,
    step_rem: u64,
    exact_phases: bool,
    channels: usize,
    half: i64,
    weights: Vec<f32>,
    data: Vec<f32>,
    head: usize,
    first: u64,
    received: u64,
    produced: u64,
    center: i64,
    rem: u64,
}

impl Resampler {
    const PHASES: usize = 256;

    fn new(from: u32, to: u32, channels: usize) -> Self {
        let g = super::gcd_u32(from, to);
        let from_r = u64::from(from / g);
        let to_r = u64::from(to / g);
        let exact_phases = (to_r as usize) <= Self::PHASES;
        let phases = if exact_phases { to_r as usize } else { Self::PHASES };
        let cutoff = (f64::from(to) / f64::from(from)).min(1.0);
        let half = (16.0 / cutoff).ceil() as i64;
        let taps = (2 * half) as usize;
        let mut weights = Vec::with_capacity(phases * taps);
        for phase in 0..phases {
            let fraction = phase as f64 / phases as f64;
            let start = weights.len();
            let mut sum = 0.0f64;
            for offset in 1 - half..=half {
                let x = fraction - offset as f64;
                let w = cutoff * super::sinc(cutoff * x) * super::window(x / half as f64);
                weights.push(w as f32);
                sum += w;
            }
            if sum.abs() > 1e-12 {
                let inv = (1.0 / sum) as f32;
                for w in &mut weights[start..] {
                    *w *= inv;
                }
            }
        }
        Self {
            from_r,
            to_r,
            step_int: (from_r / to_r) as i64,
            step_rem: from_r % to_r,
            exact_phases,
            channels,
            half,
            weights,
            data: Vec::new(),
            head: 0,
            first: 0,
            received: 0,
            produced: 0,
            center: 0,
            rem: 0,
        }
    }

    fn push(&mut self, input: &[f32], ending: bool, dst: &mut Vec<f32>) {
        self.data.extend_from_slice(input);
        self.received += (input.len() / self.channels) as u64;
        let rate = u128::from(self.to_r);
        let target = u128::from(self.received) * rate / u128::from(self.from_r);
        let taps = (2 * self.half) as usize;
        let first_i64 = self.first as i64;
        let received_i64 = self.received as i64;
        let ch = self.channels;
        let head = self.head;
        let data = &self.data[head..];
        let to_r = self.to_r;
        let step_int = self.step_int;
        let step_rem = self.step_rem;
        let exact = self.exact_phases;
        let half = self.half;
        if let Some(est) = target.checked_sub(u128::from(self.produced)) {
            dst.reserve((est as usize).min(4096) * ch);
        }
        while u128::from(self.produced) < target {
            let center = self.center;
            if !ending && center + half >= received_i64 {
                break;
            }
            let phase = if exact {
                self.rem as usize
            } else {
                ((self.rem * Self::PHASES as u64) / to_r) as usize
            };
            let weights = &self.weights[phase * taps..(phase + 1) * taps];
            let start_frame = center + 1 - half;
            let end_frame = center + half;
            if start_frame >= first_i64 && end_frame < received_i64 {
                let begin = (start_frame - first_i64) as usize * ch;
                let src = &data[begin..begin + taps * ch];
                match ch {
                    1 => dst.push(dot_f32(src, weights)),
                    2 => {
                        let (l, r) = dot_stereo_f32(src, weights);
                        dst.push(l);
                        dst.push(r);
                    }
                    _ => {
                        let mut sum = [0.0f32; 8];
                        for (frame, &w) in src.chunks_exact(ch).zip(weights) {
                            for (out, &x) in sum[..ch].iter_mut().zip(frame) {
                                *out += x * w;
                            }
                        }
                        dst.extend_from_slice(&sum[..ch]);
                    }
                }
            } else {
                let mut sum = [0.0f32; 8];
                let mut norm = 0.0f32;
                for (i, &weight) in weights.iter().enumerate() {
                    let frame = start_frame + i as i64;
                    if frame < first_i64 || frame >= received_i64 {
                        continue;
                    }
                    let begin = (frame - first_i64) as usize * ch;
                    let samples = &data[begin..begin + ch];
                    for (out, &x) in sum[..ch].iter_mut().zip(samples) {
                        *out += x * weight;
                    }
                    norm += weight;
                }
                let inv = if norm != 0.0 { 1.0 / norm } else { 0.0 };
                for &v in &sum[..ch] {
                    dst.push(v * inv);
                }
            }
            self.produced += 1;
            self.center += step_int;
            self.rem += step_rem;
            if self.rem >= to_r {
                self.rem -= to_r;
                self.center += 1;
            }
        }
        let next = self.center.max(0) as u64;
        let keep = next.saturating_sub(self.half as u64).min(self.received);
        let drop_floats = (keep - self.first) as usize * self.channels;
        self.head += drop_floats;
        self.first = keep;
        if self.head >= 8192 * self.channels && self.head * 2 >= self.data.len() {
            self.data.drain(..self.head);
            self.head = 0;
        }
    }

    fn reset(&mut self) {
        self.data.clear();
        self.head = 0;
        self.first = 0;
        self.received = 0;
        self.produced = 0;
        self.center = 0;
        self.rem = 0;
    }
}

#[inline]
fn dot_f32(a: &[f32], b: &[f32]) -> f32 {
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        let mut i = 0;
        // SAFETY: `i + 4 <= len` ensures both 4-float loads are in bounds.
        unsafe {
            let mut acc0 = vdupq_n_f32(0.0);
            let mut acc1 = vdupq_n_f32(0.0);
            let len = a.len().min(b.len());
            while i + 8 <= len {
                acc0 = vfmaq_f32(acc0, vld1q_f32(a.as_ptr().add(i)), vld1q_f32(b.as_ptr().add(i)));
                acc1 = vfmaq_f32(acc1, vld1q_f32(a.as_ptr().add(i + 4)), vld1q_f32(b.as_ptr().add(i + 4)));
                i += 8;
            }
            let mut acc = vaddq_f32(acc0, acc1);
            if i + 4 <= len {
                acc = vfmaq_f32(acc, vld1q_f32(a.as_ptr().add(i)), vld1q_f32(b.as_ptr().add(i)));
                i += 4;
            }
            let mut sum = vaddvq_f32(acc);
            while i < len {
                sum += *a.get_unchecked(i) * *b.get_unchecked(i);
                i += 1;
            }
            return sum;
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut s0 = 0.0f32;
        let mut s1 = 0.0f32;
        let mut s2 = 0.0f32;
        let mut s3 = 0.0f32;
        let mut ca = a.chunks_exact(4);
        let mut cb = b.chunks_exact(4);
        for (xa, xb) in (&mut ca).zip(&mut cb) {
            s0 += xa[0] * xb[0];
            s1 += xa[1] * xb[1];
            s2 += xa[2] * xb[2];
            s3 += xa[3] * xb[3];
        }
        let mut sum = (s0 + s1) + (s2 + s3);
        for (&xa, &xb) in ca.remainder().iter().zip(cb.remainder()) {
            sum += xa * xb;
        }
        sum
    }
}

#[inline]
fn dot_stereo_f32(interleaved: &[f32], weights: &[f32]) -> (f32, f32) {
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        let len = (interleaved.len() / 2).min(weights.len());
        let mut i = 0;
        // SAFETY: `i + 8 <= len` / `i + 4 <= len` ensures stereo frames and weights are in bounds.
        unsafe {
            let sp = interleaved.as_ptr();
            let wp = weights.as_ptr();
            let mut acc_l0 = vdupq_n_f32(0.0);
            let mut acc_r0 = vdupq_n_f32(0.0);
            let mut acc_l1 = vdupq_n_f32(0.0);
            let mut acc_r1 = vdupq_n_f32(0.0);
            while i + 8 <= len {
                let lr0 = vld2q_f32(sp.add(i * 2));
                let w0 = vld1q_f32(wp.add(i));
                let lr1 = vld2q_f32(sp.add((i + 4) * 2));
                let w1 = vld1q_f32(wp.add(i + 4));
                acc_l0 = vfmaq_f32(acc_l0, lr0.0, w0);
                acc_r0 = vfmaq_f32(acc_r0, lr0.1, w0);
                acc_l1 = vfmaq_f32(acc_l1, lr1.0, w1);
                acc_r1 = vfmaq_f32(acc_r1, lr1.1, w1);
                i += 8;
            }
            let mut acc_l = vaddq_f32(acc_l0, acc_l1);
            let mut acc_r = vaddq_f32(acc_r0, acc_r1);
            while i + 4 <= len {
                let lr = vld2q_f32(sp.add(i * 2));
                let w = vld1q_f32(wp.add(i));
                acc_l = vfmaq_f32(acc_l, lr.0, w);
                acc_r = vfmaq_f32(acc_r, lr.1, w);
                i += 4;
            }
            let mut l = vaddvq_f32(acc_l);
            let mut r = vaddvq_f32(acc_r);
            while i < len {
                let w = *wp.add(i);
                l += *sp.add(i * 2) * w;
                r += *sp.add(i * 2 + 1) * w;
                i += 1;
            }
            return (l, r);
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let mut l = 0.0f32;
        let mut r = 0.0f32;
        for (pair, &w) in interleaved.chunks_exact(2).zip(weights) {
            l += pair[0] * w;
            r += pair[1] * w;
        }
        (l, r)
    }
}
