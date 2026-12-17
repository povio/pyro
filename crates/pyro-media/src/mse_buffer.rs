//! Coded frame processing for fragmented MP4 SourceBuffers. Packets retain
//! the decoder configuration in effect when they were appended.
use std::cell::RefCell;
use std::mem::size_of;
use std::sync::Arc;

use crate::mse::{Encrypted, Error, Event, Mp4Parser, MpegAudioParser, Sample, Track, WebmParser};

const BUFFER_LIMIT: usize = 64 << 20;
const TIME_EPSILON: f64 = 1e-9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppendMode {
    Segments,
    Sequence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BufferError {
    Invalid,
    Unsupported,
    Quota,
}

impl From<Error> for BufferError {
    fn from(e: Error) -> Self {
        match e {
            Error::Invalid => Self::Invalid,
            Error::Unsupported => Self::Unsupported,
            Error::Quota => Self::Quota,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Container {
    Mp4,
    Webm,
    Mp3,
    Aac,
}

#[derive(Clone, Debug)]
pub struct MediaType {
    video: bool,
    audio: bool,
    container: Container,
    generate_timestamps: bool,
}

fn is_avc(codec: &str) -> bool {
    (codec.starts_with("avc1.") || codec.starts_with("avc3."))
        && crate::video::PacketConfig::parse(codec, None).is_some()
}

fn is_aac(codec: &str) -> bool {
    matches!(codec, "mp4a.40.2" | "mp4a.40.02" | "mp4a.40.5" | "mp4a.40.05" | "mp4a.67")
}

fn is_mp4_audio(codec: &str) -> bool {
    is_aac(codec) || matches!(codec, "Opus" | "opus" | "fLaC" | "flac")
}

fn is_webm_video(codec: &str) -> bool {
    crate::video::VPX
        && (matches!(codec, "vp8" | "vp8.0" | "vp9")
            || (codec.starts_with("vp09.") && crate::video::PacketConfig::parse(codec, None).is_some()))
}

fn is_webm_audio(codec: &str) -> bool {
    matches!(codec, "vorbis" | "opus")
}

impl MediaType {
    pub fn has_audio(&self) -> bool {
        self.audio
    }

    pub fn has_video(&self) -> bool {
        self.video
    }

    pub fn generates_timestamps(&self) -> bool {
        self.generate_timestamps
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::parse_inner(value, true)
    }

    pub fn parse_for_buffer(value: &str) -> Option<Self> {
        Self::parse_inner(value, false)
    }

    fn parse_inner(value: &str, require_webm_codecs: bool) -> Option<Self> {
        let mut params = value.split(';');
        let essence = params.next()?.trim();
        let (video_container, container) = if essence.eq_ignore_ascii_case("video/mp4") {
            (true, Container::Mp4)
        } else if essence.eq_ignore_ascii_case("audio/mp4") {
            (false, Container::Mp4)
        } else if essence.eq_ignore_ascii_case("video/webm") {
            (true, Container::Webm)
        } else if essence.eq_ignore_ascii_case("audio/webm") {
            (false, Container::Webm)
        } else if essence.eq_ignore_ascii_case("audio/mpeg") {
            (false, Container::Mp3)
        } else if essence.eq_ignore_ascii_case("audio/aac") {
            (false, Container::Aac)
        } else {
            return None;
        };
        let mut codecs = None;
        for param in params {
            let (name, raw) = param.trim().split_once('=')?;
            let raw = raw.trim();
            let val = if raw.starts_with('"') { raw.strip_prefix('"')?.strip_suffix('"')? } else { raw };
            if name.trim().eq_ignore_ascii_case("codecs") {
                if codecs.replace(val).is_some() {
                    return None;
                }
            }
        }
        if matches!(container, Container::Mp3 | Container::Aac) {
            // W3C MSE MPEG Audio Byte Stream Format: `audio/mpeg` and `audio/aac` take no codecs parameter
            // and have the generate timestamps flag set to true.
            return codecs.is_none().then_some(Self {
                video: false,
                audio: true,
                container,
                generate_timestamps: true,
            });
        }
        // RFC 6381 makes codecs optional for MP4; MSE WebM Byte Stream Format requires `codecs` in `isTypeSupported`.
        let webm = container == Container::Webm;
        let Some(codecs) = codecs else {
            if webm && require_webm_codecs {
                return None;
            }
            if webm {
                return Some(Self {
                    video: video_container,
                    audio: !video_container,
                    container,
                    generate_timestamps: false,
                });
            }
            return Some(Self {
                video: video_container && crate::video::H264,
                audio: true,
                container,
                generate_timestamps: false,
            });
        };
        let mut format = Self { video: false, audio: false, container, generate_timestamps: false };
        for codec in codecs.split(',').map(str::trim) {
            if webm {
                if video_container && is_webm_video(codec) {
                    format.video = true;
                } else if is_webm_audio(codec) {
                    format.audio = true;
                } else {
                    return None;
                }
            } else if video_container && is_avc(codec) {
                format.video = true;
            } else if is_mp4_audio(codec) {
                format.audio = true;
            } else {
                return None;
            }
        }
        Some(format)
    }
}

#[derive(Clone)]
pub struct BufferedSample {
    pub sample: Sample,
    pub config: Arc<Track>,
}

pub struct TrackBuffer {
    config: Arc<Track>,
    samples: Vec<BufferedSample>,
    need_key: bool,
    last_decode: Option<(f64, f64)>,
    group_highest: Option<f64>,
    end: f64,
    sample_bytes: usize,
    /// The longest frame this track has held: Chrome's fudge room around buffered data is twice
    /// the largest interbuffer distance seen (it never shrinks when frames are removed).
    max_duration: f64,
    max_reorder: f64,
    cached_ranges: RefCell<Option<Vec<(f64, f64)>>>,
}

impl TrackBuffer {
    fn new(config: Track) -> Self {
        Self {
            config: Arc::new(config),
            samples: Vec::new(),
            need_key: true,
            last_decode: None,
            group_highest: None,
            end: 0.,
            sample_bytes: 0,
            max_duration: 0.,
            max_reorder: 0.,
            cached_ranges: RefCell::new(None),
        }
    }

    /// Twice the longest frame held so far (or the B-frame reorder depth for reordered video):
    /// how far from buffered data a position still counts as inside it (`SourceBufferRange::CanSeekTo`).
    pub fn fudge_room(&self) -> f64 {
        (2. * self.max_duration).max(self.max_reorder)
    }

    pub fn track(&self) -> &Track {
        &self.config
    }

    pub fn samples(&self) -> &[BufferedSample] {
        &self.samples
    }

    fn reset_group(&mut self) {
        self.need_key = true;
        self.last_decode = None;
        self.group_highest = None;
    }

    fn remove_matching_in_dts_window(
        &mut self,
        min_dts: f64,
        max_dts: f64,
        mut remove: impl FnMut(&Sample) -> bool,
    ) {
        let lo = self.samples.partition_point(|v| v.sample.dts < min_dts);
        let mut first_match = None;
        for (offset, stored) in self.samples[lo..].iter().enumerate() {
            let s = &stored.sample;
            if s.dts > max_dts {
                break;
            }
            if remove(s) {
                first_match = Some(lo + offset);
                break;
            }
        }
        let Some(first) = first_match else { return };
        self.cached_ranges.get_mut().take();

        // Compact only the affected slice `[first..]` until past `max_dts` and at a keyframe.
        let mut dependent = false;
        let mut removed = 0usize;
        let mut removed_max_end = 0.0f64;
        let mut write = first;
        let mut read = first;
        let len = self.samples.len();
        while read < len {
            let s = &self.samples[read].sample;
            if s.dts > max_dts && s.key {
                break;
            }
            dependent = remove(s) || (dependent && !s.key);
            if dependent {
                removed += s.data.len();
                removed_max_end = removed_max_end.max(s.pts + s.duration);
            } else {
                if write != read {
                    self.samples.swap(write, read);
                }
                write += 1;
            }
            read += 1;
        }
        if write < read {
            self.samples.drain(write..read);
        }
        self.sample_bytes -= removed;
        if self.samples.capacity() > self.samples.len().saturating_mul(3).max(32) {
            self.samples.shrink_to_fit();
        }
        if removed_max_end >= self.end - TIME_EPSILON {
            self.end = self.samples.iter().map(|v| v.sample.pts + v.sample.duration).fold(0., f64::max);
        }
    }

    fn remove_matching(&mut self, mut remove: impl FnMut(&Sample) -> bool) {
        self.cached_ranges.get_mut().take();
        // The following dependent pictures cannot be decoded without their
        // reference. Follow decode order, including for reordered pictures.
        let mut dependent = false;
        let mut end: f64 = 0.;
        let mut removed = 0;
        self.samples.retain(|stored| {
            let s = &stored.sample;
            dependent = remove(s) || (dependent && !s.key);
            if dependent {
                removed += s.data.len();
                false
            } else {
                end = end.max(s.pts + s.duration);
                true
            }
        });
        self.sample_bytes -= removed;
        if self.samples.capacity() > self.samples.len().saturating_mul(3).max(32) {
            self.samples.shrink_to_fit();
        }
        self.end = end;
    }

    fn remove(&mut self, start: f64, end: f64) {
        let next_key = self
            .samples
            .iter()
            .map(|s| &s.sample)
            .filter(|s| s.key && s.pts >= end)
            .map(|s| s.pts)
            .fold(f64::INFINITY, f64::min);
        self.remove_matching(|s| start <= s.pts && s.pts < next_key);
        if self.last_decode.is_some_and(|(dts, _)| dts >= start && dts < next_key) {
            self.reset_group();
        }
    }

    fn insert(&mut self, sample: Sample) {
        self.cached_ranges.get_mut().take();
        let end = sample.pts + sample.duration;
        let start = self.group_highest.unwrap_or(sample.pts);
        if start < self.end - TIME_EPSILON && self.group_highest.is_none_or(|last| last <= sample.pts + TIME_EPSILON) {
            let first = self.last_decode.is_none();
            let video = self.config.width > 0;
            // An audio frame that straddles the start of the new data keeps playing up to it (Chrome
            // splices the two): trimmed to end there, so `buffered` stays one range across the seam
            // instead of losing the whole frame (a 12 ms hole at every append of the config-change
            // tests). A frame that starts a rounding error before it is replaced.
            if first && !video {
                let lo = self.samples.partition_point(|v| v.sample.dts < sample.pts - self.max_duration - self.max_reorder - 1.0);
                let hi_dts = sample.pts + self.max_reorder + 1.0;
                for old in self.samples[lo..].iter_mut().map(|s| &mut s.sample) {
                    if old.dts > hi_dts {
                        break;
                    }
                    if old.pts < sample.pts - 1e-6 && old.pts + old.duration > sample.pts + TIME_EPSILON {
                        old.duration = sample.pts - old.pts;
                    }
                }
            }
            let min_dts = start.min(sample.pts) - self.max_reorder - self.max_duration - 1.0;
            let max_dts = end + self.max_reorder + 1.0;
            self.remove_matching_in_dts_window(min_dts, max_dts, |old| {
                (old.pts + TIME_EPSILON >= start && old.pts + TIME_EPSILON < end)
                    || (first
                        && old.pts < sample.pts
                        && old.pts + old.duration > sample.pts + TIME_EPSILON
                        && (!video || sample.pts - old.pts < 1e-6))
            });
        }
        self.last_decode = Some((sample.dts, sample.duration));
        self.group_highest = Some(self.group_highest.unwrap_or(end).max(end));
        self.end = self.end.max(end);
        self.max_duration = self.max_duration.max(sample.duration);
        self.max_reorder = self.max_reorder.max((sample.pts - sample.dts).abs());
        self.sample_bytes += sample.data.len();
        if self.samples.last().is_none_or(|v| v.sample.dts <= sample.dts) {
            self.samples.push(BufferedSample { sample, config: self.config.clone() });
        } else {
            let index = self.samples.partition_point(|v| v.sample.dts <= sample.dts);
            self.samples.insert(index, BufferedSample { sample, config: self.config.clone() });
        }
    }

    fn ranges(&self) -> Vec<(f64, f64)> {
        if let Some(cached) = self.cached_ranges.borrow().as_ref() {
            return cached.clone();
        }
        let mut sorted: Vec<_> =
            self.samples.iter().map(|s| (s.sample.pts, s.sample.pts + s.sample.duration)).collect();
        if !sorted.windows(2).all(|w| w[0].0 <= w[1].0) {
            sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        // A frame starting within half the track's longest frame after the range's end belongs to
        // that range. Chrome's SourceBufferStream appends a frame to the range it follows within
        // its fudge room (a multiple of the largest interbuffer distance), so the rounding between
        // a frame's duration and the next frame's start (WPT test.mp4 has trun durations 3000, 1,
        // 5999, ... ticks of 1/90000 s: the frames end one tick before the next begins) is not a
        // gap that splits `buffered` into 90 ranges and stalls playback. `remove()` takes whole
        // frames, so the gap it leaves is at least one frame and stays a gap.
        let fudge = sorted.iter().map(|&(start, end)| end - start).fold(0., f64::max) * 0.75;
        let mut ranges: Vec<(f64, f64)> = Vec::new();
        for (start, end) in sorted {
            if let Some(last) = ranges.last_mut().filter(|r| start <= r.1 + TIME_EPSILON + fudge) {
                last.1 = last.1.max(end);
            } else {
                ranges.push((start, end));
            }
        }
        *self.cached_ranges.borrow_mut() = Some(ranges.clone());
        ranges
    }
}

enum StreamParser {
    Mp4(Mp4Parser),
    Webm(WebmParser),
    MpegAudio(MpegAudioParser),
}

impl StreamParser {
    fn new(container: Container) -> Self {
        match container {
            Container::Mp4 => Self::Mp4(Mp4Parser::default()),
            Container::Webm => Self::Webm(WebmParser::default()),
            Container::Mp3 => Self::MpegAudio(MpegAudioParser::new(false)),
            Container::Aac => Self::MpegAudio(MpegAudioParser::new(true)),
        }
    }
    fn append(&mut self, data: &[u8]) -> Result<Vec<Event>, Error> {
        match self {
            Self::Mp4(p) => p.append(data),
            Self::Webm(p) => p.append(data),
            Self::MpegAudio(p) => p.append(data),
        }
    }
    fn reset(&mut self) {
        match self {
            Self::Mp4(p) => p.reset(),
            Self::Webm(p) => p.reset(),
            Self::MpegAudio(p) => p.reset(),
        }
    }
    fn buffered_bytes(&self) -> usize {
        match self {
            Self::Mp4(p) => p.buffered_bytes(),
            Self::Webm(p) => p.buffered_bytes(),
            Self::MpegAudio(p) => p.buffered_bytes(),
        }
    }
    fn partial_segment(&self) -> bool {
        match self {
            Self::Mp4(p) => p.partial_segment(),
            Self::Webm(p) => p.partial_segment(),
            Self::MpegAudio(p) => p.partial_segment(),
        }
    }
    fn take_encrypted(&mut self) -> Vec<Encrypted> {
        match self {
            Self::Mp4(p) => p.take_encrypted(),
            Self::Webm(_) | Self::MpegAudio(_) => Vec::new(),
        }
    }
}

pub struct CodedBuffer {
    parser: StreamParser,
    media_type: MediaType,
    tracks: Vec<TrackBuffer>,
    mode: AppendMode,
    offset: f64,
    window: (f64, f64),
    group_start: Option<f64>,
    group_end: f64,
    configs: Vec<Arc<Track>>,
    pending_init: bool,
    first_init_duration: Option<f64>,
    /// Initialization data of the init segments appended, not yet reported (EME `encrypted`).
    encrypted: Vec<Encrypted>,
}

impl CodedBuffer {
    pub fn new(media_type: MediaType) -> Self {
        let container = media_type.container;
        let mode = if media_type.generate_timestamps { AppendMode::Sequence } else { AppendMode::Segments };
        Self {
            parser: StreamParser::new(container),
            media_type,
            tracks: Vec::new(),
            mode,
            offset: 0.,
            window: (0., f64::INFINITY),
            group_start: (mode == AppendMode::Sequence).then_some(0.),
            group_end: 0.,
            configs: Vec::new(),
            pending_init: false,
            first_init_duration: None,
            encrypted: Vec::new(),
        }
    }

    pub fn track_buffers(&self) -> &[TrackBuffer] {
        &self.tracks
    }
    pub fn timestamp_offset(&self) -> f64 {
        self.offset
    }
    pub fn initialized(&self) -> bool {
        !self.tracks.is_empty()
    }
    pub fn init_duration(&self) -> Option<f64> {
        self.first_init_duration
    }
    pub fn partial_segment(&self) -> bool {
        self.parser.partial_segment()
    }
    /// The protection initialization data found in appended init segments since the last call.
    pub fn take_encrypted(&mut self) -> Vec<Encrypted> {
        std::mem::take(&mut self.encrypted)
    }
    pub fn highest_end(&self) -> f64 {
        self.tracks.iter().map(|t| t.end).fold(0., f64::max)
    }
    pub fn highest_start(&self) -> Option<f64> {
        self.tracks.iter().flat_map(|t| &t.samples).map(|v| v.sample.pts).max_by(f64::total_cmp)
    }
    pub fn set_window(&mut self, start: f64, end: f64) {
        self.window = (start, end);
    }
    pub fn set_mode(&mut self, mode: AppendMode) {
        self.mode = mode;
        if mode == AppendMode::Sequence {
            self.group_start = Some(self.group_end);
        }
    }
    pub fn set_timestamp_offset(&mut self, value: f64) {
        self.offset = value;
        if self.mode == AppendMode::Sequence {
            self.group_start = Some(value);
        }
    }

    pub fn reset_parser(&mut self) {
        self.parser.reset();
        for track in &mut self.tracks {
            track.reset_group();
        }
        if self.mode == AppendMode::Sequence {
            self.group_start = Some(self.group_end);
        }
    }
    pub fn change_type(&mut self, media_type: MediaType) {
        self.reset_parser();
        if self.media_type.container != media_type.container {
            self.parser = StreamParser::new(media_type.container);
        }
        if media_type.generate_timestamps {
            self.set_mode(AppendMode::Sequence);
        }
        self.media_type = media_type;
        self.pending_init = true;
    }
    pub fn can_append(&self, bytes: usize) -> bool {
        self.usage().saturating_add(bytes) <= BUFFER_LIMIT
    }
    fn usage(&self) -> usize {
        let frames: usize =
            self.tracks.iter().map(|t| t.sample_bytes + t.samples.len() * size_of::<BufferedSample>()).sum();
        let configs: usize =
            self.configs.iter().map(|c| c.description.len() + c.codec.len() + size_of::<Track>()).sum();
        self.parser.buffered_bytes() + frames + configs
    }
    pub fn append(&mut self, data: &[u8]) -> Result<bool, BufferError> {
        if !self.can_append(data.len()) {
            return Err(BufferError::Quota);
        }
        let result = self.process(data);
        if result.is_err() {
            self.reset_parser();
        }
        result
    }
    fn process(&mut self, data: &[u8]) -> Result<bool, BufferError> {
        let events = self.parser.append(data)?;
        self.encrypted.extend(self.parser.take_encrypted());
        let mut initialized = false;
        for event in events {
            match event {
                Event::Init(tracks, duration) => {
                    self.pending_init = true;
                    self.configure(tracks, duration)?;
                    initialized = true;
                }
                Event::Samples(samples) => {
                    if !self.initialized() || self.pending_init {
                        return Err(BufferError::Invalid);
                    }
                    let bytes = samples.iter().map(|s| s.data.len() + size_of::<BufferedSample>()).sum();
                    if !self.can_append(bytes) {
                        return Err(BufferError::Quota);
                    }
                    let suffix_min = if self.mode == AppendMode::Sequence {
                        let mut v = vec![f64::INFINITY; samples.len()];
                        let mut min_pts = f64::INFINITY;
                        for (i, s) in samples.iter().enumerate().rev() {
                            if s.pts.is_finite() {
                                min_pts = min_pts.min(s.pts);
                            }
                            v[i] = min_pts;
                        }
                        v
                    } else {
                        Vec::new()
                    };
                    // In Segments mode, split off any untouched suffix past the batch's max timestamp
                    // so overwriting/splicing in the middle of a large buffer is O(N + M) instead of O(M * N).
                    let mut saved_tails: Vec<(usize, Vec<BufferedSample>, f64)> = Vec::new();
                    if self.mode == AppendMode::Segments && samples.len() >= 4 {
                        let offset = self.offset;
                        for (ti, track) in self.tracks.iter_mut().enumerate() {
                            let tid = track.config.id;
                            let mut max_dts = f64::NEG_INFINITY;
                            let mut max_end = f64::NEG_INFINITY;
                            let mut batch_max_reorder = track.max_reorder;
                            for s in &samples {
                                if s.track_id == tid && s.pts.is_finite() && s.dts.is_finite() && s.duration.is_finite()
                                {
                                    let d = s.dts + offset;
                                    let p = s.pts + offset;
                                    max_dts = max_dts.max(d);
                                    max_end = max_end.max(p + s.duration);
                                    batch_max_reorder = batch_max_reorder.max((p - d).abs());
                                }
                            }
                            if max_dts.is_finite() && track.samples.last().is_some_and(|v| v.sample.dts > max_dts) {
                                let safe_dts = (max_end + batch_max_reorder + 1.0).max(max_dts);
                                let start_idx = track.samples.partition_point(|v| v.sample.dts <= safe_dts);
                                if let Some(rel) = track.samples[start_idx..].iter().position(|v| v.sample.key) {
                                    let split_idx = start_idx + rel;
                                    if split_idx < track.samples.len() {
                                        let tail = track.samples.split_off(split_idx);
                                        let tail_end = track.end;
                                        saved_tails.push((ti, tail, tail_end));
                                    }
                                }
                            }
                        }
                    }
                    let mut res = Ok(());
                    for (idx, sample) in samples.into_iter().enumerate() {
                        let min_pts = suffix_min.get(idx).copied().filter(|v| v.is_finite());
                        if let Err(e) = self.process_sample_at(sample, min_pts) {
                            res = Err(e);
                            break;
                        }
                    }
                    for (ti, tail, tail_end) in saved_tails {
                        let track = &mut self.tracks[ti];
                        track.samples.extend(tail);
                        track.end = track.end.max(tail_end);
                        track.cached_ranges.get_mut().take();
                    }
                    res?;
                }
            }
        }
        self.prune_configs();
        Ok(initialized)
    }
    fn configure(&mut self, tracks: Vec<Track>, duration: Option<f64>) -> Result<(), BufferError> {
        let mut audio = 0;
        let mut video = 0;
        for t in &tracks {
            if t.width != 0 {
                video += 1;
                let video_ok = match self.media_type.container {
                    Container::Webm => is_webm_video(&t.codec),
                    Container::Mp4 => is_avc(&t.codec),
                    Container::Mp3 | Container::Aac => false,
                };
                let desc = (!t.description.is_empty()).then_some(&t.description[..]);
                if !self.media_type.video
                    || !video_ok
                    || crate::video::PacketConfig::parse(&t.codec, desc).is_none()
                {
                    return Err(BufferError::Unsupported);
                }
            } else {
                audio += 1;
                let audio_ok = match self.media_type.container {
                    Container::Webm => is_webm_audio(&t.codec),
                    Container::Mp4 => is_mp4_audio(&t.codec),
                    Container::Mp3 => t.codec == "mp3",
                    Container::Aac => is_aac(&t.codec),
                };
                let desc = (!t.description.is_empty()).then_some(&t.description[..]);
                if !self.media_type.audio
                    || !audio_ok
                    || crate::audio::packet::PacketDecoder::new(
                        &t.codec,
                        t.sample_rate,
                        t.channels,
                        desc,
                    )
                    .is_err()
                {
                    return Err(BufferError::Unsupported);
                }
            }
        }
        if tracks.is_empty() || video > 1 || (audio > 1 && video > 0) {
            return Err(BufferError::Unsupported);
        }
        if self.initialized() {
            let prev_audio = self.tracks.iter().filter(|t| t.config.width == 0).count();
            let prev_video = self.tracks.iter().filter(|t| t.config.width > 0).count();
            if tracks.len() != self.tracks.len() || audio != prev_audio || video != prev_video {
                return Err(BufferError::Invalid);
            }
            let mut matched = vec![false; self.tracks.len()];
            for cfg in tracks {
                let pos = self
                    .tracks
                    .iter()
                    .enumerate()
                    .find(|(idx, t)| !matched[*idx] && t.config.id == cfg.id && (t.config.width > 0) == (cfg.width > 0))
                    .or_else(|| {
                        self.tracks
                            .iter()
                            .enumerate()
                            .find(|(idx, t)| !matched[*idx] && (t.config.width > 0) == (cfg.width > 0))
                    })
                    .unwrap()
                    .0;
                matched[pos] = true;
                let track = &mut self.tracks[pos];
                track.config = Arc::new(cfg);
                track.need_key = true;
                self.configs.push(track.config.clone());
            }
        } else {
            self.first_init_duration = duration;
            self.tracks = tracks.into_iter().map(TrackBuffer::new).collect();
            self.configs.extend(self.tracks.iter().map(|t| t.config.clone()));
        }
        self.pending_init = false;
        self.prune_configs();
        Ok(())
    }
    fn prune_configs(&mut self) {
        self.configs.retain(|c| Arc::strong_count(c) > 1);
    }

    #[cfg(test)]
    fn process_sample(&mut self, s: Sample) -> Result<(), BufferError> {
        self.process_sample_at(s, None)
    }

    fn process_sample_at(&mut self, mut s: Sample, batch_min_pts: Option<f64>) -> Result<(), BufferError> {
        if !s.pts.is_finite() || !s.dts.is_finite() || !s.duration.is_finite() || s.duration <= 0. {
            return Err(BufferError::Invalid);
        }
        let i = self.tracks.iter().position(|t| t.config.id == s.track_id).ok_or(BufferError::Invalid)?;
        loop {
            if self.mode == AppendMode::Sequence {
                if let Some(start) = self.group_start.take() {
                    let anchor_pts = batch_min_pts.unwrap_or(s.pts);
                    self.offset = start - anchor_pts;
                    self.group_end = start;
                    for track in &mut self.tracks {
                        track.need_key = true;
                    }
                }
            }
            let dts = s.dts + self.offset;
            if !self.tracks[i]
                .last_decode
                .is_some_and(|(last, dur)| dts + TIME_EPSILON < last || dts - last > 2. * dur + TIME_EPSILON)
            {
                break;
            }
            match self.mode {
                AppendMode::Sequence => self.group_start = Some(self.group_end),
                AppendMode::Segments => self.group_end = s.pts + self.offset,
            }
            for track in &mut self.tracks {
                track.reset_group();
            }
        }
        s.dts += self.offset;
        s.pts += self.offset;
        let end = s.pts + s.duration;
        if !s.dts.is_finite() || !s.pts.is_finite() || !end.is_finite() {
            return Err(BufferError::Invalid);
        }
        let track = &mut self.tracks[i];
        if s.pts < self.window.0 || end > self.window.1 {
            track.need_key = true;
            return Ok(());
        }
        if track.need_key && !s.key {
            return Ok(());
        }
        track.need_key = false;
        // Parser samples may be slices of an mdat box. Copy only when shared
        // so removing other samples actually frees their quota and bytes.
        if !s.data.is_unique() {
            s.data = bytes::Bytes::copy_from_slice(&s.data);
        }
        track.insert(s);
        self.group_end = self.group_end.max(end);
        Ok(())
    }

    pub fn remove(&mut self, start: f64, end: f64) {
        for track in &mut self.tracks {
            track.remove(start, end);
        }
        self.prune_configs();
    }
    pub fn ranges(&self, ended: bool) -> Vec<(f64, f64)> {
        let highest = self.highest_end();
        let mut intersection: Vec<(f64, f64)> = vec![(0., highest)];
        for track in &self.tracks {
            let mut ranges = track.ranges();
            if ended {
                if let Some(last) = ranges.last_mut() {
                    last.1 = highest;
                }
            }
            let mut out = Vec::new();
            let (mut a, mut b) = (0, 0);
            while a < intersection.len() && b < ranges.len() {
                let (x, y) = intersection[a];
                let (u, v) = ranges[b];
                if x.max(u) < y.min(v) {
                    out.push((x.max(u), y.min(v)));
                }
                if y < v {
                    a += 1;
                } else {
                    b += 1;
                }
            }
            intersection = out;
        }
        if self.tracks.is_empty() {
            Vec::new()
        } else {
            intersection
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    fn setup() -> CodedBuffer {
        let mut b = CodedBuffer::new(MediaType {
            video: true,
            audio: false,
            container: Container::Mp4,
            generate_timestamps: false,
        });
        b.tracks.push(TrackBuffer::new(Track {
            id: 1,
            codec: "avc1.42001e".into(),
            description: Bytes::new(),
            timescale: 1000,
            width: 64,
            height: 48,
            sample_rate: 0,
            channels: 0,
            protection: None,
        }));
        b
    }

    fn sample(time: f64, key: bool, marker: u8) -> Sample {
        Sample { track_id: 1, dts: time, pts: time, duration: 1., key, data: Bytes::from(vec![marker]), enc: None }
    }

    #[test]
    fn removing_a_reference_discards_dependent_samples_and_preserves_the_next_key() {
        let mut b = setup();
        for time in 0..6 {
            b.process_sample(sample(time as f64, time % 3 == 0, time)).unwrap();
        }
        b.remove(1., 2.);
        assert_eq!(b.ranges(false), vec![(0., 1.), (3., 6.)]);
        let packets = b.tracks[0].samples().iter().map(|s| s.sample.data[0]).collect::<Vec<_>>();
        assert_eq!(packets, [0, 3, 4, 5]);
        assert_eq!(b.tracks[0].sample_bytes, 4);
    }

    #[test]
    fn a_rounding_gap_far_below_a_frame_does_not_split_buffered() {
        let mut b = setup();
        // Frames one unit long, the second one starting 0.001 after the first ends, then a real gap.
        for (time, key) in [(0., true), (1.001, false), (2.002, false), (4.5, true)] {
            b.process_sample(sample(time, key, 1)).unwrap();
        }
        assert_eq!(b.ranges(false), vec![(0., 3.002), (4.5, 5.5)]);
    }

    #[test]
    fn an_audio_frame_straddling_replacement_data_is_trimmed_not_dropped() {
        let mut b = CodedBuffer::new(MediaType {
            video: false,
            audio: true,
            container: Container::Mp4,
            generate_timestamps: false,
        });
        b.tracks.push(TrackBuffer::new(Track {
            id: 1,
            codec: "mp4a.40.2".into(),
            description: Bytes::new(),
            timescale: 1000,
            width: 0,
            height: 0,
            sample_rate: 44100,
            channels: 1,
            protection: None,
        }));
        for time in 0..3 {
            b.process_sample(sample(time as f64, true, time)).unwrap();
        }
        // New data starts inside the frame [1, 2): that frame keeps [1, 1.5) and no hole opens.
        b.reset_parser();
        b.process_sample(sample(1.5, true, 9)).unwrap();
        assert_eq!(b.ranges(false), [(0., 2.5)]);
        let kept = b.tracks[0].samples().iter().map(|s| (s.sample.pts, s.sample.duration)).collect::<Vec<_>>();
        assert_eq!(kept, [(0., 1.), (1., 0.5), (1.5, 1.)]);
    }

    #[test]
    fn sequence_shift_and_append_window_require_a_new_random_access_point() {
        let mut b = setup();
        b.set_mode(AppendMode::Sequence);
        b.set_timestamp_offset(10.);
        b.set_window(11., 15.);
        b.process_sample(sample(7., true, 1)).unwrap(); // mapped to 10: filtered
        b.process_sample(sample(8., false, 2)).unwrap(); // depends on rejected key
        b.process_sample(sample(9., true, 3)).unwrap();
        b.process_sample(sample(10., false, 4)).unwrap();
        assert_eq!(b.ranges(false), [(12., 14.)]);
        b.reset_parser();
        b.process_sample(sample(0., true, 5)).unwrap();
        assert_eq!(b.timestamp_offset(), 14.);
        assert_eq!(b.ranges(false), [(12., 15.)]);
    }

    #[test]
    fn replacement_interprets_frames_in_decode_order() {
        let mut b = setup();
        for (d, p, key) in [(0., 0., true), (1., 2., false), (2., 1., false), (3., 3., true)] {
            let mut s = sample(d, key, 1);
            s.pts = p;
            b.process_sample(s).unwrap();
        }
        assert_eq!(b.ranges(false), [(0., 4.)]);
        b.reset_parser();
        b.process_sample(sample(0., true, 2)).unwrap();
        assert_eq!(b.ranges(false), [(0., 1.), (3., 4.)]);
        assert_eq!(b.tracks[0].samples()[0].sample.data[0], 2);
    }

    #[test]
    fn bare_mp4_types_defer_to_the_initialization_segment() {
        let tone = include_bytes!("../tests/fixtures/fragmented-tone.mp4");
        for mime in ["audio/mp4", "video/mp4"] {
            let mut buffer = CodedBuffer::new(MediaType::parse(mime).unwrap());
            assert!(buffer.append(tone).unwrap());
            assert_eq!(buffer.track_buffers().len(), 1);
            let track = &buffer.track_buffers()[0];
            assert_eq!(track.track().codec, "mp4a.40.2");
            assert!(!track.samples().is_empty());
        }
        for mime in [
            "audio/mp4;codecs=",
            "video/mp4;codecs=\"\"",
            "audio/mp4;codecs=avc1.42001e",
            "video/mp4;codecs=mp4a.40.99",
            "video/webm",
        ] {
            assert!(MediaType::parse(mime).is_none(), "{mime}");
        }
        assert!(MediaType::parse("video/mp4;codecs=mp4a.40.5").is_some());
        #[cfg(feature = "vpx")]
        assert!(MediaType::parse("video/webm;codecs=\"vp8,vorbis\"").is_some());
        // Chrome accepts every non-zero H.264 level_idc (WPT's MSE helpers probe avc1.4D4001).
        #[cfg(feature = "h264")]
        assert!(MediaType::parse("video/mp4;codecs=avc1.4D4001").is_some());
        let mut audio = CodedBuffer::new(MediaType::parse("audio/mp4").unwrap());
        let input = include_bytes!("../tests/fixtures/fragmented-tone-pattern.mp4");
        assert_eq!(audio.append(input), Err(BufferError::Unsupported));
        assert!(!audio.initialized());
    }

    #[cfg(feature = "h264")]
    #[test]
    fn bare_video_mp4_accepts_supported_muxed_audio_and_video() {
        let mut buffer = CodedBuffer::new(MediaType::parse("video/mp4").unwrap());
        let input = include_bytes!("../tests/fixtures/fragmented-tone-pattern.mp4");
        assert!(buffer.append(input).unwrap());
        assert_eq!(buffer.track_buffers().len(), 2);
        assert!(buffer.track_buffers().iter().all(|t| !t.samples().is_empty()));
    }

    #[cfg(feature = "h264")]
    #[test]
    fn duration_uses_first_accepted_init_in_combined_or_separate_appends() {
        // Copy the real fixture's ftyp and moov, varying only the v0 mvhd duration.
        let bytes = include_bytes!("../tests/fixtures/fragmented-tone-pattern.mp4");
        let u32_at = |at| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        let moov = u32_at(0) as usize;
        let init_end = moov + u32_at(moov) as usize;
        let mvhd = moov + 8;
        assert_eq!(&bytes[mvhd + 4..mvhd + 8], b"mvhd");
        assert_eq!(bytes[mvhd + 8], 0);
        let scale = u32_at(mvhd + 20);
        let init = |seconds: u32| {
            let mut result = bytes[..init_end].to_vec();
            result[mvhd + 24..mvhd + 28].copy_from_slice(&(seconds * scale).to_be_bytes());
            result
        };
        for (first, expected) in [(0, None), (7, Some(7.))] {
            for combined in [true, false] {
                let ty = MediaType::parse("video/mp4; codecs=\"avc1.64000a,mp4a.40.2\"").unwrap();
                let mut buffer = CodedBuffer::new(ty.clone());
                if combined {
                    buffer.append(&[init(first), init(12)].concat()).unwrap();
                } else {
                    buffer.append(&init(first)).unwrap();
                    buffer.change_type(ty);
                    buffer.append(&init(12)).unwrap();
                }
                assert!(buffer.initialized());
                assert_eq!(buffer.init_duration(), expected);
            }
        }
    }

    #[cfg(feature = "h264")]
    #[test]
    fn incremental_muxed_append_retains_real_video_and_audio_packets() {
        let mut b = CodedBuffer::new(MediaType::parse("video/mp4; codecs=\"avc1.64000a,mp4a.40.2\"").unwrap());
        let bytes = include_bytes!("../tests/fixtures/fragmented-tone-pattern.mp4");
        for part in bytes.chunks(131) {
            b.append(part).unwrap();
        }
        assert_eq!(b.track_buffers().len(), 2);
        for t in b.track_buffers() {
            assert!(!t.track().description.is_empty());
            assert!(t.samples().len() > 1);
            assert!(t.samples().iter().all(|s| !s.sample.data.is_empty() && s.sample.duration > 0.));
        }
        let ranges = b.ranges(false);
        assert_eq!(ranges.len(), 1);
        assert!(ranges[0].1 > 0.50 && ranges[0].1 < 0.54);
        b.remove(0., f64::INFINITY);
        assert!(b.ranges(true).is_empty());
        assert!(b.track_buffers().iter().all(|t| t.samples().is_empty()));
    }
}
