//! Incremental MPEG Audio (MP3 and ADTS AAC) byte-stream parser for Media Source Extensions
//! (W3C MSE MPEG Audio Byte Stream Format).
use bytes::{Buf, Bytes, BytesMut};

use super::{Error, Event, Result, Sample, Track};

const MAX_BUFFER: usize = 32 << 20;

const MP3_SR: [[u32; 3]; 4] = [
    [11025, 12000, 8000],  // MPEG 2.5
    [0, 0, 0],             // reserved
    [22050, 24000, 16000], // MPEG 2
    [44100, 48000, 32000], // MPEG 1
];

const MP3_BR_V1_L1: [u32; 16] =
    [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448, 0];
const MP3_BR_V1_L2: [u32; 16] =
    [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 0];
const MP3_BR_V1_L3: [u32; 16] =
    [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0];
const MP3_BR_V2_L1: [u32; 16] =
    [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256, 0];
const MP3_BR_V2_L23: [u32; 16] =
    [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0];

const AAC_SR: [u32; 13] =
    [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

pub struct MpegAudioParser {
    aac: bool,
    input: BytesMut,
    initialized: Option<(u32, u32)>,
    next_pts: f64,
}

impl MpegAudioParser {
    pub fn new(aac: bool) -> Self {
        Self { aac, input: BytesMut::new(), initialized: None, next_pts: 0.0 }
    }

    pub fn reset(&mut self) {
        self.input.clear();
        self.initialized = None;
        self.next_pts = 0.0;
    }

    pub fn buffered_bytes(&self) -> usize {
        self.input.len()
    }

    pub fn partial_segment(&self) -> bool {
        !self.input.is_empty()
    }

    pub fn append(&mut self, data: &[u8]) -> Result<Vec<Event>> {
        if self.input.len().saturating_add(data.len()) > MAX_BUFFER {
            return Err(Error::Quota);
        }
        self.input.extend_from_slice(data);
        let mut events = Vec::new();
        let mut samples = Vec::new();

        loop {
            if self.input.is_empty() {
                break;
            }
            // Skip ID3v2 metadata tags (W3C MSE MPEG Audio Byte Stream Format §4).
            if self.input.len() >= 3 && &self.input[..3] == b"ID3" {
                if self.input.len() < 10 {
                    break;
                }
                let size = (((self.input[6] & 0x7f) as usize) << 21)
                    | (((self.input[7] & 0x7f) as usize) << 14)
                    | (((self.input[8] & 0x7f) as usize) << 7)
                    | ((self.input[9] & 0x7f) as usize);
                let footer = if (self.input[5] & 0x10) != 0 { 10 } else { 0 };
                let total = 10 + size + footer;
                if self.input.len() < total {
                    break;
                }
                self.input.advance(total);
                continue;
            }
            // Skip trailing ID3v1 tag if present.
            if self.input.len() >= 3 && &self.input[..3] == b"TAG" {
                if self.input.len() < 128 {
                    break;
                }
                self.input.advance(128);
                continue;
            }

            if self.aac {
                if self.input.len() < 7 {
                    break;
                }
                let b0 = self.input[0];
                let b1 = self.input[1];
                if b0 != 0xFF || (b1 & 0xF6) != 0xF0 {
                    return Err(Error::Invalid);
                }
                let b2 = self.input[2];
                let b3 = self.input[3];
                let b4 = self.input[4];
                let b5 = self.input[5];
                let profile = ((b2 >> 6) & 3) + 1;
                let sr_idx = ((b2 >> 2) & 0x0F) as usize;
                let Some(&sample_rate) = AAC_SR.get(sr_idx) else {
                    return Err(Error::Invalid);
                };
                let ch_cfg = (((b2 & 1) << 2) | ((b3 >> 6) & 3)) as u32;
                let channels = match ch_cfg {
                    1..=6 => ch_cfg,
                    7 => 8,
                    _ => return Err(Error::Invalid),
                };
                let frame_len = (((b3 & 3) as usize) << 11) | ((b4 as usize) << 3) | ((b5 >> 5) as usize);
                let hdr_len = if (b1 & 1) == 0 { 9 } else { 7 };
                if frame_len <= hdr_len {
                    return Err(Error::Invalid);
                }
                if self.input.len() < frame_len {
                    break;
                }
                if self.initialized != Some((sample_rate, channels)) {
                    if !samples.is_empty() {
                        events.push(Event::Samples(std::mem::take(&mut samples)));
                    }
                    let asc = [
                        ((profile << 3) | ((sr_idx as u8) >> 1)),
                        ((((sr_idx as u8) & 1) << 7) | ((ch_cfg as u8) << 3)),
                    ];
                    let track = Track {
                        id: 1,
                        codec: "mp4a.40.2".into(),
                        description: Bytes::copy_from_slice(&asc),
                        timescale: sample_rate,
                        width: 0,
                        height: 0,
                        sample_rate,
                        channels,
                        protection: None,
                    };
                    events.push(Event::Init(vec![track], None));
                    self.initialized = Some((sample_rate, channels));
                }
                let mut frame = self.input.split_to(frame_len).freeze();
                frame.advance(hdr_len);
                let duration = 1024.0 / f64::from(sample_rate);
                let pts = self.next_pts;
                self.next_pts += duration;
                samples.push(Sample { track_id: 1, dts: pts, pts, duration, key: true, data: frame, enc: None });
            } else {
                if self.input.len() < 4 {
                    break;
                }
                let b0 = self.input[0];
                let b1 = self.input[1];
                if b0 != 0xFF || (b1 & 0xE0) != 0xE0 {
                    return Err(Error::Invalid);
                }
                let version = ((b1 >> 3) & 3) as usize;
                let layer = ((b1 >> 1) & 3) as usize;
                let b2 = self.input[2];
                let b3 = self.input[3];
                let br_idx = ((b2 >> 4) & 0x0F) as usize;
                let sr_idx = ((b2 >> 2) & 3) as usize;
                let padding = ((b2 >> 1) & 1) as usize;
                if version == 1 || layer == 0 || br_idx == 0 || br_idx == 15 || sr_idx == 3 {
                    return Err(Error::Invalid);
                }
                let sample_rate = MP3_SR[version][sr_idx];
                let bitrate_kbps = match (version == 3, layer) {
                    (true, 3) => MP3_BR_V1_L1[br_idx],
                    (true, 2) => MP3_BR_V1_L2[br_idx],
                    (true, 1) => MP3_BR_V1_L3[br_idx],
                    (false, 3) => MP3_BR_V2_L1[br_idx],
                    (false, 1 | 2) => MP3_BR_V2_L23[br_idx],
                    _ => return Err(Error::Invalid),
                };
                if sample_rate == 0 || bitrate_kbps == 0 {
                    return Err(Error::Invalid);
                }
                let samples_per_frame: usize = match layer {
                    3 => 384,
                    2 => 1152,
                    1 => if version == 3 { 1152 } else { 576 },
                    _ => return Err(Error::Invalid),
                };
                let bitrate = (bitrate_kbps as usize) * 1000;
                let frame_len = if layer == 3 {
                    (12 * bitrate / (sample_rate as usize) + padding) * 4
                } else {
                    (samples_per_frame / 8) * bitrate / (sample_rate as usize) + padding
                };
                if frame_len < 4 {
                    return Err(Error::Invalid);
                }
                if self.input.len() < frame_len {
                    break;
                }
                let channels = if (b3 >> 6) == 3 { 1 } else { 2 };
                if self.initialized != Some((sample_rate, channels)) {
                    if !samples.is_empty() {
                        events.push(Event::Samples(std::mem::take(&mut samples)));
                    }
                    let track = Track {
                        id: 1,
                        codec: "mp3".into(),
                        description: Bytes::new(),
                        timescale: sample_rate,
                        width: 0,
                        height: 0,
                        sample_rate,
                        channels,
                        protection: None,
                    };
                    events.push(Event::Init(vec![track], None));
                    self.initialized = Some((sample_rate, channels));
                }
                let frame = self.input.split_to(frame_len).freeze();
                let duration = (samples_per_frame as f64) / f64::from(sample_rate);
                let pts = self.next_pts;
                self.next_pts += duration;
                samples.push(Sample { track_id: 1, dts: pts, pts, duration, key: true, data: frame, enc: None });
            }
        }

        if !samples.is_empty() {
            events.push(Event::Samples(samples));
        }
        Ok(events)
    }
}
