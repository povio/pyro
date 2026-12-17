//! Stateful decoding of elementary audio packets for WebCodecs. Container
//! parsing stays in the whole-file decoder; packet descriptions supply the
//! headers that a container demuxer would otherwise have extracted.

use bytes::Bytes;
use symphonia::core::audio::{Audio, Channels as ChannelLayout, GenericAudioBufferRef};
use symphonia::core::codecs::audio::{well_known::*, AudioCodecId, AudioCodecParameters, AudioDecoder};
use symphonia::core::packet::PacketRef;
use symphonia::core::units::{Duration, Timestamp};

use super::{Channels, Decoded, MAX_CHANNELS, MAX_FRAMES};

/// One output with a timestamp in microseconds.
pub struct PacketOutput {
    pub timestamp: i64,
    pub audio: PacketAudio,
}

pub enum PacketAudio {
    Planar(Decoded),
    /// Native-endian sample bytes. Integer samples are interleaved and
    /// floating point samples are planar.
    Pcm {
        format: PcmFormat,
        sample_rate: u32,
        channels: u32,
        frames: u32,
        data: Bytes,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcmFormat {
    U8,
    S16,
    S32,
    F32Planar,
}

#[derive(Clone, Copy)]
enum Codec {
    Linear { format: PcmFormat, width: usize },
    G711(AudioCodecId),
    Aac,
    Mp3,
    Flac,
    Vorbis,
    Opus,
}

impl Codec {
    fn parse(name: &str) -> Option<Self> {
        let pcm = |format, width| Self::Linear { format, width };
        Some(match name {
            "pcm-u8" => pcm(PcmFormat::U8, 1),
            "pcm-s16" => pcm(PcmFormat::S16, 2),
            "pcm-s24" => pcm(PcmFormat::S32, 3),
            "pcm-s32" => pcm(PcmFormat::S32, 4),
            "pcm-f32" => pcm(PcmFormat::F32Planar, 4),
            "alaw" => Self::G711(CODEC_ID_PCM_ALAW),
            "ulaw" => Self::G711(CODEC_ID_PCM_MULAW),
            "mp4a.40.2" | "mp4a.40.02" | "mp4a.67" => Self::Aac,
            "mp3" | "mp4a.69" | "mp4a.6B" => Self::Mp3,
            "flac" => Self::Flac,
            "vorbis" => Self::Vorbis,
            "opus" => Self::Opus,
            _ => return None,
        })
    }
}

enum Backend {
    Linear { format: PcmFormat, width: usize, rate: u32, channels: u32 },
    Audio(Box<dyn AudioDecoder>),
    // Without a description, each AAC packet has a self-describing ADTS
    // header. Retain the decoder between frames with the same configuration.
    Adts(Option<([u8; 2], Box<dyn AudioDecoder>)>),
    Opus { decoder: opus_pure::OpusMSDecoder, channels: usize, gain: f32, scratch: Vec<f32> },
}

pub struct PacketDecoder {
    backend: Backend,
    pcm_frame_bytes: Option<usize>,
    first_mp3: bool,
    priming_frames: usize,
    /// Timestamp of the first packet that produced no output (codec priming: Vorbis needs two packets,
    /// Opus drops its pre-skip). Cleared by the next output and by `flush`.
    primed_at: Option<i64>,
}

impl PacketDecoder {
    /// Capability query, before initialization with codec-specific headers.
    /// AAC, FLAC, Vorbis and MP3 signal their actual format in the bitstream.
    pub fn supports(codec: &str, sample_rate: u32, channels: u32) -> bool {
        if sample_rate == 0 || channels == 0 {
            return false;
        }
        match Codec::parse(codec) {
            Some(Codec::Linear { .. } | Codec::G711(_)) => channels as usize <= MAX_CHANNELS,
            Some(Codec::Opus) => channels <= 8,
            Some(_) => true,
            None => false,
        }
    }

    pub fn new(codec: &str, sample_rate: u32, channels: u32, description: Option<&[u8]>) -> Result<Self, String> {
        if !Self::supports(codec, sample_rate, channels) {
            return Err("unsupported audio decoder configuration".into());
        }
        let codec = Codec::parse(codec).ok_or("unknown audio codec")?;
        let mut pcm_frame_bytes = None;
        let mut priming_frames = 0;
        let backend = match codec {
            Codec::Linear { format, width } => Backend::Linear { format, width, rate: sample_rate, channels },
            Codec::G711(id) => {
                let mut params = AudioCodecParameters::new();
                params
                    .for_codec(id)
                    .with_sample_rate(sample_rate)
                    .with_channels(ChannelLayout::Discrete(channels as u16));
                pcm_frame_bytes = Some(channels as usize);
                Backend::Audio(make_decoder(&params)?)
            }
            Codec::Aac => match description {
                Some(asc) => Backend::Audio(decoder_with_header(CODEC_ID_AAC, asc)?),
                None => Backend::Adts(None),
            },
            Codec::Flac => {
                let data = description.ok_or("FLAC requires a STREAMINFO description")?;
                // The registration includes the fLaC marker and metadata block
                // header. Symphonia expects just the 34-byte STREAMINFO body.
                if data.len() < 42 || &data[..4] != b"fLaC" || data[4] & 0x7f != 0 || data[5..8] != [0, 0, 34] {
                    return Err("invalid FLAC STREAMINFO description".into());
                }
                Backend::Audio(decoder_with_header(CODEC_ID_FLAC, &data[8..42])?)
            }
            Codec::Vorbis => {
                let data = description.ok_or("Vorbis requires a Xiph-laced description")?;
                if data.first() != Some(&2) {
                    return Err("invalid Vorbis header count".into());
                }
                Backend::Audio(decoder_with_header(CODEC_ID_VORBIS, data)?)
            }
            Codec::Mp3 => {
                let mut params = AudioCodecParameters::new();
                params.for_codec(CODEC_ID_MP3);
                Backend::Audio(make_decoder(&params)?)
            }
            Codec::Opus => {
                let (channels, family, gain) = if let Some(head) = description {
                    if head.len() < 19 || &head[..8] != b"OpusHead" || head[8] >> 4 != 0 {
                        return Err("invalid Opus identification header".into());
                    }
                    let channels = usize::from(head[9]);
                    let family = head[18];
                    let layout = opus_pure::ChannelLayout::surround(channels, family).map_err(|e| e.to_string())?;
                    if family != 0
                        && (head.get(19) != Some(&(layout.nb_streams as u8))
                            || head.get(20) != Some(&(layout.nb_coupled_streams as u8))
                            || head.get(21..21 + channels) != Some(layout.mapping.as_slice()))
                    {
                        return Err("unsupported Opus channel mapping".into());
                    }
                    priming_frames = usize::from(u16::from_le_bytes([head[10], head[11]]));
                    let gain_db = f32::from(i16::from_le_bytes([head[16], head[17]])) / 256.0;
                    (channels, family, 10.0_f32.powf(gain_db / 20.0))
                } else {
                    (channels as usize, 0, 1.0)
                };
                let decoder = opus_pure::OpusMSDecoder::new(48_000, channels, family).map_err(|e| e.to_string())?;
                Backend::Opus { decoder, channels, gain, scratch: vec![0.0; 5760 * channels] }
            }
        };
        Ok(Self { backend, pcm_frame_bytes, first_mp3: matches!(codec, Codec::Mp3), priming_frames, primed_at: None })
    }

    /// A packet may only prime the decoder's overlap window and emit no
    /// frames. Every output carries its decoded sample rate and channel count.
    pub fn decode(&mut self, timestamp: i64, data: Bytes) -> Result<Option<PacketOutput>, String> {
        if data.is_empty() {
            return Err("empty audio packet".into());
        }
        if let Some(width) = self.pcm_frame_bytes {
            if data.len() % width != 0 || data.len() / width > MAX_FRAMES {
                return Err("PCM packet does not contain a supported number of complete frames".into());
            }
        }
        let mut audio = match &mut self.backend {
            Backend::Linear { format, width, rate, channels } => {
                let audio = linear_pcm(*format, *width, *rate, *channels, data)?;
                return Ok(Some(PacketOutput { timestamp, audio }));
            }
            Backend::Audio(decoder) => decode_symphonia(decoder.as_mut(), &data)?,
            Backend::Adts(active) => {
                let (asc, payload) = adts_frame(&data)?;
                if active.as_ref().is_none_or(|(config, _)| *config != asc) {
                    *active = Some((asc, decoder_with_header(CODEC_ID_AAC, &asc)?));
                }
                let (_, decoder) = active.as_mut().expect("ADTS configuration established");
                decode_symphonia(decoder.as_mut(), payload)?
            }
            Backend::Opus { decoder, channels, gain, scratch } => {
                let frames = decoder.decode(&data, 5760, scratch).map_err(|e| e.to_string())?;
                let pcm = &mut scratch[..frames * *channels];
                if *gain != 1.0 {
                    pcm.iter_mut().for_each(|sample| *sample *= *gain);
                }
                let mut out = Channels::default();
                out.push_interleaved(pcm, *channels);
                Decoded { sample_rate: 48_000, channels: out.0 }
            }
        };
        if std::mem::take(&mut self.first_mp3) {
            if let Some(delay) = mp3_encoder_delay(&data) {
                self.priming_frames = delay;
                // A Xing/Info frame is metadata, preceding the audio frames.
                return Ok(None);
            }
        }
        let discard = audio.len().min(self.priming_frames);
        self.priming_frames -= discard;
        if discard == audio.len() {
            self.primed_at.get_or_insert(timestamp);
            return Ok(None);
        }
        for plane in &mut audio.channels {
            plane.drain(..discard);
        }
        let rate = i64::from(audio.sample_rate);
        let micros = (discard as i64 * 1_000_000 + rate / 2) / rate;
        // The first output keeps the stream's first timestamp when that is not negative (a packet that
        // only primed the decoder, as in Vorbis, owns it), and a negative start moves forward by the
        // primed duration: WPT audioDecoder-codec-specific "positive/negative timestamp".
        let start = self.primed_at.take().unwrap_or(timestamp);
        let timestamp = if start >= 0 { start } else { timestamp.saturating_add(micros) };
        Ok(Some(PacketOutput { timestamp, audio: PacketAudio::Planar(audio) }))
    }

    /// These decoders have no delayed PCM to drain. Flush resets overlap
    /// and prediction history before the next key chunk; codec configuration
    /// priming is not reapplied.
    pub fn flush(&mut self) -> Result<(), String> {
        self.primed_at = None;
        match &mut self.backend {
            Backend::Linear { .. } => (),
            Backend::Audio(decoder) => decoder.reset(),
            Backend::Adts(active) => *active = None,
            Backend::Opus { decoder, .. } => decoder.reset_state().map_err(|e| e.to_string())?,
        }
        Ok(())
    }
}

/// Linear PCM is already decoded. In particular, converting interleaved s32
/// to float here would irreversibly discard low bits before AudioData.copyTo.
fn linear_pcm(
    format: PcmFormat,
    width: usize,
    sample_rate: u32,
    channels: u32,
    data: Bytes,
) -> Result<PacketAudio, String> {
    let frame_bytes = width * channels as usize;
    let frames = data.len() / frame_bytes;
    if data.len() % frame_bytes != 0 || frames > MAX_FRAMES {
        return Err("PCM packet does not contain a supported number of complete frames".into());
    }

    let bytes = if width == 3 {
        // WebCodecs has no s24 AudioSampleFormat. Align the original bits to
        // the high end of s32: e.g. signed 24-bit -1 becomes signed 32-bit -256.
        let capacity = (data.len() / 3).checked_mul(4).ok_or("decoded PCM is too large")?;
        let mut widened = Vec::new();
        widened.try_reserve_exact(capacity).map_err(|_| "decoded PCM is too large")?;
        for sample in data.chunks_exact(3) {
            let v = i32::from_le_bytes([0, sample[0], sample[1], sample[2]]);
            widened.extend_from_slice(&v.to_ne_bytes());
        }
        Bytes::from(widened)
    } else if format == PcmFormat::F32Planar && channels > 1 {
        let mut planes: Vec<u8> = Vec::new();
        planes.try_reserve_exact(data.len()).map_err(|_| "decoded PCM is too large")?;
        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        if channels == 2 && frames > 0 {
            use std::arch::aarch64::*;
            let plane_bytes = frames * 4;
            // SAFETY: `planes` has exact capacity `data.len() == 2 * plane_bytes`, and every byte is written below.
            unsafe {
                let dst = planes.as_mut_ptr();
                let dst0 = dst as *mut f32;
                let dst1 = dst.add(plane_bytes) as *mut f32;
                let src = data.as_ptr() as *const f32;
                let mut i = 0usize;
                while i + 4 <= frames {
                    let lr = vld2q_f32(src.add(i * 2));
                    vst1q_f32(dst0.add(i), lr.0);
                    vst1q_f32(dst1.add(i), lr.1);
                    i += 4;
                }
                while i < frames {
                    *dst0.add(i) = *src.add(i * 2);
                    *dst1.add(i) = *src.add(i * 2 + 1);
                    i += 1;
                }
                planes.set_len(data.len());
            }
            return Ok(PacketAudio::Pcm { format, sample_rate, channels, frames: frames as u32, data: Bytes::from(planes) });
        }
        for channel in 0..channels as usize {
            for frame in data.chunks_exact(frame_bytes) {
                let offset = channel * 4;
                let word = u32::from_le_bytes(frame[offset..offset + 4].try_into().expect("whole f32 sample"));
                planes.extend_from_slice(&word.to_ne_bytes());
            }
        }
        Bytes::from(planes)
    } else if cfg!(target_endian = "big") && width > 1 {
        let mut native = Vec::new();
        native.try_reserve_exact(data.len()).map_err(|_| "decoded PCM is too large")?;
        for sample in data.chunks_exact(width) {
            native.extend(sample.iter().rev().copied());
        }
        Bytes::from(native)
    } else {
        data
    };
    Ok(PacketAudio::Pcm { format, sample_rate, channels, frames: frames as u32, data: bytes })
}

fn make_decoder(params: &AudioCodecParameters) -> Result<Box<dyn AudioDecoder>, String> {
    symphonia::default::get_codecs().make_audio_decoder(params, &Default::default()).map_err(|e| e.to_string())
}

fn decoder_with_header(id: AudioCodecId, header: &[u8]) -> Result<Box<dyn AudioDecoder>, String> {
    let mut params = AudioCodecParameters::new();
    params.for_codec(id).with_extra_data(header.into());
    make_decoder(&params)
}

fn decode_symphonia(decoder: &mut dyn AudioDecoder, data: &[u8]) -> Result<Decoded, String> {
    // These elementary codecs derive the duration from their frames. PTS
    // association is managed by PacketDecoder in WebCodecs microseconds.
    let packet = PacketRef::new(0, Timestamp::ZERO, Duration::ZERO, data);
    let buffer = decoder.decode_ref(&packet).map_err(|e| e.to_string())?;
    let rate = buffer.spec().rate();
    let channels = match buffer {
        GenericAudioBufferRef::F32(buf) => {
            let n = buf.num_planes();
            let mut ch = Vec::with_capacity(n);
            for i in 0..n {
                ch.push(buf.plane(i).map_or_else(Vec::new, |p| p.to_vec()));
            }
            ch
        }
        other => {
            let mut ch = Vec::new();
            other.copy_to_vecs_planar::<f32>(&mut ch);
            ch
        }
    };
    Ok(Decoded { sample_rate: rate, channels })
}

/// Turn an AAC-LC ADTS frame into its AudioSpecificConfig and raw data block.
fn adts_frame(frame: &[u8]) -> Result<([u8; 2], &[u8]), String> {
    if frame.len() < 7 || frame[0] != 0xff || frame[1] & 0xf6 != 0xf0 {
        return Err("invalid ADTS syncword or layer".into());
    }
    let object_type = (frame[2] >> 6) + 1;
    let frequency = (frame[2] >> 2) & 0xf;
    let channels = ((frame[2] & 1) << 2) | (frame[3] >> 6);
    if object_type != 2 || frequency > 12 || !(1..=2).contains(&channels) || frame[6] & 3 != 0 {
        return Err("unsupported ADTS profile, channels, or block count".into());
    }
    let length = (usize::from(frame[3] & 3) << 11) | (usize::from(frame[4]) << 3) | usize::from(frame[5] >> 5);
    let header_len = if frame[1] & 1 == 0 { 9 } else { 7 };
    if length != frame.len() || length <= header_len {
        return Err("invalid ADTS frame length".into());
    }
    Ok(([(object_type << 3) | (frequency >> 1), (frequency << 7) | (channels << 3)], &frame[header_len..]))
}

/// Read the encoder delay only from an initial Layer III Xing/Info frame with
/// a LAME-compatible extension. The offset depends on MPEG version and mode.
fn mp3_encoder_delay(frame: &[u8]) -> Option<usize> {
    let header = frame.get(..4)?;
    if header[0] != 0xff || header[1] & 0xe6 != 0xe2 {
        return None;
    }
    let mpeg1 = header[1] & 0x18 == 0x18;
    let mono = header[3] >> 6 == 3;
    let side_info = match (mpeg1, mono) {
        (true, false) => 32,
        (false, true) => 9,
        _ => 17,
    };
    let info = frame.get(4 + side_info..)?;
    if !matches!(info.get(..4)?, b"Xing" | b"Info") {
        return None;
    }
    let flags = u32::from_be_bytes(info.get(4..8)?.try_into().ok()?);
    let mut pos = 8;
    for (bit, bytes) in [(1, 4), (2, 4), (4, 100), (8, 4)] {
        if flags & bit != 0 {
            pos += bytes;
        }
    }
    let lame = info.get(pos..pos + 24)?;
    if !matches!(lame.get(..4)?, b"LAME" | b"Lavf" | b"Lavc") {
        return None;
    }
    Some((usize::from(lame[21]) << 4) | usize::from(lame[22] >> 4))
}
