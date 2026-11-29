//! The wire formats of WebTransport over HTTP/3 (draft-ietf-webtrans-http3, RFC 9114, RFC 9204 without a dynamic
//! table, RFC 9297 capsules), as much of them as a client needs. Pure functions and small state machines: the
//! session task in `webtransport.rs` feeds them bytes read from QUIC streams.
//!
//! QPACK: this client advertises `QPACK_MAX_TABLE_CAPACITY = 0` and `QPACK_BLOCKED_STREAMS = 0`, so a server can only
//! answer with the static table and literals (RFC 9204 3.2.3); a field section that refers to the dynamic table is
//! a connection error. Strings may be Huffman coded (RFC 7541 Appendix B).

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

pub const STREAM_CONTROL: u64 = 0x00;
pub const STREAM_QPACK_ENCODER: u64 = 0x02;
pub const STREAM_QPACK_DECODER: u64 = 0x03;
/// First varint of a WebTransport unidirectional stream (then the session id).
pub const WT_UNI: u64 = 0x54;
/// First varint of a WebTransport bidirectional stream (then the session id).
pub const WT_BIDI: u64 = 0x41;

pub const FRAME_DATA: u64 = 0x00;
pub const FRAME_HEADERS: u64 = 0x01;
pub const FRAME_SETTINGS: u64 = 0x04;
const FRAME_PUSH_PROMISE: u64 = 0x05;
const FRAME_MAX_PUSH_ID: u64 = 0x0d;

const SETTING_QPACK_MAX_TABLE_CAPACITY: u64 = 0x01;
const SETTING_QPACK_BLOCKED_STREAMS: u64 = 0x07;
const SETTING_ENABLE_CONNECT_PROTOCOL: u64 = 0x08;
/// RFC 9297 `SETTINGS_H3_DATAGRAM`; the pre-RFC code point is 0xffd277.
const SETTING_H3_DATAGRAM: u64 = 0x33;
const SETTING_H3_DATAGRAM_DRAFT04: u64 = 0xffd277;
/// draft-ietf-webtrans-http3-07 and later: a non-zero value enables WebTransport (server: the session limit).
const SETTING_WT_MAX_SESSIONS: u64 = 0xc671706a;
/// draft-02..06: `SETTINGS_WEBTRANSPORT_MAX_SESSIONS` (0x2b603743), and the 0x2b603742 enable flag.
const SETTING_WT_MAX_SESSIONS_DRAFT06: u64 = 0x2b603743;
const SETTING_WT_ENABLE_DRAFT: u64 = 0x2b603742;

const CAPSULE_CLOSE_SESSION: u64 = 0x2843;
const CAPSULE_DRAIN_SESSION: u64 = 0x78ae;

/// The largest frame or capsule payload read (a HEADERS frame is far smaller; a peer cannot make us buffer more).
pub const MAX_FRAME: u64 = 1 << 20;
/// A received field section may hold this many fields, and (RFC 9114 4.2.2: name + value + 32 each) this many bytes;
/// the client says so in SETTINGS_MAX_FIELD_SECTION_SIZE. A hostile server's HEADERS frame (up to [`MAX_FRAME`]
/// bytes of one-byte indexed lines) otherwise decodes to over a hundred MB of strings.
pub const MAX_FIELDS: usize = 128;
pub const MAX_FIELD_SECTION: usize = 64 * 1024;
const SETTING_MAX_FIELD_SECTION_SIZE: u64 = 0x06;
/// The largest frame accepted on the server's control stream (SETTINGS has a handful of entries; a peer's 1 MiB
/// SETTINGS frame is 200,000 settings to parse).
pub const CONTROL_FRAME_MAX: u64 = 4096;
/// The largest capsule payload accepted on the session stream: CLOSE is at most 1028 bytes and DRAIN is empty; the
/// rest are skipped, but only after being buffered whole.
pub const MAX_CAPSULE: u64 = 64 * 1024;
/// RFC 9114 8.1 connection error codes used for protocol violations on the control stream.
pub const H3_STREAM_CREATION_ERROR: u32 = 0x103;
pub const H3_CLOSED_CRITICAL_STREAM: u32 = 0x104;
pub const H3_FRAME_UNEXPECTED: u32 = 0x105;
pub const H3_EXCESSIVE_LOAD: u32 = 0x107;
pub const H3_SETTINGS_ERROR: u32 = 0x109;
pub const H3_MISSING_SETTINGS: u32 = 0x10a;

/// Appends the QUIC variable-length integer (RFC 9000 16).
pub fn put_varint(out: &mut Vec<u8>, v: u64) {
    match v {
        0..=0x3f => out.push(v as u8),
        0x40..=0x3fff => out.extend_from_slice(&((v as u16) | 0x4000).to_be_bytes()),
        0x4000..=0x3fff_ffff => out.extend_from_slice(&((v as u32) | 0x8000_0000).to_be_bytes()),
        _ => out.extend_from_slice(&((v & 0x3fff_ffff_ffff_ffff) | 0xc000_0000_0000_0000).to_be_bytes()),
    }
}

/// Reads a variable-length integer from the start of `buf`: the value and the bytes it took, or `None` when `buf`
/// ends inside it.
pub fn get_varint(buf: &[u8]) -> Option<(u64, usize)> {
    let first = *buf.first()?;
    let len = 1usize << (first >> 6);
    if buf.len() < len {
        return None;
    }
    let mut v = u64::from(first & 0x3f);
    for b in &buf[1..len] {
        v = (v << 8) | u64::from(*b);
    }
    Some((v, len))
}

/// The WebTransport error code of an application error code (draft-ietf-webtrans-http3 4.3: the codes are spread
/// over a range of HTTP/3 error codes that skips the reserved `0x1f * N + 0x21` ones).
pub fn wt_to_http(n: u32) -> u64 {
    const FIRST: u64 = 0x52e4_a40f_a8db;
    FIRST + u64::from(n) + u64::from(n) / 0x1e
}

/// The inverse of [`wt_to_http`]; `None` for a code outside the WebTransport range (or a reserved one).
pub fn http_to_wt(h: u64) -> Option<u32> {
    const FIRST: u64 = 0x52e4_a40f_a8db;
    let last = wt_to_http(u32::MAX);
    if h < FIRST || h > last {
        return None;
    }
    let shifted = h - FIRST;
    if shifted % 0x1f == 0x1e {
        return None;
    }
    u32::try_from(shifted - shifted / 0x1f).ok()
}

fn put_frame(out: &mut Vec<u8>, typ: u64, payload: &[u8]) {
    put_varint(out, typ);
    put_varint(out, payload.len() as u64);
    out.extend_from_slice(payload);
}

/// What a client sends first on its control stream: the stream type and a SETTINGS frame.
pub fn control_stream_start() -> Vec<u8> {
    let mut payload = Vec::new();
    for (id, value) in [
        (SETTING_QPACK_MAX_TABLE_CAPACITY, 0),
        (SETTING_QPACK_BLOCKED_STREAMS, 0),
        (SETTING_MAX_FIELD_SECTION_SIZE, MAX_FIELD_SECTION as u64),
        (SETTING_H3_DATAGRAM, 1),
        (SETTING_H3_DATAGRAM_DRAFT04, 1),
        // Draft-07 and later: the client's WebTransport enable is a non-zero WT_MAX_SESSIONS (it accepts no sessions).
        (SETTING_WT_MAX_SESSIONS, 1),
        (SETTING_WT_ENABLE_DRAFT, 1),
    ] {
        put_varint(&mut payload, id);
        put_varint(&mut payload, value);
    }
    let mut out = Vec::new();
    put_varint(&mut out, STREAM_CONTROL);
    put_frame(&mut out, FRAME_SETTINGS, &payload);
    out
}

/// What the peer's SETTINGS allow.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PeerSettings {
    pub connect_protocol: bool,
    pub datagram: bool,
    pub max_sessions: u64,
}

impl PeerSettings {
    /// Parses a SETTINGS frame payload; `None` for a malformed one or a duplicated identifier (RFC 9114 7.2.4).
    pub fn parse(payload: &[u8]) -> Option<Self> {
        let mut s = PeerSettings::default();
        let mut seen = HashSet::new();
        let mut rest = payload;
        let mut legacy_enable = false;
        let mut legacy_max = None;
        while !rest.is_empty() {
            let (id, n) = get_varint(rest)?;
            rest = &rest[n..];
            let (value, n) = get_varint(rest)?;
            rest = &rest[n..];
            if !seen.insert(id) {
                return None;
            }
            match id {
                SETTING_ENABLE_CONNECT_PROTOCOL => s.connect_protocol = value == 1,
                SETTING_H3_DATAGRAM | SETTING_H3_DATAGRAM_DRAFT04 => s.datagram |= value == 1,
                SETTING_WT_MAX_SESSIONS => s.max_sessions = value,
                SETTING_WT_ENABLE_DRAFT => legacy_enable = value == 1,
                SETTING_WT_MAX_SESSIONS_DRAFT06 => legacy_max = Some(value),
                _ => {}
            }
        }
        // Drafts before 07: the enable flag, with the server's own limit when it sends one.
        if s.max_sessions == 0 && legacy_enable {
            s.max_sessions = legacy_max.unwrap_or(1);
        }
        Some(s)
    }

    /// Whether a WebTransport session may be opened (draft-ietf-webtrans-http3 3.1).
    pub fn webtransport(&self) -> bool {
        self.connect_protocol && self.datagram && self.max_sessions > 0
    }
}

/// An HTTP/3 frame reader over bytes that arrive in pieces.
pub struct FrameReader {
    buf: Vec<u8>,
    /// The largest payload accepted; a longer frame is an error as soon as its header is read.
    limit: u64,
    /// Bytes of `buf` already returned. They are dropped once per [`FrameReader::push`], not once per frame: a peer
    /// that sends 32,768 empty frames in one chunk would otherwise cost 32,768 moves of the rest of the buffer.
    pos: usize,
}

impl Default for FrameReader {
    fn default() -> Self {
        FrameReader::with_limit(MAX_FRAME)
    }
}

impl FrameReader {
    pub fn with_limit(limit: u64) -> Self {
        FrameReader { buf: Vec::new(), limit, pos: 0 }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        compact(&mut self.buf, &mut self.pos);
        self.buf.extend_from_slice(bytes);
    }

    /// The next complete frame (type, payload); `Ok(None)` when more bytes are needed, `Err` for a frame over
    /// [`MAX_FRAME`].
    pub fn next(&mut self) -> Result<Option<(u64, Vec<u8>)>, ()> {
        let data = &self.buf[self.pos..];
        let Some((typ, a)) = get_varint(data) else { return Ok(None) };
        let Some((len, b)) = get_varint(&data[a..]) else { return Ok(None) };
        if len > self.limit {
            return Err(());
        }
        let end = a + b + len as usize;
        if data.len() < end {
            return Ok(None);
        }
        let payload = data[a + b..end].to_vec();
        self.pos += end;
        Ok(Some((typ, payload)))
    }

    /// Bytes held that are not a whole frame.
    pub fn pending(&self) -> usize {
        self.buf.len() - self.pos
    }
}

/// Drops the consumed prefix of a reader's buffer when it is at least half of it (so the cost of the move is paid for
/// by the bytes consumed since the last one: linear over any sequence of pushes, whatever the peer's chunking).
fn compact(buf: &mut Vec<u8>, pos: &mut usize) {
    if *pos > 0 && *pos * 2 >= buf.len() {
        buf.drain(..*pos);
        *pos = 0;
    }
}

fn put_prefix_int(out: &mut Vec<u8>, flags: u8, prefix: u32, mut value: u64) {
    let max = (1u64 << prefix) - 1;
    if value < max {
        out.push(flags | value as u8);
        return;
    }
    out.push(flags | max as u8);
    value -= max;
    while value >= 0x80 {
        out.push((value & 0x7f) as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn get_prefix_int(buf: &[u8], prefix: u32) -> Option<(u64, usize)> {
    let max = (1u64 << prefix) - 1;
    let mut value = u64::from(*buf.first()?) & max;
    if value < max {
        return Some((value, 1));
    }
    let mut shift = 0u32;
    for (i, b) in buf[1..].iter().enumerate() {
        if shift > 56 {
            return None;
        }
        value += u64::from(b & 0x7f) << shift;
        shift += 7;
        if b & 0x80 == 0 {
            return Some((value, i + 2));
        }
    }
    None
}

/// A request field section (RFC 9204 4.5.6: required insert count 0, literal names and values, no Huffman).
fn encode_fields(fields: &[(&str, &str)]) -> Vec<u8> {
    let mut out = vec![0, 0];
    for (name, value) in fields {
        put_prefix_int(&mut out, 0x20, 3, name.len() as u64);
        out.extend_from_slice(name.as_bytes());
        put_prefix_int(&mut out, 0, 7, value.len() as u64);
        out.extend_from_slice(value.as_bytes());
    }
    out
}

/// The extended CONNECT request of a WebTransport session as a HEADERS frame (draft-ietf-webtrans-http3 3.2).
/// `extra` are the request headers after the pseudo-header fields, already lowercased and validated.
pub fn connect_request(authority: &str, path_and_query: &str, extra: &[(String, String)]) -> Vec<u8> {
    let mut fields: Vec<(&str, &str)> = vec![
        (":method", "CONNECT"),
        (":scheme", "https"),
        (":authority", authority),
        (":path", path_and_query),
        (":protocol", "webtransport"),
    ];
    for (n, v) in extra {
        fields.push((n.as_str(), v.as_str()));
    }
    let mut out = Vec::new();
    put_frame(&mut out, FRAME_HEADERS, &encode_fields(&fields));
    out
}

#[derive(Debug, PartialEq, Eq)]
pub struct FieldError(pub &'static str);

/// Decodes a received field section (names lowercase; values as UTF-8 lossy: a header value is bytes, but script
/// sees a ByteString and every wptserve value is ASCII).
pub fn decode_fields(buf: &[u8]) -> Result<Vec<(String, String)>, FieldError> {
    let (required, n) = get_prefix_int(buf, 8).ok_or(FieldError("truncated prefix"))?;
    if required != 0 {
        return Err(FieldError("dynamic table reference"));
    }
    let mut rest = &buf[n..];
    let (_, n) = get_prefix_int(rest, 7).ok_or(FieldError("truncated prefix"))?;
    rest = &rest[n..];
    let mut out: Vec<(String, String)> = Vec::new();
    // RFC 9114 4.2.2 size of the fields so far, checked before each field is copied.
    let mut size = 0usize;
    let mut admit = |out_len: usize, name: usize, value: usize| -> Result<(), FieldError> {
        size = size.saturating_add(name + value + 32);
        if out_len >= MAX_FIELDS || size > MAX_FIELD_SECTION {
            return Err(FieldError("field section too large"));
        }
        Ok(())
    };
    while let Some(&first) = rest.first() {
        if first & 0x80 != 0 {
            // Indexed field line: static only.
            if first & 0x40 == 0 {
                return Err(FieldError("dynamic table reference"));
            }
            let (index, n) = get_prefix_int(rest, 6).ok_or(FieldError("truncated field"))?;
            rest = &rest[n..];
            let (name, value) = static_entry(index)?;
            admit(out.len(), name.len(), value.len())?;
            out.push((name.to_owned(), value.to_owned()));
        } else if first & 0x40 != 0 {
            // Literal with name reference.
            if first & 0x10 == 0 {
                return Err(FieldError("dynamic table reference"));
            }
            let (index, n) = get_prefix_int(rest, 4).ok_or(FieldError("truncated field"))?;
            rest = &rest[n..];
            let (name, _) = static_entry(index)?;
            let (value, n) = decode_string(rest, 7)?;
            rest = &rest[n..];
            admit(out.len(), name.len(), value.len())?;
            out.push((name.to_owned(), String::from_utf8_lossy(&value).into_owned()));
        } else if first & 0x20 != 0 {
            // Literal with literal name.
            let (name, n) = decode_string(rest, 3)?;
            rest = &rest[n..];
            let (value, n) = decode_string(rest, 7)?;
            rest = &rest[n..];
            admit(out.len(), name.len(), value.len())?;
            out.push((
                String::from_utf8_lossy(&name).to_ascii_lowercase(),
                String::from_utf8_lossy(&value).into_owned(),
            ));
        } else {
            // Post-base forms refer to the dynamic table.
            return Err(FieldError("dynamic table reference"));
        }
    }
    Ok(out)
}

/// A string literal: the Huffman flag is the bit above the length's `prefix` bits.
fn decode_string(buf: &[u8], prefix: u32) -> Result<(Vec<u8>, usize), FieldError> {
    let first = *buf.first().ok_or(FieldError("truncated string"))?;
    let huffman = first & (1 << prefix) != 0;
    let (len, n) = get_prefix_int(buf, prefix).ok_or(FieldError("truncated string"))?;
    let len = usize::try_from(len).map_err(|_| FieldError("string too long"))?;
    if len > MAX_FIELD_SECTION || buf.len() < n + len {
        return Err(FieldError("truncated string"));
    }
    let raw = &buf[n..n + len];
    let bytes = if huffman { huffman_decode(raw)? } else { raw.to_vec() };
    Ok((bytes, n + len))
}

fn static_entry(index: u64) -> Result<(&'static str, &'static str), FieldError> {
    usize::try_from(index)
        .ok()
        .and_then(|i| QPACK_STATIC.get(i))
        .copied()
        .ok_or(FieldError("static table index"))
}

/// RFC 7541 Appendix B decoding by a binary tree built on first use (about 512 nodes).
fn huffman_decode(input: &[u8]) -> Result<Vec<u8>, FieldError> {
    // Node = [child for bit 0, child for bit 1]; leaves are `-(symbol + 1)`, 0 is "absent".
    static TREE: OnceLock<Vec<[i32; 2]>> = OnceLock::new();
    let tree = TREE.get_or_init(|| {
        let mut nodes: Vec<[i32; 2]> = vec![[0, 0]];
        for (symbol, (code, len)) in HUFFMAN.iter().enumerate() {
            let mut at = 0usize;
            for bit_index in (0..*len).rev() {
                let bit = ((code >> bit_index) & 1) as usize;
                if bit_index == 0 {
                    nodes[at][bit] = -(symbol as i32 + 1);
                } else {
                    if nodes[at][bit] == 0 {
                        nodes.push([0, 0]);
                        nodes[at][bit] = (nodes.len() - 1) as i32;
                    }
                    at = nodes[at][bit] as usize;
                }
            }
        }
        nodes
    });
    let mut out = Vec::with_capacity(input.len() * 2);
    let mut at = 0usize;
    // Bits since the last symbol, and whether they were all ones (valid padding is a prefix of EOS: 1-7 one bits).
    let mut pending = 0u32;
    let mut ones = true;
    for byte in input {
        for shift in (0..8).rev() {
            let bit = ((byte >> shift) & 1) as usize;
            let next = tree[at][bit];
            pending += 1;
            ones &= bit == 1;
            if next < 0 {
                let symbol = (-next - 1) as usize;
                if symbol == 256 {
                    return Err(FieldError("EOS in a string"));
                }
                out.push(symbol as u8);
                at = 0;
                pending = 0;
                ones = true;
            } else if next == 0 {
                return Err(FieldError("bad Huffman code"));
            } else {
                at = next as usize;
            }
        }
    }
    if pending > 7 || (pending > 0 && !ones) {
        return Err(FieldError("bad Huffman padding"));
    }
    Ok(out)
}

/// A capsule (RFC 9297 3.2) of the session stream, as far as WebTransport uses them.
#[derive(Debug, PartialEq, Eq)]
pub enum Capsule {
    Close { code: u32, reason: String },
    Drain,
    Other,
}

/// The DATA frame that carries a CLOSE_WEBTRANSPORT_SESSION capsule. `reason` is at most 1024 bytes (the caller
/// truncates at a character boundary).
pub fn close_capsule_frame(code: u32, reason: &str) -> Vec<u8> {
    let mut capsule = Vec::new();
    put_varint(&mut capsule, CAPSULE_CLOSE_SESSION);
    put_varint(&mut capsule, 4 + reason.len() as u64);
    capsule.extend_from_slice(&code.to_be_bytes());
    capsule.extend_from_slice(reason.as_bytes());
    let mut out = Vec::new();
    put_frame(&mut out, FRAME_DATA, &capsule);
    out
}

/// Capsules that arrive in the payloads of DATA frames, possibly split across them.
#[derive(Default)]
pub struct CapsuleReader {
    buf: Vec<u8>,
    /// As [`FrameReader`]: consumed bytes are dropped once per push.
    pos: usize,
}

impl CapsuleReader {
    pub fn push(&mut self, data: &[u8]) {
        compact(&mut self.buf, &mut self.pos);
        self.buf.extend_from_slice(data);
    }

    /// The next complete capsule; `Err` for a malformed or oversized one (the session is then failed).
    pub fn next(&mut self) -> Result<Option<Capsule>, ()> {
        let data = &self.buf[self.pos..];
        let Some((typ, a)) = get_varint(data) else { return Ok(None) };
        let Some((len, b)) = get_varint(&data[a..]) else { return Ok(None) };
        if len > MAX_CAPSULE {
            return Err(());
        }
        let end = a + b + len as usize;
        if data.len() < end {
            return Ok(None);
        }
        let payload = data[a + b..end].to_vec();
        self.pos += end;
        Ok(Some(match typ {
            CAPSULE_CLOSE_SESSION => {
                if payload.len() < 4 || payload.len() > 4 + 1024 {
                    return Err(());
                }
                let code = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                // The reason is UTF-8 (draft: "MUST be valid UTF-8"); a lossy decode would let a peer smuggle U+FFFD.
                let reason = String::from_utf8(payload[4..].to_vec()).map_err(|_| ())?;
                Capsule::Close { code, reason }
            }
            CAPSULE_DRAIN_SESSION => Capsule::Drain,
            _ => Capsule::Other,
        }))
    }

    pub fn pending(&self) -> usize {
        self.buf.len() - self.pos
    }
}

/// What the server's control stream says.
#[derive(Debug, PartialEq, Eq)]
pub enum ControlEvent {
    Settings(PeerSettings),
    /// A frame the client does not act on (GOAWAY, grease, ...).
    Other,
}

/// The server's control stream (RFC 9114 6.2.1, 7.2.4): SETTINGS first and exactly once, frames of at most
/// [`CONTROL_FRAME_MAX`] bytes. `Err` carries the connection error code the client closes with.
pub struct ControlStream {
    frames: FrameReader,
    got_settings: bool,
}

impl ControlStream {
    pub fn new() -> Self {
        ControlStream { frames: FrameReader::with_limit(CONTROL_FRAME_MAX), got_settings: false }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.frames.push(bytes);
    }

    pub fn next(&mut self) -> Result<Option<ControlEvent>, u32> {
        let Some((typ, payload)) = self.frames.next().map_err(|()| H3_EXCESSIVE_LOAD)? else { return Ok(None) };
        match typ {
            FRAME_SETTINGS if self.got_settings => Err(H3_FRAME_UNEXPECTED),
            FRAME_SETTINGS => {
                self.got_settings = true;
                PeerSettings::parse(&payload).map(|s| Some(ControlEvent::Settings(s))).ok_or(H3_SETTINGS_ERROR)
            }
            _ if !self.got_settings => Err(H3_MISSING_SETTINGS),
            // DATA and HEADERS belong to request streams (RFC 9114 7.2.1, 7.2.2); PUSH_PROMISE (7.2.5) is sent on a
            // request stream and MAX_PUSH_ID (7.2.7) by a client; the frame types of HTTP/2 that HTTP/3 does not have
            // are reserved (7.2.8).
            FRAME_DATA | FRAME_HEADERS | FRAME_PUSH_PROMISE | FRAME_MAX_PUSH_ID | 0x02 | 0x06 | 0x08 | 0x09 => {
                Err(H3_FRAME_UNEXPECTED)
            }
            _ => Ok(Some(ControlEvent::Other)),
        }
    }
}

/// Which of the peer's unidirectional streams of a fixed kind it has opened: each of the control stream and the two QPACK
/// streams may be opened once (RFC 9114 6.2.1, RFC 9204 4.2).
#[derive(Default)]
pub struct PeerStreams {
    control: bool,
    encoder: bool,
    decoder: bool,
}

impl PeerStreams {
    /// Notes a stream of type `kind`; the connection error code when it is a second one of its kind.
    pub fn register(&mut self, kind: u64) -> Result<(), u32> {
        let seen = match kind {
            STREAM_CONTROL => &mut self.control,
            STREAM_QPACK_ENCODER => &mut self.encoder,
            STREAM_QPACK_DECODER => &mut self.decoder,
            _ => return Ok(()),
        };
        if std::mem::replace(seen, true) {
            return Err(H3_STREAM_CREATION_ERROR);
        }
        Ok(())
    }
}

/// What the session stream says after the response: its capsules, which are the only thing the client acts on.
#[derive(Debug, PartialEq, Eq)]
pub enum SessionEvent {
    Close { code: u32, reason: String },
    /// WT_DRAIN_SESSION; reported once, repeats cost nothing.
    Drain,
}

/// The session stream's frames and capsules. Every event it returns is rare by construction (one DRAIN, one CLOSE):
/// capsules of any other kind, repeated DRAINs and frames that are not DATA are consumed without allocating an event,
/// so the peer cannot make the owner's queue grow by sending more.
pub struct SessionCapsules {
    frames: FrameReader,
    capsules: CapsuleReader,
    drained: bool,
}

impl SessionCapsules {
    /// `frames` holds what was read past the response HEADERS frame.
    pub fn new(frames: FrameReader) -> Self {
        SessionCapsules { frames, capsules: CapsuleReader::default(), drained: false }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.frames.push(bytes);
    }

    /// The next event; `Ok(None)` when more bytes are needed, `Err` for a malformed or oversized frame or capsule.
    pub fn next(&mut self) -> Result<Option<SessionEvent>, ()> {
        loop {
            match self.capsules.next()? {
                Some(Capsule::Close { code, reason }) => return Ok(Some(SessionEvent::Close { code, reason })),
                Some(Capsule::Drain) if !self.drained => {
                    self.drained = true;
                    return Ok(Some(SessionEvent::Drain));
                }
                Some(Capsule::Drain | Capsule::Other) => continue,
                None => {}
            }
            match self.frames.next()? {
                Some((FRAME_DATA, payload)) => self.capsules.push(&payload),
                Some(_) => {}
                None => return Ok(None),
            }
        }
    }

    /// Bytes held that are not a whole frame or capsule.
    pub fn pending(&self) -> usize {
        self.frames.pending() + self.capsules.pending()
    }
}

/// Counts what a peer has made the owner hold and the owner has not yet dealt with. `enter` fails at the limit (the
/// caller drops the datagram or refuses the stream); the returned guard gives the place back when it is dropped, which
/// for an event is when the owner's task has run or was discarded.
#[derive(Clone, Debug)]
pub struct Gauge {
    level: Arc<AtomicUsize>,
    max: usize,
}

/// One place of a [`Gauge`].
#[derive(Debug)]
pub struct InFlight(Arc<AtomicUsize>);

impl Gauge {
    pub fn new(max: usize) -> Self {
        Gauge { level: Arc::new(AtomicUsize::new(0)), max }
    }

    pub fn enter(&self) -> Option<InFlight> {
        if self.level.fetch_add(1, Ordering::Relaxed) >= self.max {
            self.level.fetch_sub(1, Ordering::Relaxed);
            return None;
        }
        Some(InFlight(self.level.clone()))
    }

    #[cfg(test)]
    pub fn level(&self) -> usize {
        self.level.load(Ordering::Relaxed)
    }
}

/// The peer-opened streams the owner has not used yet, by key. A stream holds a place from the moment the peer opens it
/// until the owner has nothing queued for it and the stream is no longer open:
/// * the owner's object for the stream waits in its incoming-streams queue (not `taken`): the place is held, also when
///   the peer reset the stream (a server that opens and resets streams gets its QUIC credit back at once, so the count
///   here is what bounds the queue);
/// * the owner took the stream out of the queue (`accept`) but it is still open and unused: the place is held, so that a
///   page that takes streams and never reads them cannot hold more than the limit either (QUIC's own limit is the
///   number of streams at once, and it is higher);
/// * it is given back when the owner uses the stream (`touch`: read, write, reset, cancel), or when the stream has ended
///   and was taken (`accept` of an ended stream, or `ended` of a taken one), or with the session (`clear`).
pub struct UnreadStreams {
    gauge: Gauge,
    held: std::collections::HashMap<u64, (InFlight, bool)>,
}

impl UnreadStreams {
    pub fn new(max: usize) -> Self {
        UnreadStreams { gauge: Gauge::new(max), held: Default::default() }
    }

    /// Counts stream `id`; `false` when the limit is reached (the caller refuses the stream).
    pub fn admit(&mut self, id: u64) -> bool {
        match self.gauge.enter() {
            Some(place) => {
                self.held.insert(id, (place, false));
                true
            }
            None => false,
        }
    }

    /// The owner took stream `id` out of its queue; `ended`: the stream is no longer open (reset or finished).
    pub fn accept(&mut self, id: u64, ended: bool) {
        if ended {
            self.held.remove(&id);
        } else if let Some(entry) = self.held.get_mut(&id) {
            entry.1 = true;
        }
    }

    /// The stream is no longer open. A stream the owner has not taken keeps its place (its object is still queued).
    pub fn ended(&mut self, id: u64) {
        if self.held.get(&id).is_some_and(|entry| entry.1) {
            self.held.remove(&id);
        }
    }

    /// The owner used stream `id` (read, wrote, reset or cancelled it).
    pub fn touch(&mut self, id: u64) {
        self.held.remove(&id);
    }

    pub fn clear(&mut self) {
        self.held.clear();
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.held.len()
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// An RFC 8941 String item (`"a\"b"`) for the `wt-available-protocols` list; the caller has validated `s`.
pub fn sf_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// The protocol of a `wt-protocol` response header: an RFC 8941 String item with optional parameters. `None` for
/// anything else (a token such as `b` is not a String), which the caller ignores (draft-ietf-webtrans-http3 3.3).
pub fn parse_sf_string_item(value: &str) -> Option<String> {
    let v = value.trim_matches(|c| c == ' ' || c == '\t');
    let mut chars = v.chars();
    if chars.next() != Some('"') {
        return None;
    }
    let mut out = String::new();
    let mut rest = None;
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(e @ ('"' | '\\')) => out.push(e),
                _ => return None,
            },
            '"' => {
                rest = Some(chars.as_str());
                break;
            }
            c if (' '..='~').contains(&c) => out.push(c),
            _ => return None,
        }
    }
    // Parameters: `;key` or `;key=value`, keys lowercase tokens; the values are not interpreted.
    let rest = rest?;
    if !rest.is_empty() {
        let ok = rest.split(';').skip(1).all(|p| {
            let key = p.trim_start_matches(' ').split('=').next().unwrap_or("");
            !key.is_empty() && key.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-.*".contains(&b))
        }) && rest.starts_with(';');
        if !ok {
            return None;
        }
    }
    Some(out)
}


/// RFC 7541 Appendix B: (code, bit length) of the 256 byte values and EOS.
const HUFFMAN: [(u32, u8); 257] = [
    (0x1ff8,13), (0x7fffd8,23), (0xfffffe2,28), (0xfffffe3,28), (0xfffffe4,28), (0xfffffe5,28), (0xfffffe6,28),
    (0xfffffe7,28), (0xfffffe8,28), (0xffffea,24), (0x3ffffffc,30), (0xfffffe9,28), (0xfffffea,28), (0x3ffffffd,30),
    (0xfffffeb,28), (0xfffffec,28), (0xfffffed,28), (0xfffffee,28), (0xfffffef,28), (0xffffff0,28), (0xffffff1,28),
    (0xffffff2,28), (0x3ffffffe,30), (0xffffff3,28), (0xffffff4,28), (0xffffff5,28), (0xffffff6,28), (0xffffff7,28),
    (0xffffff8,28), (0xffffff9,28), (0xffffffa,28), (0xffffffb,28), (0x14,6), (0x3f8,10), (0x3f9,10), (0xffa,12),
    (0x1ff9,13), (0x15,6), (0xf8,8), (0x7fa,11), (0x3fa,10), (0x3fb,10), (0xf9,8), (0x7fb,11), (0xfa,8), (0x16,6),
    (0x17,6), (0x18,6), (0x0,5), (0x1,5), (0x2,5), (0x19,6), (0x1a,6), (0x1b,6), (0x1c,6), (0x1d,6), (0x1e,6),
    (0x1f,6), (0x5c,7), (0xfb,8), (0x7ffc,15), (0x20,6), (0xffb,12), (0x3fc,10), (0x1ffa,13), (0x21,6), (0x5d,7),
    (0x5e,7), (0x5f,7), (0x60,7), (0x61,7), (0x62,7), (0x63,7), (0x64,7), (0x65,7), (0x66,7), (0x67,7), (0x68,7),
    (0x69,7), (0x6a,7), (0x6b,7), (0x6c,7), (0x6d,7), (0x6e,7), (0x6f,7), (0x70,7), (0x71,7), (0x72,7), (0xfc,8),
    (0x73,7), (0xfd,8), (0x1ffb,13), (0x7fff0,19), (0x1ffc,13), (0x3ffc,14), (0x22,6), (0x7ffd,15), (0x3,5), (0x23,6),
    (0x4,5), (0x24,6), (0x5,5), (0x25,6), (0x26,6), (0x27,6), (0x6,5), (0x74,7), (0x75,7), (0x28,6), (0x29,6),
    (0x2a,6), (0x7,5), (0x2b,6), (0x76,7), (0x2c,6), (0x8,5), (0x9,5), (0x2d,6), (0x77,7), (0x78,7), (0x79,7),
    (0x7a,7), (0x7b,7), (0x7ffe,15), (0x7fc,11), (0x3ffd,14), (0x1ffd,13), (0xffffffc,28), (0xfffe6,20), (0x3fffd2,22),
    (0xfffe7,20), (0xfffe8,20), (0x3fffd3,22), (0x3fffd4,22), (0x3fffd5,22), (0x7fffd9,23), (0x3fffd6,22),
    (0x7fffda,23), (0x7fffdb,23), (0x7fffdc,23), (0x7fffdd,23), (0x7fffde,23), (0xffffeb,24), (0x7fffdf,23),
    (0xffffec,24), (0xffffed,24), (0x3fffd7,22), (0x7fffe0,23), (0xffffee,24), (0x7fffe1,23), (0x7fffe2,23),
    (0x7fffe3,23), (0x7fffe4,23), (0x1fffdc,21), (0x3fffd8,22), (0x7fffe5,23), (0x3fffd9,22), (0x7fffe6,23),
    (0x7fffe7,23), (0xffffef,24), (0x3fffda,22), (0x1fffdd,21), (0xfffe9,20), (0x3fffdb,22), (0x3fffdc,22),
    (0x7fffe8,23), (0x7fffe9,23), (0x1fffde,21), (0x7fffea,23), (0x3fffdd,22), (0x3fffde,22), (0xfffff0,24),
    (0x1fffdf,21), (0x3fffdf,22), (0x7fffeb,23), (0x7fffec,23), (0x1fffe0,21), (0x1fffe1,21), (0x3fffe0,22),
    (0x1fffe2,21), (0x7fffed,23), (0x3fffe1,22), (0x7fffee,23), (0x7fffef,23), (0xfffea,20), (0x3fffe2,22),
    (0x3fffe3,22), (0x3fffe4,22), (0x7ffff0,23), (0x3fffe5,22), (0x3fffe6,22), (0x7ffff1,23), (0x3ffffe0,26),
    (0x3ffffe1,26), (0xfffeb,20), (0x7fff1,19), (0x3fffe7,22), (0x7ffff2,23), (0x3fffe8,22), (0x1ffffec,25),
    (0x3ffffe2,26), (0x3ffffe3,26), (0x3ffffe4,26), (0x7ffffde,27), (0x7ffffdf,27), (0x3ffffe5,26), (0xfffff1,24),
    (0x1ffffed,25), (0x7fff2,19), (0x1fffe3,21), (0x3ffffe6,26), (0x7ffffe0,27), (0x7ffffe1,27), (0x3ffffe7,26),
    (0x7ffffe2,27), (0xfffff2,24), (0x1fffe4,21), (0x1fffe5,21), (0x3ffffe8,26), (0x3ffffe9,26), (0xffffffd,28),
    (0x7ffffe3,27), (0x7ffffe4,27), (0x7ffffe5,27), (0xfffec,20), (0xfffff3,24), (0xfffed,20), (0x1fffe6,21),
    (0x3fffe9,22), (0x1fffe7,21), (0x1fffe8,21), (0x7ffff3,23), (0x3fffea,22), (0x3fffeb,22), (0x1ffffee,25),
    (0x1ffffef,25), (0xfffff4,24), (0xfffff5,24), (0x3ffffea,26), (0x7ffff4,23), (0x3ffffeb,26), (0x7ffffe6,27),
    (0x3ffffec,26), (0x3ffffed,26), (0x7ffffe7,27), (0x7ffffe8,27), (0x7ffffe9,27), (0x7ffffea,27), (0x7ffffeb,27),
    (0xffffffe,28), (0x7ffffec,27), (0x7ffffed,27), (0x7ffffee,27), (0x7ffffef,27), (0x7fffff0,27), (0x3ffffee,26),
    (0x3fffffff,30),
];

/// RFC 9204 Appendix A.
const QPACK_STATIC: [(&str, &str); 99] = [
    (":authority",""), (":path","/"), ("age","0"), ("content-disposition",""), ("content-length","0"), ("cookie",""),
    ("date",""), ("etag",""), ("if-modified-since",""), ("if-none-match",""), ("last-modified",""), ("link",""),
    ("location",""), ("referer",""), ("set-cookie",""), (":method","CONNECT"), (":method","DELETE"), (":method","GET"),
    (":method","HEAD"), (":method","OPTIONS"), (":method","POST"), (":method","PUT"), (":scheme","http"),
    (":scheme","https"), (":status","103"), (":status","200"), (":status","304"), (":status","404"), (":status","503"),
    ("accept","*/*"), ("accept","application/dns-message"), ("accept-encoding","gzip, deflate, br"),
    ("accept-ranges","bytes"), ("access-control-allow-headers","cache-control"),
    ("access-control-allow-headers","content-type"), ("access-control-allow-origin","*"),
    ("cache-control","max-age=0"), ("cache-control","max-age=2592000"), ("cache-control","max-age=604800"),
    ("cache-control","no-cache"), ("cache-control","no-store"), ("cache-control","public, max-age=31536000"),
    ("content-encoding","br"), ("content-encoding","gzip"), ("content-type","application/dns-message"),
    ("content-type","application/javascript"), ("content-type","application/json"),
    ("content-type","application/x-www-form-urlencoded"), ("content-type","image/gif"), ("content-type","image/jpeg"),
    ("content-type","image/png"), ("content-type","text/css"), ("content-type","text/html; charset=utf-8"),
    ("content-type","text/plain"), ("content-type","text/plain;charset=utf-8"), ("range","bytes=0-"),
    ("strict-transport-security","max-age=31536000"),
    ("strict-transport-security","max-age=31536000; includesubdomains"),
    ("strict-transport-security","max-age=31536000; includesubdomains; preload"), ("vary","accept-encoding"),
    ("vary","origin"), ("x-content-type-options","nosniff"), ("x-xss-protection","1; mode=block"), (":status","100"),
    (":status","204"), (":status","206"), (":status","302"), (":status","400"), (":status","403"), (":status","421"),
    (":status","425"), (":status","500"), ("accept-language",""), ("access-control-allow-credentials","FALSE"),
    ("access-control-allow-credentials","TRUE"), ("access-control-allow-headers","*"),
    ("access-control-allow-methods","get"), ("access-control-allow-methods","get, post, options"),
    ("access-control-allow-methods","options"), ("access-control-expose-headers","content-length"),
    ("access-control-request-headers","content-type"), ("access-control-request-method","get"),
    ("access-control-request-method","post"), ("alt-svc","clear"), ("authorization",""),
    ("content-security-policy","script-src 'none'; object-src 'none'; base-uri 'none'"), ("early-data","1"),
    ("expect-ct",""), ("forwarded",""), ("if-range",""), ("origin",""), ("purpose","prefetch"), ("server",""),
    ("timing-allow-origin","*"), ("upgrade-insecure-requests","1"), ("user-agent",""), ("x-forwarded-for",""),
    ("x-frame-options","deny"), ("x-frame-options","sameorigin"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints_are_rfc9000_a1() {
        for (value, bytes) in [
            (37u64, vec![0x25]),
            (15293, vec![0x7b, 0xbd]),
            (494_878_333, vec![0x9d, 0x7f, 0x3e, 0x7d]),
            (151_288_809_941_952_652, vec![0xc2, 0x19, 0x7c, 0x5e, 0xff, 0x14, 0xe8, 0x8c]),
        ] {
            let mut out = Vec::new();
            put_varint(&mut out, value);
            assert_eq!(out, bytes);
            assert_eq!(get_varint(&bytes), Some((value, bytes.len())));
        }
        assert_eq!(get_varint(&[0x7b]), None);
        assert_eq!(get_varint(&[]), None);
    }

    #[test]
    fn error_code_mapping_skips_reserved_codes() {
        assert_eq!(wt_to_http(0), 0x52e4_a40f_a8db);
        assert_eq!(wt_to_http(33), 0x52e4_a40f_a8db + 34);
        for n in [0u32, 1, 29, 30, 31, 59, 60, 61, 139, 0xffff, u32::MAX] {
            assert_eq!(http_to_wt(wt_to_http(n)), Some(n), "{n}");
        }
        // 0x1e (30) is the reserved offset of every block of 0x1f.
        assert_eq!(http_to_wt(0x52e4_a40f_a8db + 0x1e), None);
        assert_eq!(http_to_wt(0), None);
        assert_eq!(http_to_wt(wt_to_http(u32::MAX) + 1), None);
    }

    #[test]
    fn huffman_follows_rfc7541_c4() {
        let coded = [0xf1, 0xe3, 0xc2, 0xe5, 0xf2, 0x3a, 0x6b, 0xa0, 0xab, 0x90, 0xf4, 0xff];
        assert_eq!(huffman_decode(&coded).unwrap(), b"www.example.com");
        let coded = [0xa8, 0xeb, 0x10, 0x64, 0x9c, 0xbf];
        assert_eq!(huffman_decode(&coded).unwrap(), b"no-cache");
        // `0` is the 5-bit code 00000; the three bits after it are padding that is not ones.
        assert!(huffman_decode(&[0x00]).is_err());
        assert_eq!(huffman_decode(&[]).unwrap(), b"");
    }

    #[test]
    fn huffman_table_is_complete() {
        // Kraft equality: the code is complete, so no bit string is both a code and a prefix of another.
        let sum: u128 = HUFFMAN.iter().map(|(_, len)| 1u128 << (30 - len)).sum();
        assert_eq!(sum, 1u128 << 30);
        assert_eq!(QPACK_STATIC[25], (":status", "200"));
        assert_eq!(QPACK_STATIC[15], (":method", "CONNECT"));
        assert_eq!(QPACK_STATIC[98].0, "x-frame-options");
    }

    #[test]
    fn request_fields_round_trip() {
        let frame = connect_request(
            "web-platform.test:1234",
            "/webtransport/handlers/echo.py?a=b",
            &[("origin".into(), "https://web-platform.test:8443".into()), ("wt-available-protocols".into(), sf_string("a\"b"))],
        );
        let mut reader = FrameReader::default();
        reader.push(&frame);
        let (typ, payload) = reader.next().unwrap().unwrap();
        assert_eq!(typ, FRAME_HEADERS);
        let fields = decode_fields(&payload).unwrap();
        assert_eq!(fields[0], (":method".to_owned(), "CONNECT".to_owned()));
        assert_eq!(fields[2], (":authority".to_owned(), "web-platform.test:1234".to_owned()));
        assert_eq!(fields[4], (":protocol".to_owned(), "webtransport".to_owned()));
        assert_eq!(fields[6], ("wt-available-protocols".to_owned(), "\"a\\\"b\"".to_owned()));
    }

    #[test]
    fn response_fields_use_the_static_table_and_literals() {
        // :status 200 (static 25), then `wt-protocol: "b"` as a literal name and a Huffman-free value.
        let mut section = vec![0, 0, 0xc0 | 25];
        put_prefix_int(&mut section, 0x20, 3, 11);
        section.extend_from_slice(b"wt-protocol");
        put_prefix_int(&mut section, 0, 7, 3);
        section.extend_from_slice(b"\"b\"");
        let fields = decode_fields(&section).unwrap();
        assert_eq!(fields[0], (":status".to_owned(), "200".to_owned()));
        assert_eq!(fields[1], ("wt-protocol".to_owned(), "\"b\"".to_owned()));
        // A section that needs the dynamic table is refused.
        assert!(decode_fields(&[1, 0, 0x80]).is_err());
        assert!(decode_fields(&[0, 0, 0x81]).is_err());
        assert!(decode_fields(&[0, 0, 0x10]).is_err());
    }

    #[test]
    fn peer_settings_decide_webtransport() {
        let mut payload = Vec::new();
        for (id, v) in [(0x08u64, 1u64), (0x33, 1), (0xc671706a, 1)] {
            put_varint(&mut payload, id);
            put_varint(&mut payload, v);
        }
        assert!(PeerSettings::parse(&payload).unwrap().webtransport());
        let mut missing = Vec::new();
        for (id, v) in [(0x08u64, 1u64), (0xc671706a, 1)] {
            put_varint(&mut missing, id);
            put_varint(&mut missing, v);
        }
        assert!(!PeerSettings::parse(&missing).unwrap().webtransport());
        // A duplicated identifier is malformed.
        let mut dup = payload.clone();
        put_varint(&mut dup, 0x08);
        put_varint(&mut dup, 1);
        assert!(PeerSettings::parse(&dup).is_none());
        // The pre-07 pair.
        let mut legacy = Vec::new();
        for (id, v) in [(0x08u64, 1u64), (0xffd277, 1), (0x2b603742, 1), (0x2b603743, 4)] {
            put_varint(&mut legacy, id);
            put_varint(&mut legacy, v);
        }
        assert_eq!(PeerSettings::parse(&legacy).unwrap().max_sessions, 4);
    }

    #[test]
    fn control_stream_start_parses_back() {
        let bytes = control_stream_start();
        let (stream_type, n) = get_varint(&bytes).unwrap();
        assert_eq!(stream_type, STREAM_CONTROL);
        let mut reader = FrameReader::default();
        reader.push(&bytes[n..]);
        let (typ, payload) = reader.next().unwrap().unwrap();
        assert_eq!(typ, FRAME_SETTINGS);
        // SETTINGS_ENABLE_CONNECT_PROTOCOL is the server's to send, so `webtransport()` (the check on a server's
        // SETTINGS) is false for ours; what a client's SETTINGS must carry is H3_DATAGRAM and a WebTransport session limit.
        let settings = PeerSettings::parse(&payload).unwrap();
        assert!(settings.datagram && settings.max_sessions > 0 && !settings.connect_protocol);
    }

    #[test]
    fn frames_arrive_in_pieces() {
        let mut whole = Vec::new();
        put_frame(&mut whole, 0x21, b"grease");
        put_frame(&mut whole, FRAME_DATA, b"hello");
        let mut reader = FrameReader::default();
        for b in &whole[..whole.len() - 1] {
            reader.push(&[*b]);
        }
        assert_eq!(reader.next().unwrap(), Some((0x21, b"grease".to_vec())));
        assert_eq!(reader.next().unwrap(), None);
        reader.push(&whole[whole.len() - 1..]);
        assert_eq!(reader.next().unwrap(), Some((FRAME_DATA, b"hello".to_vec())));
        let mut huge = Vec::new();
        put_varint(&mut huge, FRAME_DATA);
        put_varint(&mut huge, MAX_FRAME + 1);
        let mut reader = FrameReader::default();
        reader.push(&huge);
        assert!(reader.next().is_err());
    }

    #[test]
    fn a_hostile_field_section_is_refused_without_being_decoded() {
        // 1 MiB of one-byte indexed lines (static index 1 = ":path /"): 128 fields are the most that are admitted.
        let mut bomb = vec![0, 0];
        bomb.extend(std::iter::repeat(0xC1).take(MAX_FRAME as usize));
        assert_eq!(decode_fields(&bomb), Err(FieldError("field section too large")));
        // The fields of a normal response fit.
        let mut ok = vec![0, 0];
        ok.extend(std::iter::repeat(0xC1).take(MAX_FIELDS));
        assert_eq!(decode_fields(&ok).unwrap().len(), MAX_FIELDS);
        // One literal value over the byte budget.
        let mut big = vec![0, 0];
        put_prefix_int(&mut big, 0x20, 3, 1);
        big.push(b'a');
        put_prefix_int(&mut big, 0, 7, MAX_FIELD_SECTION as u64);
        big.extend(std::iter::repeat(b'v').take(MAX_FIELD_SECTION));
        assert_eq!(decode_fields(&big), Err(FieldError("field section too large")));
    }

    #[test]
    fn our_settings_limit_the_field_section() {
        let bytes = control_stream_start();
        let (_, n) = get_varint(&bytes).unwrap();
        let mut reader = FrameReader::default();
        reader.push(&bytes[n..]);
        let (_, payload) = reader.next().unwrap().unwrap();
        let mut rest = &payload[..];
        let mut found = None;
        while !rest.is_empty() {
            let (id, a) = get_varint(rest).unwrap();
            let (value, b) = get_varint(&rest[a..]).unwrap();
            rest = &rest[a + b..];
            if id == SETTING_MAX_FIELD_SECTION_SIZE {
                found = Some(value);
            }
        }
        assert_eq!(found, Some(MAX_FIELD_SECTION as u64));
    }

    #[test]
    fn tiny_frames_are_read_in_linear_time() {
        // 32,768 empty DATA frames in one chunk: the read position moves, the buffer is not shifted per frame.
        let mut chunk = Vec::new();
        for _ in 0..32_768 {
            put_frame(&mut chunk, FRAME_DATA, &[]);
        }
        let mut reader = FrameReader::default();
        reader.push(&chunk);
        let mut n = 0;
        while let Some((typ, payload)) = reader.next().unwrap() {
            assert_eq!((typ, payload.len()), (FRAME_DATA, 0));
            n += 1;
        }
        assert_eq!((n, reader.pending()), (32_768, 0));
        // Partial data after consumed frames survives the compaction of the next push.
        let mut part = Vec::new();
        put_frame(&mut part, FRAME_DATA, b"abc");
        reader.push(&part[..3]);
        assert_eq!(reader.next().unwrap(), None);
        reader.push(&part[3..]);
        assert_eq!(reader.next().unwrap(), Some((FRAME_DATA, b"abc".to_vec())));
        let mut capsules = CapsuleReader::default();
        let mut caps = Vec::new();
        for _ in 0..32_768 {
            put_varint(&mut caps, 0x21);
            put_varint(&mut caps, 0);
        }
        capsules.push(&caps);
        let mut n = 0;
        while let Some(c) = capsules.next().unwrap() {
            assert_eq!(c, Capsule::Other);
            n += 1;
        }
        assert_eq!((n, capsules.pending()), (32_768, 0));
    }

    fn settings_frame(entries: &[(u64, u64)]) -> Vec<u8> {
        let mut payload = Vec::new();
        for (id, value) in entries {
            put_varint(&mut payload, *id);
            put_varint(&mut payload, *value);
        }
        let mut out = Vec::new();
        put_frame(&mut out, FRAME_SETTINGS, &payload);
        out
    }

    #[test]
    fn the_control_stream_takes_one_settings_frame() {
        let mut control = ControlStream::new();
        control.push(&settings_frame(&[(SETTING_ENABLE_CONNECT_PROTOCOL, 1)]));
        assert!(matches!(control.next(), Ok(Some(ControlEvent::Settings(_)))));
        // Grease and GOAWAY-like frames after SETTINGS are skipped.
        let mut other = Vec::new();
        put_frame(&mut other, 0x21, b"grease");
        control.push(&other);
        assert_eq!(control.next(), Ok(Some(ControlEvent::Other)));
        // PRODUCT: a second SETTINGS frame is H3_FRAME_UNEXPECTED (RFC 9114 7.2.4), and is not parsed at all.
        control.push(&settings_frame(&[(SETTING_QPACK_MAX_TABLE_CAPACITY, 0)]));
        assert_eq!(control.next(), Err(H3_FRAME_UNEXPECTED));
    }

    #[test]
    fn each_peer_stream_of_a_fixed_kind_is_accepted_once() {
        let mut streams = PeerStreams::default();
        for kind in [STREAM_CONTROL, STREAM_QPACK_ENCODER, STREAM_QPACK_DECODER] {
            assert_eq!(streams.register(kind), Ok(()));
        }
        for kind in [STREAM_CONTROL, STREAM_QPACK_ENCODER, STREAM_QPACK_DECODER] {
            assert_eq!(streams.register(kind), Err(H3_STREAM_CREATION_ERROR), "{kind}");
        }
        // Streams of other types are not limited here (WT_UNI streams, push streams and grease are handled by the caller).
        for _ in 0..3 {
            assert_eq!(streams.register(WT_UNI), Ok(()));
            assert_eq!(streams.register(0x21), Ok(()));
        }
    }

    #[test]
    fn control_stream_frames_that_rfc_9114_forbids_are_connection_errors() {
        // After SETTINGS: PUSH_PROMISE, MAX_PUSH_ID (a client's frame), and the reserved HTTP/2 types.
        for typ in [0x05u64, 0x0d, 0x02, 0x06, 0x08, 0x09] {
            let mut control = ControlStream::new();
            control.push(&settings_frame(&[(0x33, 1)]));
            assert!(control.next().is_ok());
            let mut frame = Vec::new();
            put_frame(&mut frame, typ, b"x");
            control.push(&frame);
            assert_eq!(control.next(), Err(H3_FRAME_UNEXPECTED), "frame type {typ:#x}");
        }
        // GOAWAY (7), CANCEL_PUSH (3) and grease stay legal.
        for typ in [0x07u64, 0x03, 0x21, 0x1f * 3 + 0x21] {
            let mut control = ControlStream::new();
            control.push(&settings_frame(&[(0x33, 1)]));
            assert!(control.next().is_ok());
            let mut frame = Vec::new();
            put_frame(&mut frame, typ, b"x");
            control.push(&frame);
            assert_eq!(control.next(), Ok(Some(ControlEvent::Other)), "frame type {typ:#x}");
        }
        assert_eq!(H3_CLOSED_CRITICAL_STREAM, 0x104);
    }

    #[test]
    fn the_control_frame_limit_is_exact() {
        // A SETTINGS payload of exactly CONTROL_FRAME_MAX bytes parses; one byte more is refused at its header.
        // 3-byte entries (2-byte id, 1-byte value) and 5-byte entries (4-byte id, 1-byte value) give any size >= 8.
        fn payload_of(len: usize) -> Vec<(u64, u64)> {
            let (mut small, mut big) = (0usize, 0usize);
            for b in 0..=len / 5 {
                let rest = len - 5 * b;
                if rest % 3 == 0 {
                    (small, big) = (rest / 3, b);
                }
            }
            let mut entries: Vec<(u64, u64)> = (0..small as u64).map(|i| (0x1000 + i, 0)).collect();
            entries.extend((0..big as u64).map(|i| (0x10_0000 + i, 0)));
            entries
        }
        let ok = settings_frame(&payload_of(CONTROL_FRAME_MAX as usize));
        let mut control = ControlStream::new();
        control.push(&ok);
        assert!(matches!(control.next(), Ok(Some(ControlEvent::Settings(_)))));
        let over = settings_frame(&payload_of(CONTROL_FRAME_MAX as usize + 1));
        let mut control = ControlStream::new();
        control.push(&over);
        assert_eq!(control.next(), Err(H3_EXCESSIVE_LOAD));
    }

    #[test]
    fn the_control_stream_refuses_what_rfc_9114_forbids() {
        // Anything but SETTINGS first.
        let mut control = ControlStream::new();
        let mut other = Vec::new();
        put_frame(&mut other, 0x21, b"x");
        control.push(&other);
        assert_eq!(control.next(), Err(H3_MISSING_SETTINGS));
        // A duplicated setting identifier.
        let mut control = ControlStream::new();
        control.push(&settings_frame(&[(0x33, 1), (0x33, 1)]));
        assert_eq!(control.next(), Err(H3_SETTINGS_ERROR));
        // DATA on the control stream.
        let mut control = ControlStream::new();
        control.push(&settings_frame(&[(0x33, 1)]));
        assert!(control.next().is_ok());
        let mut data = Vec::new();
        put_frame(&mut data, FRAME_DATA, b"x");
        control.push(&data);
        assert_eq!(control.next(), Err(H3_FRAME_UNEXPECTED));
    }

    #[test]
    fn an_oversized_control_frame_is_refused_at_its_header() {
        // A SETTINGS frame of 1 MiB (200,000 settings to parse) is an error as soon as its length is known, with
        // none of its payload buffered or parsed.
        let mut header = Vec::new();
        put_varint(&mut header, FRAME_SETTINGS);
        put_varint(&mut header, MAX_FRAME);
        let mut control = ControlStream::new();
        control.push(&header);
        assert_eq!(control.next(), Err(H3_EXCESSIVE_LOAD));
        assert!(header.len() < 16);
        // The largest allowed size still parses.
        let mut entries = Vec::new();
        for i in 0..(CONTROL_FRAME_MAX / 4) {
            entries.push((0x1000 + i, 0));
        }
        let mut control = ControlStream::new();
        control.push(&settings_frame(&entries[..400]));
        assert!(matches!(control.next(), Ok(Some(ControlEvent::Settings(_)))));
    }

    #[test]
    fn a_drain_flood_produces_one_event_and_buffers_nothing() {
        // 8 MiB of WT_DRAIN_SESSION capsules (5 bytes each, 1.7 million) in DATA frames of 60,000 bytes, as a hostile
        // server would send them: one event in all, and nothing is held between frames. (The reviewer's server used
        // DATA frames of 160 KB: any frame up to MAX_FRAME is read, so the session survives them as well.)
        let mut capsule = Vec::new();
        put_varint(&mut capsule, CAPSULE_DRAIN_SESSION);
        put_varint(&mut capsule, 0);
        let mut frame = Vec::new();
        put_frame(&mut frame, FRAME_DATA, &capsule.repeat(12_000));
        assert_eq!(capsule.len() * 12_000, 60_000);
        let mut session = SessionCapsules::new(FrameReader::default());
        let (mut events, mut capsules_read, mut most_pending) = (0usize, 0usize, 0usize);
        for _ in 0..(8 << 20) / 60_000 + 1 {
            session.push(&frame);
            while let Some(event) = session.next().unwrap() {
                assert_eq!(event, SessionEvent::Drain);
                events += 1;
            }
            capsules_read += 12_000;
            most_pending = most_pending.max(session.pending());
        }
        assert!(capsules_read >= 1_600_000);
        assert_eq!(events, 1);
        assert_eq!(most_pending, 0);
        // The same flood in DATA frames of 164 KB (what the reviewer's hostile server sent): still one event in all.
        let mut session = SessionCapsules::new(FrameReader::default());
        let mut big = Vec::new();
        put_frame(&mut big, FRAME_DATA, &capsule.repeat(32_768));
        let mut events = 0;
        for _ in 0..(8 << 20) / (capsule.len() * 32_768) + 1 {
            session.push(&big);
            while let Some(event) = session.next().unwrap() {
                assert_eq!(event, SessionEvent::Drain);
                events += 1;
            }
            assert_eq!(session.pending(), 0);
        }
        assert_eq!(events, 1);
        // CLOSE after the flood still ends the session; unknown capsules and non-DATA frames are skipped silently.
        let mut session = SessionCapsules::new(FrameReader::default());
        let mut unknown = Vec::new();
        put_varint(&mut unknown, 0x1234);
        put_varint(&mut unknown, 3);
        unknown.extend_from_slice(b"abc");
        let mut out = Vec::new();
        put_frame(&mut out, 0x21, b"grease");
        put_frame(&mut out, FRAME_DATA, &unknown);
        session.push(&out);
        assert_eq!(session.next(), Ok(None));
        session.push(&close_capsule_frame(7, "bye"));
        assert_eq!(session.next(), Ok(Some(SessionEvent::Close { code: 7, reason: "bye".into() })));
    }

    #[test]
    fn capsules_are_buffered_up_to_a_limit() {
        // A capsule that claims more than MAX_CAPSULE is an error at its header; one byte per DATA frame feeds a
        // capsule that is within the limit in linear time (compaction is amortised).
        let mut big = Vec::new();
        put_varint(&mut big, 0x1234);
        put_varint(&mut big, MAX_CAPSULE + 1);
        let mut session = SessionCapsules::new(FrameReader::default());
        let mut frame = Vec::new();
        put_frame(&mut frame, FRAME_DATA, &big);
        session.push(&frame);
        assert_eq!(session.next(), Err(()));
        let mut ok = Vec::new();
        put_varint(&mut ok, 0x1234);
        put_varint(&mut ok, MAX_CAPSULE);
        ok.extend(std::iter::repeat(0u8).take(MAX_CAPSULE as usize));
        let mut session = SessionCapsules::new(FrameReader::default());
        for byte in &ok {
            let mut frame = Vec::new();
            put_frame(&mut frame, FRAME_DATA, &[*byte]);
            session.push(&frame);
            assert_eq!(session.next(), Ok(None));
        }
        assert_eq!(session.pending(), 0);
    }

    #[test]
    fn a_gauge_refuses_at_its_limit_and_gives_places_back() {
        let gauge = Gauge::new(256);
        let held: Vec<InFlight> = (0..256).map(|_| gauge.enter().expect("room")).collect();
        assert_eq!(gauge.level(), 256);
        // Datagrams and unread streams past the limit are dropped by the caller, and cost nothing.
        for _ in 0..10_000 {
            assert!(gauge.enter().is_none());
        }
        assert_eq!(gauge.level(), 256);
        drop(held);
        assert_eq!(gauge.level(), 0);
        assert!(gauge.enter().is_some());
        assert_eq!(gauge.level(), 0);
    }

    #[test]
    fn untouched_peer_streams_are_counted_even_after_they_end() {
        // The server opens and resets streams as fast as QUIC lets it (each reset returns its credit), and the page
        // never reads: the 256th is the last one admitted, however many streams the peer opens afterwards.
        let mut unread = UnreadStreams::new(256);
        let mut admitted = 0;
        for id in 0..10_000u64 {
            // `id` is a key the session allocates only for admitted streams, as the accept tasks do; here the peer's
            // stream ends (reset) right after being admitted, which does not touch the owner's place.
            if unread.admit(1 << 40 | id) {
                admitted += 1;
            }
        }
        assert_eq!((admitted, unread.len()), (256, 256));
        // The owner uses 10 of them (a read, a cancel, a write): their places are free again, and only those.
        for id in 0..10u64 {
            unread.touch(1 << 40 | id);
        }
        assert_eq!(unread.len(), 246);
        let mut again = 0;
        for id in 20_000..30_000u64 {
            if unread.admit(1 << 40 | id) {
                again += 1;
            }
        }
        assert_eq!((again, unread.len()), (10, 256));
        // Touching a key twice, or one that was never admitted, gives nothing back.
        unread.touch(1 << 40);
        unread.touch(7);
        assert_eq!(unread.len(), 256);
        // The end of the session frees everything.
        unread.clear();
        assert_eq!(unread.len(), 0);
        assert!(unread.admit(1));
    }

    #[test]
    fn peer_streams_taken_by_the_page_free_their_place_whether_or_not_they_were_reset() {
        // 300 cycles of: the peer opens a stream and resets it, the page takes it from its queue (`accepted`). The
        // 300th is admitted like the first: no place is kept by a stream that left the queue.
        let mut unread = UnreadStreams::new(256);
        for id in 0..300u64 {
            assert!(unread.admit(id), "stream {id} was refused");
            unread.touch(id);
        }
        assert_eq!(unread.len(), 0);
        // 300 opened and reset, none taken: at most 256 are queued (the JS queue is as long as this count).
        let mut queued = 0;
        for id in 1000..1300u64 {
            if unread.admit(id) {
                queued += 1;
            }
        }
        assert_eq!((queued, unread.len()), (256, 256));
        // The page takes the oldest 50: 50 more are admitted, in any order of taking.
        for id in (1000..1050u64).rev() {
            unread.touch(id);
        }
        let more = (2000..2300u64).filter(|id| unread.admit(*id)).count();
        assert_eq!((more, unread.len()), (50, 256));
    }

    #[test]
    fn a_page_that_takes_streams_and_never_reads_them_holds_at_most_the_limit() {
        // 300 streams opened by the peer and taken by the page (it is at the queue as they arrive), none read, none ended:
        // 256 places, and the 257th is refused. Taking a stream does not give its place back while it is open and unused.
        let mut unread = UnreadStreams::new(256);
        let mut refused = 0;
        for id in 0..300u64 {
            if unread.admit(id) {
                unread.accept(id, false);
            } else {
                refused += 1;
            }
        }
        assert_eq!((unread.len(), refused), (256, 44));
        assert!(!unread.admit(1000), "the 257th stream was admitted");
        // The first use of a taken stream frees it, and so does its end (a reset or a finished stream).
        unread.touch(0);
        unread.ended(1);
        unread.ended(2);
        assert_eq!(unread.len(), 253);
        assert!(unread.admit(2000) && unread.admit(2001) && unread.admit(2002));
        // A stream that ended before the page took it from the queue keeps its place until it is taken.
        let mut unread = UnreadStreams::new(256);
        assert!(unread.admit(7));
        unread.ended(7);
        assert_eq!(unread.len(), 1);
        unread.accept(7, true);
        assert_eq!(unread.len(), 0);
    }

    #[test]
    fn open_reset_accept_cycles_free_their_places_in_either_order() {
        let mut unread = UnreadStreams::new(256);
        for id in 0..300u64 {
            assert!(unread.admit(id), "stream {id} was refused");
            if id % 2 == 0 {
                // Reset by the peer before the page takes it, then taken.
                unread.ended(id);
                unread.accept(id, true);
            } else {
                // Taken first, reset afterwards.
                unread.accept(id, false);
                unread.ended(id);
            }
        }
        assert_eq!(unread.len(), 0);
        // Accept, then the first read: freed.
        assert!(unread.admit(5000));
        unread.accept(5000, false);
        assert_eq!(unread.len(), 1);
        unread.touch(5000);
        assert_eq!(unread.len(), 0);
    }

    #[test]
    fn close_capsule_round_trips_across_data_frames() {
        let frame = close_capsule_frame(99, "reason X");
        let mut frames = FrameReader::default();
        frames.push(&frame);
        let (typ, payload) = frames.next().unwrap().unwrap();
        assert_eq!(typ, FRAME_DATA);
        let mut capsules = CapsuleReader::default();
        capsules.push(&payload[..3]);
        assert_eq!(capsules.next().unwrap(), None);
        capsules.push(&payload[3..]);
        assert_eq!(capsules.next().unwrap(), Some(Capsule::Close { code: 99, reason: "reason X".into() }));
        assert_eq!(capsules.next().unwrap(), None);
        // Unknown capsules are skipped, a drain is reported, invalid UTF-8 fails the session.
        let mut raw = Vec::new();
        put_varint(&mut raw, 0x1234);
        put_varint(&mut raw, 2);
        raw.extend_from_slice(&[1, 2]);
        put_varint(&mut raw, 0x78ae);
        put_varint(&mut raw, 0);
        put_varint(&mut raw, 0x2843);
        put_varint(&mut raw, 5);
        raw.extend_from_slice(&[0, 0, 0, 1, 0xff]);
        let mut capsules = CapsuleReader::default();
        capsules.push(&raw);
        assert_eq!(capsules.next().unwrap(), Some(Capsule::Other));
        assert_eq!(capsules.next().unwrap(), Some(Capsule::Drain));
        assert!(capsules.next().is_err());
    }

    #[test]
    fn structured_field_strings() {
        assert_eq!(sf_string("a"), "\"a\"");
        assert_eq!(sf_string("a\"b"), "\"a\\\"b\"");
        assert_eq!(sf_string("a\\b"), "\"a\\\\b\"");
        assert_eq!(parse_sf_string_item("\"b\""), Some("b".into()));
        assert_eq!(parse_sf_string_item("\"b\"; a=c; c=2"), Some("b".into()));
        assert_eq!(parse_sf_string_item("\"a\\\"b\""), Some("a\"b".into()));
        assert_eq!(parse_sf_string_item("b"), None);
        assert_eq!(parse_sf_string_item("\"b"), None);
        assert_eq!(parse_sf_string_item("\"b\" junk"), None);
        assert_eq!(parse_sf_string_item("?1"), None);
    }
}
