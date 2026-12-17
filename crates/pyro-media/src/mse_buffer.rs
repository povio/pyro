//! Coded frame processing for fragmented MP4 SourceBuffers. Packets retain
//! the decoder configuration in effect when they were appended.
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
    /// Cached buffered ranges and metadata maintained on mutation so `ranges()` is O(R).
    cached_ranges: Vec<(f64, f64)>,
    cur_max_duration: f64,
    highest_pts: Option<f64>,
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
            cached_ranges: Vec::new(),
            cur_max_duration: 0.,
            highest_pts: None,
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

    /// O(log N) lookup of the sample presented at `t` (or the first sample within `fudge_room()`
    /// after `t`), matching MSE `SourceBufferRange::CanSeekTo`.
    pub fn sample_at(&self, t: f64) -> Option<usize> {
        let samples = &self.samples;
        if samples.is_empty() {
            return None;
        }
        let fudge = self.fudge_room();
        let lo_dts = t - self.max_duration - self.max_reorder - 1e-3;
        let hi_dts = t + fudge + self.max_reorder + 1e-3;
        let lo = samples.partition_point(|v| v.sample.dts < lo_dts);
        let mut best_span: Option<(usize, f64)> = None;
        let mut best_after: Option<(usize, f64)> = None;
        for (offset, b) in samples[lo..].iter().enumerate() {
            if b.sample.dts > hi_dts {
                break;
            }
            let pts = b.sample.pts;
            if pts <= t && t < pts + b.sample.duration {
                if best_span.is_none_or(|(_, p)| pts > p) {
                    best_span = Some((lo + offset, pts));
                }
            } else if pts > t && pts - t <= fudge {
                if best_after.is_none_or(|(_, p)| pts < p) {
                    best_after = Some((lo + offset, pts));
                }
            }
        }
        best_span.or(best_after).map(|(i, _)| i)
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

    fn remove(&mut self, start: f64, end: f64) {
        if self.samples.is_empty() {
            return;
        }
        let search_lo = self.samples.partition_point(|v| v.sample.dts < end - self.max_reorder - 1.0);
        let mut next_key = f64::INFINITY;
        for stored in &self.samples[search_lo..] {
            let s = &stored.sample;
            if next_key.is_finite() && s.dts > next_key + self.max_reorder + 1.0 {
                break;
            }
            if s.key && s.pts >= end && s.pts < next_key {
                next_key = s.pts;
            }
        }
        let min_dts = start - self.max_reorder - self.max_duration - 1.0;
        let max_dts = if next_key.is_finite() { next_key + self.max_reorder + 1.0 } else { f64::INFINITY };
        self.remove_matching_in_dts_window(min_dts, max_dts, |s| start <= s.pts && s.pts < next_key);
        if self.last_decode.is_some_and(|(dts, _)| dts >= start && dts < next_key) {
            self.reset_group();
        }
        self.recompute_ranges();
    }

    fn push_range_incremental(&mut self, pts: f64, duration: f64) {
        let end = pts + duration;
        let fudge = self.cur_max_duration * 0.75;
        if duration > self.cur_max_duration {
            self.cur_max_duration = duration;
            if self.cached_ranges.len() > 1 {
                self.recompute_ranges();
                return;
            }
        }
        if let Some(last) = self.cached_ranges.last_mut().filter(|r| pts <= r.1 + TIME_EPSILON + fudge) {
            last.1 = last.1.max(end);
        } else {
            self.cached_ranges.push((pts, end));
        }
        self.highest_pts = Some(self.highest_pts.map_or(pts, |h| h.max(pts)));
    }

    fn recompute_ranges(&mut self) {
        self.cached_ranges.clear();
        if self.samples.is_empty() {
            self.cur_max_duration = 0.;
            self.highest_pts = None;
            return;
        }
        let mut sorted: Vec<(f64, f64)> =
            self.samples.iter().map(|s| (s.sample.pts, s.sample.pts + s.sample.duration)).collect();
        if !sorted.windows(2).all(|w| w[0].0 <= w[1].0) {
            sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        self.highest_pts = sorted.last().map(|&(s, _)| s);
        let max_dur = sorted.iter().map(|&(start, end)| end - start).fold(0., f64::max);
        self.cur_max_duration = max_dur;
        let fudge = max_dur * 0.75;
        for (start, end) in sorted {
            if let Some(last) = self.cached_ranges.last_mut().filter(|r| start <= r.1 + TIME_EPSILON + fudge) {
                last.1 = last.1.max(end);
            } else {
                self.cached_ranges.push((start, end));
            }
        }
    }

    fn insert(&mut self, sample: Sample) {
        let end = sample.pts + sample.duration;
        let start = self.group_highest.unwrap_or(sample.pts);
        let mut mutated_middle = false;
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
                        mutated_middle = true;
                    }
                }
            }
            let min_dts = start.min(sample.pts) - self.max_reorder - self.max_duration - 1.0;
            let max_dts = end + self.max_reorder + 1.0;
            let prev_len = self.samples.len();
            self.remove_matching_in_dts_window(min_dts, max_dts, |old| {
                (old.pts + TIME_EPSILON >= start && old.pts + TIME_EPSILON < end)
                    || (first
                        && old.pts < sample.pts
                        && old.pts + old.duration > sample.pts + TIME_EPSILON
                        && (!video || sample.pts - old.pts < 1e-6))
            });
            if self.samples.len() != prev_len {
                mutated_middle = true;
            }
        }
        let pts = sample.pts;
        let duration = sample.duration;
        let at_end_pts = self.highest_pts.is_none_or(|h| pts >= h);
        self.last_decode = Some((sample.dts, duration));
        self.group_highest = Some(self.group_highest.unwrap_or(end).max(end));
        self.end = self.end.max(end);
        self.max_duration = self.max_duration.max(duration);
        self.max_reorder = self.max_reorder.max((pts - sample.dts).abs());
        self.sample_bytes += sample.data.len();
        if self.samples.last().is_none_or(|v| v.sample.dts <= sample.dts) {
            self.samples.push(BufferedSample { sample, config: self.config.clone() });
        } else {
            let index = self.samples.partition_point(|v| v.sample.dts <= sample.dts);
            self.samples.insert(index, BufferedSample { sample, config: self.config.clone() });
        }
        if !mutated_middle && at_end_pts {
            self.push_range_incremental(pts, duration);
        } else {
            self.recompute_ranges();
        }
    }

    /// Batch-insert a contiguous coded frame group (all samples belong to the same group,
    /// `first` indicates whether the first sample starts a new group with `last_decode == None`).
    /// Performs at most ONE overlap removal pass and ONE `Vec::splice` instead of O(M * N) memmoves.
    fn insert_batch(&mut self, first: bool, batch: Vec<Sample>) {
        if batch.is_empty() {
            return;
        }
        if batch.len() == 1 {
            self.insert(batch.into_iter().next().unwrap());
            return;
        }
        let monotonic_dts = batch.windows(2).all(|w| w[0].dts <= w[1].dts);
        let monotonic_non_overlapping_pts =
            batch.windows(2).all(|w| w[0].pts + w[0].duration <= w[1].pts + TIME_EPSILON);

        let first_pts = batch[0].pts;
        let group_start = self.group_highest.unwrap_or(first_pts);
        let batch_max_end = batch.iter().map(|s| s.pts + s.duration).fold(0.0f64, f64::max);

        // Fast path 1: pure append at end (no overlap with existing buffered samples).
        if monotonic_dts
            && group_start >= self.end - TIME_EPSILON
            && self.samples.last().is_none_or(|last| last.sample.dts <= batch[0].dts)
        {
            self.samples.reserve(batch.len());
            let mut need_recompute =
                !monotonic_non_overlapping_pts || self.highest_pts.is_some_and(|h| first_pts < h);
            for sample in batch {
                let end = sample.pts + sample.duration;
                let pts = sample.pts;
                let duration = sample.duration;
                self.last_decode = Some((sample.dts, duration));
                self.group_highest = Some(self.group_highest.unwrap_or(end).max(end));
                self.end = self.end.max(end);
                self.max_duration = self.max_duration.max(duration);
                self.max_reorder = self.max_reorder.max((pts - sample.dts).abs());
                self.sample_bytes += sample.data.len();
                self.samples.push(BufferedSample { sample, config: self.config.clone() });
                if !need_recompute {
                    if duration > self.cur_max_duration && self.cached_ranges.len() > 1 {
                        need_recompute = true;
                    } else {
                        self.push_range_incremental(pts, duration);
                    }
                }
            }
            if need_recompute {
                self.recompute_ranges();
            }
            return;
        }

        // Fast path 2: mid-buffer ABR replacement / overwrite of a monotonic non-overlapping group.
        if monotonic_dts && monotonic_non_overlapping_pts {
            if group_start < self.end - TIME_EPSILON
                && self.group_highest.is_none_or(|last| last <= first_pts + TIME_EPSILON)
            {
                let video = self.config.width > 0;
                if first && !video {
                    let lo = self
                        .samples
                        .partition_point(|v| v.sample.dts < first_pts - self.max_duration - self.max_reorder - 1.0);
                    let hi_dts = first_pts + self.max_reorder + 1.0;
                    for old in self.samples[lo..].iter_mut().map(|s| &mut s.sample) {
                        if old.dts > hi_dts {
                            break;
                        }
                        if old.pts < first_pts - 1e-6 && old.pts + old.duration > first_pts + TIME_EPSILON {
                            old.duration = first_pts - old.pts;
                        }
                    }
                }
                let min_dts = group_start.min(first_pts) - self.max_reorder - self.max_duration - 1.0;
                let max_dts = batch_max_end + self.max_reorder + 1.0;
                self.remove_matching_in_dts_window(min_dts, max_dts, |old| {
                    (old.pts + TIME_EPSILON >= group_start && old.pts + TIME_EPSILON < batch_max_end)
                        || (first
                            && old.pts < first_pts
                            && old.pts + old.duration > first_pts + TIME_EPSILON
                            && (!video || first_pts - old.pts < 1e-6))
                });
            }
            let first_dts = batch[0].dts;
            let last_dts = batch.last().unwrap().dts;
            for s in &batch {
                let end = s.pts + s.duration;
                self.last_decode = Some((s.dts, s.duration));
                self.group_highest = Some(self.group_highest.unwrap_or(end).max(end));
                self.end = self.end.max(end);
                self.max_duration = self.max_duration.max(s.duration);
                self.max_reorder = self.max_reorder.max((s.pts - s.dts).abs());
                self.sample_bytes += s.data.len();
            }
            let insert_idx = self.samples.partition_point(|v| v.sample.dts <= first_dts);
            let cfg = &self.config;
            if self.samples.get(insert_idx).is_none_or(|next| next.sample.dts >= last_dts) {
                self.samples.splice(
                    insert_idx..insert_idx,
                    batch.into_iter().map(|sample| BufferedSample { sample, config: cfg.clone() }),
                );
            } else {
                for sample in batch {
                    let idx = self.samples.partition_point(|v| v.sample.dts <= sample.dts);
                    self.samples.insert(idx, BufferedSample { sample, config: cfg.clone() });
                }
            }
            self.recompute_ranges();
            return;
        }

        // Fallback for B-frame / non-monotonic mid-buffer replacement.
        for sample in batch {
            self.insert(sample);
        }
    }

    fn ranges(&self) -> &[(f64, f64)] {
        &self.cached_ranges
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
        self.tracks.iter().filter_map(|t| t.highest_pts).max_by(f64::total_cmp)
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
                    self.process_samples_batch(samples, &suffix_min)?;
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

    fn process_samples_batch(&mut self, samples: Vec<Sample>, suffix_min: &[f64]) -> Result<(), BufferError> {
        if samples.len() <= 1 {
            for (idx, sample) in samples.into_iter().enumerate() {
                let min_pts = suffix_min.get(idx).copied().filter(|v| v.is_finite());
                self.process_sample_at(sample, min_pts)?;
            }
            return Ok(());
        }
        let n_tracks = self.tracks.len();
        // Per-track staged batch: (first_in_group, staged_samples)
        let mut staged: Vec<(bool, Vec<Sample>)> = (0..n_tracks).map(|_| (false, Vec::new())).collect();
        // Track virtual `last_decode` during staging so discontinuity checks stay exact.
        let mut virtual_last_decode: Vec<Option<(f64, f64)>> = self.tracks.iter().map(|t| t.last_decode).collect();

        let flush_all = |tracks: &mut [TrackBuffer], staged: &mut [(bool, Vec<Sample>)]| {
            for (track, (first, batch)) in tracks.iter_mut().zip(staged.iter_mut()) {
                if !batch.is_empty() {
                    let b = std::mem::take(batch);
                    track.insert_batch(*first, b);
                    *first = false;
                }
            }
        };

        for (idx, mut s) in samples.into_iter().enumerate() {
            if !s.pts.is_finite() || !s.dts.is_finite() || !s.duration.is_finite() || s.duration <= 0. {
                flush_all(&mut self.tracks, &mut staged);
                return Err(BufferError::Invalid);
            }
            let Some(i) = self.tracks.iter().position(|t| t.config.id == s.track_id) else {
                flush_all(&mut self.tracks, &mut staged);
                return Err(BufferError::Invalid);
            };
            let batch_min_pts = suffix_min.get(idx).copied().filter(|v| v.is_finite());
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
                if !virtual_last_decode[i]
                    .is_some_and(|(last, dur)| dts + TIME_EPSILON < last || dts - last > 2. * dur + TIME_EPSILON)
                {
                    break;
                }
                // Discontinuity: flush staged batches before resetting groups.
                flush_all(&mut self.tracks, &mut staged);
                match self.mode {
                    AppendMode::Sequence => self.group_start = Some(self.group_end),
                    AppendMode::Segments => self.group_end = s.pts + self.offset,
                }
                for (t_idx, track) in self.tracks.iter_mut().enumerate() {
                    track.reset_group();
                    virtual_last_decode[t_idx] = None;
                }
            }
            s.dts += self.offset;
            s.pts += self.offset;
            let end = s.pts + s.duration;
            if !s.dts.is_finite() || !s.pts.is_finite() || !end.is_finite() {
                flush_all(&mut self.tracks, &mut staged);
                return Err(BufferError::Invalid);
            }
            let track = &mut self.tracks[i];
            if s.pts < self.window.0 || end > self.window.1 {
                track.need_key = true;
                continue;
            }
            if track.need_key && !s.key {
                continue;
            }
            track.need_key = false;
            if !s.data.is_unique() {
                s.data = bytes::Bytes::copy_from_slice(&s.data);
            }
            if staged[i].1.is_empty() {
                staged[i].0 = virtual_last_decode[i].is_none();
            }
            virtual_last_decode[i] = Some((s.dts, s.duration));
            staged[i].1.push(s);
            self.group_end = self.group_end.max(end);
        }
        flush_all(&mut self.tracks, &mut staged);
        Ok(())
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
        if self.tracks.is_empty() {
            return Vec::new();
        }
        let highest = self.highest_end();
        if self.tracks.len() == 1 {
            let mut ranges = self.tracks[0].ranges().to_vec();
            if ended {
                if let Some(last) = ranges.last_mut() {
                    last.1 = highest;
                }
            }
            return ranges;
        }
        let mut intersection: Vec<(f64, f64)> = vec![(0., highest)];
        for track in &self.tracks {
            let track_ranges = track.ranges();
            let len = track_ranges.len();
            let mut out = Vec::with_capacity(intersection.len().min(len));
            let (mut a, mut b) = (0, 0);
            while a < intersection.len() && b < len {
                let (x, y) = intersection[a];
                let (u, mut v) = track_ranges[b];
                if ended && b + 1 == len {
                    v = highest;
                }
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
        intersection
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
