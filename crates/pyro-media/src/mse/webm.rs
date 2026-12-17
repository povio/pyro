//! Incremental WebM (EBML/Matroska) byte-stream parser for Media Source Extensions.
//! Emits the same [`Event`]s (`Init`, `Samples`) as [`super::Mp4Parser`].
use std::collections::BTreeMap;

use bytes::{Bytes, BytesMut};

use super::{Error, Event, Result, Sample, Track};

const MAX_ELEMENT: usize = 32 << 20;

const ID_EBML: u32 = 0x1A45_DFA3;
const ID_SEGMENT: u32 = 0x1853_8067;
const ID_SEEK_HEAD: u32 = 0x114D_9B74;
const ID_INFO: u32 = 0x1549_A966;
const ID_TRACKS: u32 = 0x1654_AE6B;
const ID_CLUSTER: u32 = 0x1F43_B675;
const ID_CUES: u32 = 0x1C53_BB6B;
const ID_TAGS: u32 = 0x1254_C367;
const ID_VOID: u32 = 0xEC;
const ID_CRC32: u32 = 0xBF;

const ID_TIMECODE_SCALE: u32 = 0x2AD7_B1;
const ID_DURATION: u32 = 0x4489;

const ID_TRACK_ENTRY: u32 = 0xAE;
const ID_TRACK_NUMBER: u32 = 0xD7;
const ID_TRACK_TYPE: u32 = 0x83;
const ID_CODEC_ID: u32 = 0x86;
const ID_CODEC_PRIVATE: u32 = 0x63A2;
const ID_DEFAULT_DURATION: u32 = 0x23E3_83;
const ID_VIDEO: u32 = 0xE0;
const ID_PIXEL_WIDTH: u32 = 0xB0;
const ID_PIXEL_HEIGHT: u32 = 0xBA;
const ID_AUDIO: u32 = 0xE1;
const ID_SAMPLING_FREQUENCY: u32 = 0xB5;
const ID_CHANNELS: u32 = 0x9F;

const ID_TIMECODE: u32 = 0xE7;
const ID_SIMPLE_BLOCK: u32 = 0xA3;
const ID_BLOCK_GROUP: u32 = 0xA0;
const ID_BLOCK: u32 = 0xA1;
const ID_BLOCK_DURATION: u32 = 0x9B;
const ID_REFERENCE_BLOCK: u32 = 0xFB;

/// Reads an EBML element ID (keeps the leading VINT marker bit).
/// Returns `Ok(None)` if more bytes are needed.
fn read_id(buf: &[u8]) -> Result<Option<(u32, usize)>> {
    let Some(&first) = buf.first() else { return Ok(None) };
    if first == 0 {
        return Err(Error::Invalid);
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 4 {
        return Err(Error::Invalid);
    }
    if buf.len() < len {
        return Ok(None);
    }
    let mut val = 0u32;
    for &b in &buf[..len] {
        val = (val << 8) | u32::from(b);
    }
    Ok(Some((val, len)))
}

/// Reads an EBML VINT data size (clears the leading marker bit).
/// `Some(None)` indicates an unknown/streaming size (all value bits set to 1).
fn read_size(buf: &[u8]) -> Result<Option<(Option<usize>, usize)>> {
    let Some(&first) = buf.first() else { return Ok(None) };
    if first == 0 {
        return Err(Error::Invalid);
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return Err(Error::Invalid);
    }
    if buf.len() < len {
        return Ok(None);
    }
    let mask = if len == 8 { 0u8 } else { (1u8 << (8 - len)) - 1 };
    let mut val = u64::from(first & mask);
    for &b in &buf[1..len] {
        val = (val << 8) | u64::from(b);
    }
    let all_ones = (1u64 << (7 * len)) - 1;
    if val == all_ones {
        Ok(Some((None, len)))
    } else {
        let sz = usize::try_from(val).map_err(|_| Error::Quota)?;
        Ok(Some((Some(sz), len)))
    }
}

/// Reads a VINT integer (used for track numbers and EBML lacing).
fn read_vint_u64(buf: &[u8]) -> Result<(u64, usize)> {
    let first = *buf.first().ok_or(Error::Invalid)?;
    if first == 0 {
        return Err(Error::Invalid);
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || buf.len() < len {
        return Err(Error::Invalid);
    }
    let mask = if len == 8 { 0u8 } else { (1u8 << (8 - len)) - 1 };
    let mut val = u64::from(first & mask);
    for &b in &buf[1..len] {
        val = (val << 8) | u64::from(b);
    }
    Ok((val, len))
}

fn read_uint(bytes: &[u8]) -> Result<u64> {
    if bytes.len() > 8 {
        return Err(Error::Invalid);
    }
    let mut v = 0u64;
    for &b in bytes {
        v = (v << 8) | u64::from(b);
    }
    Ok(v)
}

fn read_float(bytes: &[u8]) -> Result<f64> {
    match bytes.len() {
        4 => Ok(f64::from(f32::from_be_bytes(bytes.try_into().unwrap()))),
        8 => Ok(f64::from_be_bytes(bytes.try_into().unwrap())),
        _ => Err(Error::Invalid),
    }
}

fn is_segment_level(id: u32) -> bool {
    matches!(id, ID_EBML | ID_SEGMENT | ID_SEEK_HEAD | ID_INFO | ID_TRACKS | ID_CLUSTER | ID_CUES | ID_TAGS)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Top,
    Segment,
    Cluster,
}

struct TrackMeta {
    default_duration: f64,
    is_audio: bool,
}

pub struct WebmParser {
    input: BytesMut,
    state: State,
    offset: u64,
    cluster_end: Option<u64>,
    cluster_timecode: Option<u64>,
    timecode_scale_ns: u64,
    duration: Option<f64>,
    tracks: BTreeMap<u32, TrackMeta>,
    in_cluster: bool,
}

impl Default for WebmParser {
    fn default() -> Self {
        Self {
            input: BytesMut::new(),
            state: State::Top,
            offset: 0,
            cluster_end: None,
            cluster_timecode: None,
            timecode_scale_ns: 1_000_000,
            duration: None,
            tracks: BTreeMap::new(),
            in_cluster: false,
        }
    }
}

impl WebmParser {
    pub fn duration(&self) -> Option<f64> {
        self.duration
    }

    pub fn buffered_bytes(&self) -> usize {
        self.input.len()
    }

    pub fn partial_segment(&self) -> bool {
        !self.input.is_empty()
    }

    pub fn reset(&mut self) {
        self.input.clear();
        self.state = State::Top;
        self.offset = 0;
        self.cluster_end = None;
        self.cluster_timecode = None;
        self.in_cluster = false;
    }

    pub fn append(&mut self, data: &[u8]) -> Result<Vec<Event>> {
        self.input.extend_from_slice(data);
        let mut events = Vec::new();
        loop {
            if self.state == State::Cluster {
                if let Some(end) = self.cluster_end {
                    if self.offset >= end {
                        self.state = State::Segment;
                        self.cluster_end = None;
                        self.cluster_timecode = None;
                        self.in_cluster = false;
                    }
                }
            }
            let Some((id, id_len)) = read_id(&self.input)? else { break };
            if self.state == State::Cluster && is_segment_level(id) {
                self.state = State::Segment;
                self.cluster_end = None;
                self.cluster_timecode = None;
                self.in_cluster = false;
            }
            let Some((size_opt, sz_len)) = read_size(&self.input[id_len..])? else { break };
            let hdr_len = id_len + sz_len;

            // Container elements whose children we stream incrementally.
            if id == ID_SEGMENT {
                self.consume(hdr_len);
                self.state = State::Segment;
                self.timecode_scale_ns = 1_000_000;
                self.duration = None;
                self.cluster_end = None;
                self.cluster_timecode = None;
                self.in_cluster = false;
                continue;
            }
            if id == ID_CLUSTER {
                if self.tracks.is_empty() {
                    return Err(Error::Invalid);
                }
                self.consume(hdr_len);
                self.state = State::Cluster;
                self.cluster_end = size_opt.map(|s| self.offset.saturating_add(s as u64));
                self.cluster_timecode = None;
                self.in_cluster = true;
                continue;
            }

            // Non-streaming elements require a known size and full payload.
            let Some(payload_len) = size_opt else {
                return Err(Error::Invalid);
            };
            if payload_len > MAX_ELEMENT {
                return Err(Error::Quota);
            }
            if self.input.len() < hdr_len + payload_len {
                break;
            }
            let elem = self.input.split_to(hdr_len + payload_len).freeze();
            self.offset = self.offset.saturating_add((hdr_len + payload_len) as u64);
            let body = elem.slice(hdr_len..);

            match (self.state, id) {
                (_, ID_EBML) => {
                    self.state = State::Top;
                    self.cluster_end = None;
                    self.cluster_timecode = None;
                    self.in_cluster = false;
                }
                (_, ID_VOID | ID_CRC32) => {}
                (State::Segment, ID_INFO) => {
                    self.parse_info(&body)?;
                }
                (State::Segment, ID_TRACKS) => {
                    let tracks = self.parse_tracks(&body)?;
                    if tracks.is_empty() {
                        return Err(Error::Unsupported);
                    }
                    events.push(Event::Init(tracks, self.duration));
                }
                (State::Segment, ID_SEEK_HEAD | ID_CUES | ID_TAGS) => {}
                (State::Cluster, ID_TIMECODE) => {
                    self.cluster_timecode = Some(read_uint(&body)?);
                }
                (State::Cluster, ID_SIMPLE_BLOCK) => {
                    let samples = self.parse_block(body, true, None)?;
                    if !samples.is_empty() {
                        if let Some(Event::Samples(prev)) = events.last_mut() {
                            prev.extend(samples);
                        } else {
                            events.push(Event::Samples(samples));
                        }
                    }
                }
                (State::Cluster, ID_BLOCK_GROUP) => {
                    let samples = self.parse_block_group(body)?;
                    if !samples.is_empty() {
                        if let Some(Event::Samples(prev)) = events.last_mut() {
                            prev.extend(samples);
                        } else {
                            events.push(Event::Samples(samples));
                        }
                    }
                }
                (State::Cluster, _) => {
                    // Other Cluster children (Position, PrevSize, SilentTracks, etc.).
                }
                (State::Top, _) => return Err(Error::Invalid),
                (State::Segment, _) => {}
            }
        }
        Ok(events)
    }

    fn consume(&mut self, n: usize) {
        let _ = self.input.split_to(n);
        self.offset = self.offset.saturating_add(n as u64);
    }

    fn parse_info(&mut self, body: &[u8]) -> Result<()> {
        let mut pos = 0;
        let mut scale = 1_000_000u64;
        let mut raw_dur = None;
        while pos < body.len() {
            let (id, id_len) = read_id(&body[pos..])?.ok_or(Error::Invalid)?;
            let (size_opt, sz_len) = read_size(&body[pos + id_len..])?.ok_or(Error::Invalid)?;
            let len = size_opt.ok_or(Error::Invalid)?;
            let start = pos + id_len + sz_len;
            let end = start.checked_add(len).filter(|&e| e <= body.len()).ok_or(Error::Invalid)?;
            let data = &body[start..end];
            match id {
                ID_TIMECODE_SCALE => {
                    let s = read_uint(data)?;
                    if s == 0 {
                        return Err(Error::Invalid);
                    }
                    scale = s;
                }
                ID_DURATION => {
                    let d = read_float(data)?;
                    if d.is_finite() && d >= 0.0 {
                        raw_dur = Some(d);
                    }
                }
                _ => {}
            }
            pos = end;
        }
        self.timecode_scale_ns = scale;
        self.duration = raw_dur.map(|d| d * (scale as f64) / 1e9);
        Ok(())
    }

    fn parse_tracks(&mut self, body: &Bytes) -> Result<Vec<Track>> {
        let mut pos = 0;
        let mut tracks = Vec::new();
        self.tracks.clear();
        while pos < body.len() {
            let (id, id_len) = read_id(&body[pos..])?.ok_or(Error::Invalid)?;
            let (size_opt, sz_len) = read_size(&body[pos + id_len..])?.ok_or(Error::Invalid)?;
            let len = size_opt.ok_or(Error::Invalid)?;
            let start = pos + id_len + sz_len;
            let end = start.checked_add(len).filter(|&e| e <= body.len()).ok_or(Error::Invalid)?;
            if id == ID_TRACK_ENTRY {
                if let Some((track, meta)) = parse_track_entry(body.slice(start..end))? {
                    self.tracks.insert(track.id, meta);
                    tracks.push(track);
                }
            }
            pos = end;
        }
        Ok(tracks)
    }

    fn parse_block_group(&self, body: Bytes) -> Result<Vec<Sample>> {
        let mut pos = 0;
        let mut block = None;
        let mut duration_ticks = None;
        let mut has_ref = false;
        while pos < body.len() {
            let (id, id_len) = read_id(&body[pos..])?.ok_or(Error::Invalid)?;
            let (size_opt, sz_len) = read_size(&body[pos + id_len..])?.ok_or(Error::Invalid)?;
            let len = size_opt.ok_or(Error::Invalid)?;
            let start = pos + id_len + sz_len;
            let end = start.checked_add(len).filter(|&e| e <= body.len()).ok_or(Error::Invalid)?;
            match id {
                ID_BLOCK => block = Some(body.slice(start..end)),
                ID_BLOCK_DURATION => duration_ticks = Some(read_uint(&body[start..end])?),
                ID_REFERENCE_BLOCK => has_ref = true,
                _ => {}
            }
            pos = end;
        }
        let Some(block) = block else { return Err(Error::Invalid) };
        let explicit_dur = duration_ticks.map(|t| (t as f64) * (self.timecode_scale_ns as f64) / 1e9);
        self.parse_block(block, false, Some((!has_ref, explicit_dur)))
    }

    fn parse_block(
        &self,
        block: Bytes,
        simple: bool,
        group_info: Option<(bool, Option<f64>)>,
    ) -> Result<Vec<Sample>> {
        let (track_num, tlen) = read_vint_u64(&block)?;
        let track_id = u32::try_from(track_num).map_err(|_| Error::Invalid)?;
        let meta = self.tracks.get(&track_id).ok_or(Error::Invalid)?;
        if block.len() < tlen + 3 {
            return Err(Error::Invalid);
        }
        let rel_tc = i16::from_be_bytes([block[tlen], block[tlen + 1]]);
        let flags = block[tlen + 2];
        let lacing = (flags >> 1) & 0x03;
        let key = if simple {
            (flags & 0x80) != 0 || meta.is_audio
        } else {
            group_info.is_some_and(|(k, _)| k) || meta.is_audio
        };
        let cluster_tc = self.cluster_timecode.unwrap_or(0) as i64;
        let pts_ticks = cluster_tc + i64::from(rel_tc);
        let base_pts = (pts_ticks as f64) * (self.timecode_scale_ns as f64) / 1e9;
        let payload_start = tlen + 3;
        let frames = split_laced_frames(&block, payload_start, lacing)?;
        let explicit_dur = group_info.and_then(|(_, d)| d);
        let default_dur = if meta.default_duration > 0.0 {
            meta.default_duration
        } else if meta.is_audio {
            0.02
        } else {
            1.0 / 30.0
        };
        let frame_dur = match explicit_dur {
            Some(d) if d > 0.0 && !frames.is_empty() => d / (frames.len() as f64),
            _ => default_dur,
        };
        let mut out = Vec::with_capacity(frames.len());
        for (idx, frame) in frames.into_iter().enumerate() {
            let pts = base_pts + (idx as f64) * frame_dur;
            out.push(Sample {
                track_id,
                dts: pts,
                pts,
                duration: frame_dur,
                key: key && (idx == 0 || meta.is_audio),
                data: frame,
                enc: None,
            });
        }
        Ok(out)
    }
}

fn split_laced_frames(block: &Bytes, start: usize, lacing: u8) -> Result<Vec<Bytes>> {
    if start > block.len() {
        return Err(Error::Invalid);
    }
    if lacing == 0 {
        return Ok(vec![block.slice(start..)]);
    }
    if start >= block.len() {
        return Err(Error::Invalid);
    }
    let count = usize::from(block[start]) + 1;
    let mut pos = start + 1;
    let mut sizes = Vec::with_capacity(count);
    match lacing {
        1 => {
            // Xiph lacing.
            for _ in 0..(count - 1) {
                let mut sz = 0usize;
                loop {
                    let b = *block.get(pos).ok_or(Error::Invalid)?;
                    pos += 1;
                    sz = sz.checked_add(usize::from(b)).ok_or(Error::Invalid)?;
                    if b != 255 {
                        break;
                    }
                }
                sizes.push(sz);
            }
            let used: usize = sizes.iter().sum();
            let rem = block.len().checked_sub(pos).and_then(|r| r.checked_sub(used)).ok_or(Error::Invalid)?;
            sizes.push(rem);
        }
        2 => {
            // Fixed-size lacing.
            let rem = block.len().checked_sub(pos).ok_or(Error::Invalid)?;
            if rem % count != 0 {
                return Err(Error::Invalid);
            }
            let each = rem / count;
            sizes.resize(count, each);
        }
        3 => {
            // EBML lacing.
            let (first_sz, n) = read_vint_u64(&block[pos..])?;
            pos += n;
            let mut cur = i64::try_from(first_sz).map_err(|_| Error::Invalid)?;
            sizes.push(usize::try_from(cur).map_err(|_| Error::Invalid)?);
            for _ in 1..(count - 1) {
                let (raw, n) = read_vint_u64(&block[pos..])?;
                pos += n;
                let bias = (1i64 << (7 * n - 1)) - 1;
                let delta = i64::try_from(raw).map_err(|_| Error::Invalid)? - bias;
                cur = cur.checked_add(delta).ok_or(Error::Invalid)?;
                sizes.push(usize::try_from(cur).map_err(|_| Error::Invalid)?);
            }
            let used: usize = sizes.iter().sum();
            let rem = block.len().checked_sub(pos).and_then(|r| r.checked_sub(used)).ok_or(Error::Invalid)?;
            sizes.push(rem);
        }
        _ => return Err(Error::Invalid),
    }
    let mut frames = Vec::with_capacity(count);
    for sz in sizes {
        let end = pos.checked_add(sz).filter(|&e| e <= block.len()).ok_or(Error::Invalid)?;
        frames.push(block.slice(pos..end));
        pos = end;
    }
    Ok(frames)
}

fn parse_track_entry(entry: Bytes) -> Result<Option<(Track, TrackMeta)>> {
    let mut pos = 0;
    let mut id_num = 0u32;
    let mut track_type = 0u64;
    let mut codec_id = String::new();
    let mut codec_private = Bytes::new();
    let mut default_dur_ns = 0u64;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut sample_rate = 0u32;
    let mut channels = 0u32;

    while pos < entry.len() {
        let (id, id_len) = read_id(&entry[pos..])?.ok_or(Error::Invalid)?;
        let (size_opt, sz_len) = read_size(&entry[pos + id_len..])?.ok_or(Error::Invalid)?;
        let len = size_opt.ok_or(Error::Invalid)?;
        let start = pos + id_len + sz_len;
        let end = start.checked_add(len).filter(|&e| e <= entry.len()).ok_or(Error::Invalid)?;
        let data = &entry[start..end];
        match id {
            ID_TRACK_NUMBER => id_num = u32::try_from(read_uint(data)?).map_err(|_| Error::Invalid)?,
            ID_TRACK_TYPE => track_type = read_uint(data)?,
            ID_CODEC_ID => codec_id = std::str::from_utf8(data).map_err(|_| Error::Invalid)?.to_owned(),
            ID_CODEC_PRIVATE => codec_private = entry.slice(start..end),
            ID_DEFAULT_DURATION => default_dur_ns = read_uint(data)?,
            ID_VIDEO => {
                let mut vp = 0;
                while vp < data.len() {
                    let (vid, vl) = read_id(&data[vp..])?.ok_or(Error::Invalid)?;
                    let (vs, vsl) = read_size(&data[vp + vl..])?.ok_or(Error::Invalid)?;
                    let vlen = vs.ok_or(Error::Invalid)?;
                    let vs_start = vp + vl + vsl;
                    let vs_end = vs_start.checked_add(vlen).filter(|&e| e <= data.len()).ok_or(Error::Invalid)?;
                    match vid {
                        ID_PIXEL_WIDTH => width = read_uint(&data[vs_start..vs_end])? as u32,
                        ID_PIXEL_HEIGHT => height = read_uint(&data[vs_start..vs_end])? as u32,
                        _ => {}
                    }
                    vp = vs_end;
                }
            }
            ID_AUDIO => {
                let mut ap = 0;
                while ap < data.len() {
                    let (aid, al) = read_id(&data[ap..])?.ok_or(Error::Invalid)?;
                    let (as_, asl) = read_size(&data[ap + al..])?.ok_or(Error::Invalid)?;
                    let alen = as_.ok_or(Error::Invalid)?;
                    let as_start = ap + al + asl;
                    let as_end = as_start.checked_add(alen).filter(|&e| e <= data.len()).ok_or(Error::Invalid)?;
                    match aid {
                        ID_SAMPLING_FREQUENCY => sample_rate = read_float(&data[as_start..as_end])?.round() as u32,
                        ID_CHANNELS => channels = read_uint(&data[as_start..as_end])? as u32,
                        _ => {}
                    }
                    ap = as_end;
                }
            }
            _ => {}
        }
        pos = end;
    }

    if id_num == 0 {
        return Err(Error::Invalid);
    }
    let (codec, is_audio) = match (track_type, codec_id.as_str()) {
        (1, "V_VP8") if crate::video::VPX => ("vp8".to_owned(), false),
        (1, "V_VP9") if crate::video::VPX => ("vp09.00.10.08".to_owned(), false),
        (2, "A_VORBIS") => ("vorbis".to_owned(), true),
        (2, "A_OPUS") => ("opus".to_owned(), true),
        _ => return Ok(None),
    };
    if !is_audio && (width == 0 || height == 0) {
        return Err(Error::Invalid);
    }
    if is_audio {
        if sample_rate == 0 {
            sample_rate = 48_000;
        }
        if channels == 0 {
            channels = 2;
        }
    }
    let track = Track {
        id: id_num,
        codec,
        description: codec_private,
        timescale: 1_000,
        width: if is_audio { 0 } else { width },
        height: if is_audio { 0 } else { height },
        sample_rate: if is_audio { sample_rate } else { 0 },
        channels: if is_audio { channels } else { 0 },
        protection: None,
    };
    let meta = TrackMeta {
        default_duration: if default_dur_ns > 0 { (default_dur_ns as f64) / 1e9 } else { 0.0 },
        is_audio,
    };
    Ok(Some((track, meta)))
}
