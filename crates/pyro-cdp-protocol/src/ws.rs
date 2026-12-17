//! Sans-IO RFC 6455 server-side WebSocket framing.
//!
//! The decoder buffers raw socket bytes, enforces client masking and size
//! limits, reassembles fragmented messages and validates UTF-8 for text. The
//! encoder writes unmasked server frames; [`OutFrame`] lets callers serialize
//! a payload once into a buffer that already reserves room for the header.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WsConfig {
    /// Largest reassembled message accepted from the client.
    pub max_message_size: usize,
}

impl Default for WsConfig {
    fn default() -> Self {
        // Playwright's injected scripts are around 1 MiB; setInputFiles payloads
        // may be larger. 64 MiB bounds memory per connection.
        Self { max_message_size: 64 * 1024 * 1024 }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    /// Close frame; `None` when the client sent no status code.
    Close(Option<(u16, String)>),
}

/// Borrowed view of a decoded WebSocket message, avoiding per-message `String` /
/// `Vec<u8>` allocations when the caller consumes the payload immediately.
#[derive(Debug, PartialEq, Eq)]
pub enum MessageRef<'a> {
    Text(&'a str),
    Binary(&'a [u8]),
    Ping(&'a [u8]),
    Pong(&'a [u8]),
    Close(Option<(u16, &'a str)>),
}

impl MessageRef<'_> {
    pub fn into_owned(self) -> Message {
        match self {
            MessageRef::Text(s) => Message::Text(s.to_owned()),
            MessageRef::Binary(b) => Message::Binary(b.to_vec()),
            MessageRef::Ping(b) => Message::Ping(b.to_vec()),
            MessageRef::Pong(b) => Message::Pong(b.to_vec()),
            MessageRef::Close(c) => Message::Close(c.map(|(code, r)| (code, r.to_owned()))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsError {
    Protocol(&'static str),
    InvalidUtf8,
    MessageTooBig,
}

impl WsError {
    /// Close status code to send before dropping the connection.
    pub fn close_code(&self) -> u16 {
        match self {
            WsError::Protocol(_) => 1002,
            WsError::InvalidUtf8 => 1007,
            WsError::MessageTooBig => 1009,
        }
    }

    /// Close frame reason, so a client sees why the connection ended.
    pub fn close_reason(&self) -> &'static str {
        match self {
            WsError::Protocol(reason) => reason,
            WsError::InvalidUtf8 => "text message is not valid UTF-8",
            WsError::MessageTooBig => "message exceeds --cdp-max-message-size",
        }
    }
}

impl fmt::Display for WsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WsError::Protocol(reason) => write!(f, "websocket protocol error: {reason}"),
            WsError::InvalidUtf8 => f.write_str("websocket text message is not valid UTF-8"),
            WsError::MessageTooBig => f.write_str("websocket message exceeds the configured limit"),
        }
    }
}

impl std::error::Error for WsError {}

const OP_CONTINUATION: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_BINARY: u8 = 0x2;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xA;

const DECODER_SHRINK_THRESHOLD: usize = 256 * 1024;
const DECODER_RETAIN_CAP: usize = 64 * 1024;
/// An oversized buffer is shrunk only after this many consecutive drains
/// that held no large message: a client sending one big script after
/// another (Playwright's injected scripts, `setInputFiles`) keeps its buffer
/// instead of reallocating and faulting in fresh pages every message.
const DECODER_SMALL_DRAINS_BEFORE_SHRINK: u32 = 8;

pub struct Decoder {
    config: WsConfig,
    buf: Vec<u8>,
    /// Bytes of `buf` already consumed.
    pos: usize,
    /// Valid bytes in `buf` (`pos <= end <= buf.len()`). Keeping initialized
    /// tail capacity lets `read_from` read directly from the socket without
    /// zero-filling on every call or copying through a staging buffer.
    end: usize,
    /// Opcode and payload of a fragmented message in progress.
    partial: Option<(u8, Vec<u8>)>,
    /// Reassembled fragmented payload kept alive for [`Decoder::next_message_ref`].
    partial_ready: Vec<u8>,
    failed: bool,
    /// Consecutive drains of an oversized `buf` that held no large message.
    small_drains: u32,
}

impl Decoder {
    pub fn new(config: WsConfig) -> Self {
        Self {
            config,
            buf: Vec::new(),
            pos: 0,
            end: 0,
            partial: None,
            partial_ready: Vec::new(),
            failed: false,
            small_drains: 0,
        }
    }

    /// Every buffered byte was consumed: start over at the front, and give
    /// back an oversized buffer once large messages have stopped coming.
    fn reset_drained(&mut self) {
        let consumed = self.end;
        self.pos = 0;
        self.end = 0;
        if self.buf.len() > DECODER_SHRINK_THRESHOLD {
            if consumed > DECODER_RETAIN_CAP {
                self.small_drains = 0;
            } else {
                self.small_drains += 1;
                if self.small_drains >= DECODER_SMALL_DRAINS_BEFORE_SHRINK {
                    self.small_drains = 0;
                    self.buf.truncate(DECODER_RETAIN_CAP);
                    self.buf.shrink_to_fit();
                }
            }
        }
    }

    fn compact(&mut self) {
        if self.pos == 0 {
            return;
        }
        if self.pos == self.end {
            self.reset_drained();
        } else if self.pos * 2 >= self.end {
            self.buf.copy_within(self.pos..self.end, 0);
            self.end -= self.pos;
            self.pos = 0;
        }
    }

    /// Appends bytes read from the socket.
    pub fn feed(&mut self, data: &[u8]) {
        self.compact();
        let new_end = self.end + data.len();
        if new_end <= self.buf.len() {
            self.buf[self.end..new_end].copy_from_slice(data);
        } else {
            self.buf.truncate(self.end);
            self.buf.extend_from_slice(data);
        }
        self.end = new_end;
    }

    /// Reads up to `chunk_size` bytes directly from `reader` into the decoder's
    /// internal buffer, avoiding an intermediate staging buffer copy.
    pub fn read_from(&mut self, reader: &mut impl std::io::Read, chunk_size: usize) -> std::io::Result<usize> {
        self.compact();
        let need = self.end + chunk_size;
        if self.buf.len() < need {
            self.buf.resize(need, 0);
        }
        let n = reader.read(&mut self.buf[self.end..need])?;
        self.end += n;
        Ok(n)
    }

    /// Reads up to `chunk_size` bytes asynchronously directly into the decoder's
    /// internal buffer, avoiding both an intermediate staging copy and zero-filling
    /// spare capacity.
    pub async fn read_from_async<R: tokio::io::AsyncRead + Unpin>(
        &mut self,
        reader: &mut R,
        chunk_size: usize,
    ) -> std::io::Result<usize> {
        self.compact();
        let need = self.end + chunk_size;
        if self.buf.capacity() < need {
            self.buf.reserve(need - self.buf.len());
        }
        let start = self.end;
        let cap = self.buf.capacity().min(need);
        let init_len = self.buf.len();
        let n = std::future::poll_fn(|cx| {
            let spare = unsafe {
                std::slice::from_raw_parts_mut(
                    self.buf.as_mut_ptr().add(start) as *mut std::mem::MaybeUninit<u8>,
                    cap - start,
                )
            };
            let mut rbuf = tokio::io::ReadBuf::uninit(spare);
            let already_init = init_len.saturating_sub(start).min(cap - start);
            // SAFETY: bytes `start..start + already_init` are within `0..self.buf.len()` and initialized.
            unsafe { rbuf.assume_init(already_init) };
            match std::pin::Pin::new(&mut *reader).poll_read(cx, &mut rbuf) {
                std::task::Poll::Ready(Ok(())) => {
                    let filled = rbuf.filled().len();
                    let new_init = start + rbuf.initialized().len();
                    if new_init > self.buf.len() {
                        // SAFETY: `rbuf.initialized()` bytes were initialized by `poll_read`.
                        unsafe { self.buf.set_len(new_init) };
                    }
                    self.end = start + filled;
                    std::task::Poll::Ready(Ok(filled))
                }
                std::task::Poll::Ready(Err(e)) => std::task::Poll::Ready(Err(e)),
                std::task::Poll::Pending => std::task::Poll::Pending,
            }
        })
        .await?;
        Ok(n)
    }

    /// Unconsumed buffered bytes; lets callers bound read-ahead.
    pub fn buffered(&self) -> usize {
        self.end - self.pos
    }

    /// True while a frame or a fragmented message is incomplete.
    pub fn in_progress(&self) -> bool {
        self.buffered() > 0 || self.partial.is_some()
    }

    /// Decodes the next complete message. After an error the decoder stays
    /// failed: the connection must be closed with [`WsError::close_code`].
    pub fn next_message(&mut self) -> Result<Option<Message>, WsError> {
        if self.failed {
            return Err(WsError::Protocol("decoder already failed"));
        }
        let result = self.decode();
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    /// Decodes the next complete message borrowing directly from the decoder's
    /// internal buffer (zero allocation/copy for single-frame messages).
    pub fn next_message_ref(&mut self) -> Result<Option<MessageRef<'_>>, WsError> {
        if self.failed {
            return Err(WsError::Protocol("decoder already failed"));
        }
        self.decode_ref()
    }

    #[inline]
    fn fail<T>(&mut self, err: WsError) -> Result<T, WsError> {
        self.failed = true;
        Err(err)
    }

    fn reset_if_empty(&mut self) {
        if self.pos == self.end {
            self.reset_drained();
        }
    }

    fn decode(&mut self) -> Result<Option<Message>, WsError> {
        loop {
            let input = &self.buf[self.pos..self.end];
            if input.len() < 2 {
                return Ok(None);
            }
            let fin = input[0] & 0x80 != 0;
            if input[0] & 0x70 != 0 {
                return Err(WsError::Protocol("reserved bits set without a negotiated extension"));
            }
            let opcode = input[0] & 0x0F;
            if input[1] & 0x80 == 0 {
                return Err(WsError::Protocol("client frames must be masked"));
            }
            let (len, mut header_len) = match input[1] & 0x7F {
                126 => {
                    if input.len() < 4 {
                        return Ok(None);
                    }
                    let len = u16::from_be_bytes([input[2], input[3]]);
                    if len < 126 {
                        return Err(WsError::Protocol("payload length is not minimally encoded"));
                    }
                    (u64::from(len), 4)
                }
                127 => {
                    if input.len() < 10 {
                        return Ok(None);
                    }
                    let mut b = [0u8; 8];
                    b.copy_from_slice(&input[2..10]);
                    let len = u64::from_be_bytes(b);
                    if len >> 63 != 0 {
                        return Err(WsError::Protocol("payload length has the high bit set"));
                    }
                    if len <= u64::from(u16::MAX) {
                        return Err(WsError::Protocol("payload length is not minimally encoded"));
                    }
                    (len, 10)
                }
                n => (u64::from(n), 2),
            };
            let is_control = opcode & 0x8 != 0;
            if is_control && (!fin || len > 125) {
                return Err(WsError::Protocol("invalid control frame"));
            }
            let pending = self.partial.as_ref().map_or(0, |(_, p)| p.len() as u64);
            if !is_control && pending + len > self.config.max_message_size as u64 {
                return Err(WsError::MessageTooBig);
            }
            let len = len as usize;
            if input.len() < header_len + 4 + len {
                return Ok(None);
            }
            let mask = [input[header_len], input[header_len + 1], input[header_len + 2], input[header_len + 3]];
            header_len += 4;
            let start = self.pos + header_len;
            self.pos = start + len;

            // Fast path for unfragmented data frames: unmask directly into the
            // owned output buffer (and check ASCII in the same pass for text),
            // avoiding an in-place write to `self.buf` plus a second copy and
            // separate UTF-8 scan.
            if fin && matches!(opcode, OP_TEXT | OP_BINARY) {
                if self.partial.is_some() {
                    return Err(WsError::Protocol("new data frame while a fragmented message is open"));
                }
                let src = &self.buf[start..start + len];
                let res = if opcode == OP_TEXT {
                    unmask_to_string(src, mask).map(Message::Text)
                } else {
                    Ok(Message::Binary(unmask_to_vec(src, mask)))
                };
                self.reset_if_empty();
                return res.map(Some);
            }

            let payload = &mut self.buf[start..start + len];
            unmask(payload, mask);
            let payload = &self.buf[start..start + len];

            match opcode {
                OP_TEXT | OP_BINARY => {
                    if self.partial.is_some() {
                        return Err(WsError::Protocol("new data frame while a fragmented message is open"));
                    }
                    self.partial = Some((opcode, payload.to_vec()));
                }
                OP_CONTINUATION => {
                    let Some((_, data)) = self.partial.as_mut() else {
                        return Err(WsError::Protocol("continuation frame without a fragmented message"));
                    };
                    data.extend_from_slice(payload);
                    if fin {
                        let (op, data) = self.partial.take().expect("checked above");
                        self.reset_if_empty();
                        return finish_data(op, data).map(Some);
                    }
                }
                OP_PING => return Ok(Some(Message::Ping(payload.to_vec()))),
                OP_PONG => return Ok(Some(Message::Pong(payload.to_vec()))),
                OP_CLOSE => return parse_close(payload).map(|c| Some(Message::Close(c))),
                _ => return Err(WsError::Protocol("unknown opcode")),
            }
            self.reset_if_empty();
        }
    }

    fn decode_ref(&mut self) -> Result<Option<MessageRef<'_>>, WsError> {
        loop {
            let input = &self.buf[self.pos..self.end];
            if input.len() < 2 {
                return Ok(None);
            }
            let fin = input[0] & 0x80 != 0;
            if input[0] & 0x70 != 0 {
                return self.fail(WsError::Protocol("reserved bits set without a negotiated extension"));
            }
            let opcode = input[0] & 0x0F;
            if input[1] & 0x80 == 0 {
                return self.fail(WsError::Protocol("client frames must be masked"));
            }
            let (len, mut header_len) = match input[1] & 0x7F {
                126 => {
                    if input.len() < 4 {
                        return Ok(None);
                    }
                    let len = u16::from_be_bytes([input[2], input[3]]);
                    if len < 126 {
                        return self.fail(WsError::Protocol("payload length is not minimally encoded"));
                    }
                    (u64::from(len), 4)
                }
                127 => {
                    if input.len() < 10 {
                        return Ok(None);
                    }
                    let mut b = [0u8; 8];
                    b.copy_from_slice(&input[2..10]);
                    let len = u64::from_be_bytes(b);
                    if len >> 63 != 0 {
                        return self.fail(WsError::Protocol("payload length has the high bit set"));
                    }
                    if len <= u64::from(u16::MAX) {
                        return self.fail(WsError::Protocol("payload length is not minimally encoded"));
                    }
                    (len, 10)
                }
                n => (u64::from(n), 2),
            };
            let is_control = opcode & 0x8 != 0;
            if is_control && (!fin || len > 125) {
                return self.fail(WsError::Protocol("invalid control frame"));
            }
            let pending = self.partial.as_ref().map_or(0, |(_, p)| p.len() as u64);
            if !is_control && pending + len > self.config.max_message_size as u64 {
                return self.fail(WsError::MessageTooBig);
            }
            let len = len as usize;
            if input.len() < header_len + 4 + len {
                return Ok(None);
            }
            let mask = [input[header_len], input[header_len + 1], input[header_len + 2], input[header_len + 3]];
            header_len += 4;
            let start = self.pos + header_len;
            unmask(&mut self.buf[start..start + len], mask);
            self.pos = start + len;

            match opcode {
                OP_TEXT | OP_BINARY => {
                    if self.partial.is_some() {
                        return self.fail(WsError::Protocol("new data frame while a fragmented message is open"));
                    }
                    if fin {
                        if opcode == OP_TEXT {
                            if std::str::from_utf8(&self.buf[start..start + len]).is_err() {
                                return self.fail(WsError::InvalidUtf8);
                            }
                            // SAFETY: validated UTF-8 immediately above.
                            let s = unsafe { std::str::from_utf8_unchecked(&self.buf[start..start + len]) };
                            return Ok(Some(MessageRef::Text(s)));
                        } else {
                            return Ok(Some(MessageRef::Binary(&self.buf[start..start + len])));
                        }
                    }
                    self.partial = Some((opcode, self.buf[start..start + len].to_vec()));
                }
                OP_CONTINUATION => {
                    let Some((_, data)) = self.partial.as_mut() else {
                        return self.fail(WsError::Protocol("continuation frame without a fragmented message"));
                    };
                    data.extend_from_slice(&self.buf[start..start + len]);
                    if fin {
                        let (op, data) = self.partial.take().expect("checked above");
                        self.reset_if_empty();
                        self.partial_ready = data;
                        if op == OP_TEXT {
                            if std::str::from_utf8(&self.partial_ready).is_err() {
                                return self.fail(WsError::InvalidUtf8);
                            }
                            // SAFETY: validated UTF-8 immediately above.
                            let s = unsafe { std::str::from_utf8_unchecked(&self.partial_ready) };
                            return Ok(Some(MessageRef::Text(s)));
                        } else {
                            return Ok(Some(MessageRef::Binary(&self.partial_ready)));
                        }
                    }
                }
                OP_PING => return Ok(Some(MessageRef::Ping(&self.buf[start..start + len]))),
                OP_PONG => return Ok(Some(MessageRef::Pong(&self.buf[start..start + len]))),
                OP_CLOSE => {
                    if let Err(e) = parse_close_ref(&self.buf[start..start + len]) {
                        return self.fail(e);
                    }
                    return parse_close_ref(&self.buf[start..start + len]).map(|c| Some(MessageRef::Close(c)));
                }
                _ => return self.fail(WsError::Protocol("unknown opcode")),
            }
            self.reset_if_empty();
        }
    }
}

fn finish_data(opcode: u8, data: Vec<u8>) -> Result<Message, WsError> {
    if opcode == OP_TEXT {
        String::from_utf8(data).map(Message::Text).map_err(|_| WsError::InvalidUtf8)
    } else {
        Ok(Message::Binary(data))
    }
}

fn parse_close(payload: &[u8]) -> Result<Option<(u16, String)>, WsError> {
    parse_close_ref(payload).map(|opt| opt.map(|(code, reason)| (code, reason.to_owned())))
}

fn parse_close_ref(payload: &[u8]) -> Result<Option<(u16, &str)>, WsError> {
    match payload.len() {
        0 => Ok(None),
        1 => Err(WsError::Protocol("close frame with a one-byte payload")),
        _ => {
            let code = u16::from_be_bytes([payload[0], payload[1]]);
            let valid = matches!(code, 1000..=1003 | 1007..=1014 | 3000..=4999);
            if !valid {
                return Err(WsError::Protocol("invalid close status code"));
            }
            let reason = std::str::from_utf8(&payload[2..]).map_err(|_| WsError::InvalidUtf8)?;
            Ok(Some((code, reason)))
        }
    }
}

/// Unmasks `src` into a new `Vec<u8>` in one pass, returning `(vec, is_ascii)`.
fn unmask_copy(src: &[u8], mask: [u8; 4]) -> (Vec<u8>, bool) {
    let len = src.len();
    let mut out = Vec::<u8>::with_capacity(len);
    let word = u32::from_ne_bytes(mask);
    let wide = u64::from(word) | (u64::from(word) << 32);
    let mut or_wide = 0u64;
    let mut or_tail = 0u8;
    // SAFETY: `out` has capacity `len`; we write every byte in `0..len`
    // before calling `set_len(len)`.
    unsafe {
        let mut s = src.as_ptr();
        let mut d = out.as_mut_ptr();
        let mut rem = len;
        while rem >= 32 {
            let v0 = s.cast::<u64>().read_unaligned() ^ wide;
            let v1 = s.add(8).cast::<u64>().read_unaligned() ^ wide;
            let v2 = s.add(16).cast::<u64>().read_unaligned() ^ wide;
            let v3 = s.add(24).cast::<u64>().read_unaligned() ^ wide;
            d.cast::<u64>().write_unaligned(v0);
            d.add(8).cast::<u64>().write_unaligned(v1);
            d.add(16).cast::<u64>().write_unaligned(v2);
            d.add(24).cast::<u64>().write_unaligned(v3);
            or_wide |= v0 | v1 | v2 | v3;
            s = s.add(32);
            d = d.add(32);
            rem -= 32;
        }
        while rem >= 8 {
            let v = s.cast::<u64>().read_unaligned() ^ wide;
            d.cast::<u64>().write_unaligned(v);
            or_wide |= v;
            s = s.add(8);
            d = d.add(8);
            rem -= 8;
        }
        for i in 0..rem {
            let b = *s.add(i) ^ mask[i & 3];
            *d.add(i) = b;
            or_tail |= b;
        }
        out.set_len(len);
    }
    let is_ascii = (or_wide & 0x8080_8080_8080_8080) == 0 && (or_tail & 0x80) == 0;
    (out, is_ascii)
}

fn unmask_to_string(src: &[u8], mask: [u8; 4]) -> Result<String, WsError> {
    let (out, is_ascii) = unmask_copy(src, mask);
    if is_ascii {
        // SAFETY: every byte has high bit 0 (ASCII), which is valid UTF-8.
        Ok(unsafe { String::from_utf8_unchecked(out) })
    } else {
        String::from_utf8(out).map_err(|_| WsError::InvalidUtf8)
    }
}

fn unmask_to_vec(src: &[u8], mask: [u8; 4]) -> Vec<u8> {
    unmask_copy(src, mask).0
}

fn unmask(payload: &mut [u8], mask: [u8; 4]) {
    #[cfg(target_arch = "aarch64")]
    {
        if payload.len() >= 32 {
            // SAFETY: NEON is mandatory on all aarch64 targets; pointer bounds are checked.
            unsafe { unmask_neon(payload, mask) };
            return;
        }
    }
    unmask_scalar(payload, mask);
}

#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn unmask_neon(payload: &mut [u8], mask: [u8; 4]) {
    use std::arch::aarch64::{veorq_u8, vld1q_u8, vst1q_u8};
    let mut m16 = [0u8; 16];
    m16[0..4].copy_from_slice(&mask);
    m16[4..8].copy_from_slice(&mask);
    m16[8..12].copy_from_slice(&mask);
    m16[12..16].copy_from_slice(&mask);
    // SAFETY: m16 is a valid 16-byte array on stack.
    let vmask = unsafe { vld1q_u8(m16.as_ptr()) };
    let mut ptr = payload.as_mut_ptr();
    let mut rem = payload.len();
    while rem >= 64 {
        // SAFETY: rem >= 64 guarantees 64 readable/writable bytes at ptr.
        unsafe {
            let a = veorq_u8(vld1q_u8(ptr), vmask);
            let b = veorq_u8(vld1q_u8(ptr.add(16)), vmask);
            let c = veorq_u8(vld1q_u8(ptr.add(32)), vmask);
            let d = veorq_u8(vld1q_u8(ptr.add(48)), vmask);
            vst1q_u8(ptr, a);
            vst1q_u8(ptr.add(16), b);
            vst1q_u8(ptr.add(32), c);
            vst1q_u8(ptr.add(48), d);
            ptr = ptr.add(64);
        }
        rem -= 64;
    }
    while rem >= 16 {
        // SAFETY: rem >= 16 guarantees 16 readable/writable bytes at ptr.
        unsafe {
            let a = veorq_u8(vld1q_u8(ptr), vmask);
            vst1q_u8(ptr, a);
            ptr = ptr.add(16);
        }
        rem -= 16;
    }
    if rem > 0 {
        let off = payload.len() - rem;
        // 16 is a multiple of 4, so mask phase is 0.
        unmask_scalar(&mut payload[off..], mask);
    }
}

#[inline]
fn unmask_scalar(payload: &mut [u8], mask: [u8; 4]) {
    let word = u32::from_ne_bytes(mask);
    let wide = u64::from(word) | (u64::from(word) << 32);
    // 32-byte unrolled chunks auto-vectorize to 2x 128-bit XORs without
    // per-call setup cost on short frames.
    let mut chunks = payload.chunks_exact_mut(32);
    for chunk in &mut chunks {
        for slot in chunk.chunks_exact_mut(8) {
            let v = u64::from_ne_bytes(slot.try_into().expect("8 bytes")) ^ wide;
            slot.copy_from_slice(&v.to_ne_bytes());
        }
    }
    let mut tail = chunks.into_remainder().chunks_exact_mut(8);
    for slot in &mut tail {
        let v = u64::from_ne_bytes(slot.try_into().expect("8 bytes")) ^ wide;
        slot.copy_from_slice(&v.to_ne_bytes());
    }
    // Chunks of 8 keep the 4-byte mask phase aligned for the tail.
    for (i, b) in tail.into_remainder().iter_mut().enumerate() {
        *b ^= mask[i & 3];
    }
}

/// Largest server frame header: 2 bytes + 8-byte extended length.
pub const MAX_HEADER: usize = 10;

/// A server frame whose payload is written in place after reserved header room,
/// so a serialized JSON message is never copied to prepend the header.
pub struct OutFrame {
    buf: Vec<u8>,
}

impl OutFrame {
    pub fn with_capacity(payload_capacity: usize) -> Self {
        let mut buf = Vec::with_capacity(MAX_HEADER + payload_capacity);
        buf.resize(MAX_HEADER, 0);
        Self { buf }
    }

    /// Returns a frame backed by a pooled allocation if one is available.
    pub fn take_pooled(payload_capacity: usize) -> Self {
        let need = MAX_HEADER + payload_capacity;
        if need <= FRAME_POOL_MAX_CAP {
            let recycled = FRAME_POOL.with(|pool| {
                let mut p = pool.try_borrow_mut().ok()?;
                if let Some(buf) = p.pop() {
                    return Some(buf);
                }
                // Refill a small batch from the cross-thread pool (helps multi-threaded
                // producer/consumer paths like `server.rs`).
                if let Ok(mut shared) = SHARED_FRAME_POOL.try_lock() {
                    let take = shared.len().min(SHARED_POOL_BATCH);
                    if take > 0 {
                        let split = shared.len() - take;
                        p.extend(shared.drain(split..));
                        return p.pop();
                    }
                }
                None
            });
            if let Some(buf) = recycled {
                let mut f = Self::with_buffer(buf);
                if f.buf.capacity() < need {
                    f.buf.reserve(need - f.buf.len());
                }
                return f;
            }
        }
        // A fresh pooled-size buffer is never smaller than the floor, so a
        // buffer first used for an empty reply serves any small reply later.
        Self::with_capacity(payload_capacity.max(FRAME_POOL_MIN_PAYLOAD))
    }

    /// A frame reusing `buf`'s allocation (its contents are discarded).
    pub fn with_buffer(mut buf: Vec<u8>) -> Self {
        buf.clear();
        buf.resize(MAX_HEADER, 0);
        Self { buf }
    }

    /// Gives the allocation back for [`OutFrame::with_buffer`].
    pub fn into_buffer(self) -> Vec<u8> {
        self.buf
    }

    /// The payload written so far.
    pub fn payload_bytes(&self) -> &[u8] {
        &self.buf[MAX_HEADER..]
    }

    /// Payload writer; everything appended becomes the frame payload.
    pub fn payload(&mut self) -> &mut Vec<u8> {
        &mut self.buf
    }

    pub fn payload_len(&self) -> usize {
        self.buf.len() - MAX_HEADER
    }

    /// Finishes a single unfragmented text frame and returns its wire bytes.
    pub fn finish_text(self) -> FrameBytes {
        self.finish(OP_TEXT)
    }

    fn finish(mut self, opcode: u8) -> FrameBytes {
        let len = self.payload_len();
        let mut header = [0u8; MAX_HEADER];
        let header_len = write_header(&mut header, opcode, len);
        let start = MAX_HEADER - header_len;
        self.buf[start..MAX_HEADER].copy_from_slice(&header[..header_len]);
        FrameBytes {
            buf: self.buf,
            start,
            #[cfg(feature = "perf-trace")]
            queued_at: crate::perf::now(),
        }
    }
}

const FRAME_POOL_LIMIT: usize = 32;
/// Buffers up to this size go back to the pool: most replies (DOM/AX trees,
/// by-value results) fit, and a reply that does no longer regrows from a few
/// hundred bytes every time.
const FRAME_POOL_MAX_CAP: usize = 64 * 1024;
const FRAME_POOL_MIN_PAYLOAD: usize = 512;
const SHARED_POOL_LIMIT: usize = 128;
const SHARED_POOL_BATCH: usize = 8;

static SHARED_FRAME_POOL: std::sync::Mutex<Vec<Vec<u8>>> = std::sync::Mutex::new(Vec::new());

thread_local! {
    static FRAME_POOL: std::cell::RefCell<Vec<Vec<u8>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Encoded frame bytes owned without copying.
pub struct FrameBytes {
    buf: Vec<u8>,
    start: usize,
    /// When the frame was finished, for the outbound queue stage.
    #[cfg(feature = "perf-trace")]
    pub queued_at: crate::perf::Stamp,
}

impl Drop for FrameBytes {
    fn drop(&mut self) {
        let cap = self.buf.capacity();
        if cap > 0 && cap <= FRAME_POOL_MAX_CAP {
            let buf = std::mem::take(&mut self.buf);
            let _ = FRAME_POOL.try_with(|pool| {
                if let Ok(mut p) = pool.try_borrow_mut() {
                    if p.len() < FRAME_POOL_LIMIT {
                        p.push(buf);
                    } else if let Ok(mut shared) = SHARED_FRAME_POOL.try_lock() {
                        // Spill a batch to the shared pool so cross-thread
                        // producers can reuse buffers dropped on the I/O thread.
                        if shared.len() < SHARED_POOL_LIMIT {
                            let spill = SHARED_POOL_BATCH.min(p.len()).min(SHARED_POOL_LIMIT - shared.len());
                            let split = p.len() - spill;
                            shared.extend(p.drain(split..));
                            p.push(buf);
                        }
                    }
                }
            });
        }
    }
}

impl AsRef<[u8]> for FrameBytes {
    fn as_ref(&self) -> &[u8] {
        &self.buf[self.start..]
    }
}

impl FrameBytes {
    /// Copies already-framed wire bytes into a pooled `FrameBytes`.
    pub(crate) fn from_wire_slice(wire: &[u8]) -> Self {
        let mut buf = if wire.len() <= FRAME_POOL_MAX_CAP {
            FRAME_POOL
                .with(|pool| pool.try_borrow_mut().ok().and_then(|mut p| p.pop()))
                .unwrap_or_else(|| Vec::with_capacity(wire.len()))
        } else {
            Vec::with_capacity(wire.len())
        };
        buf.clear();
        buf.extend_from_slice(wire);
        FrameBytes {
            buf,
            start: 0,
            #[cfg(feature = "perf-trace")]
            queued_at: crate::perf::now(),
        }
    }
}

fn write_header(out: &mut [u8; MAX_HEADER], opcode: u8, len: usize) -> usize {
    out[0] = 0x80 | opcode;
    if len < 126 {
        out[1] = len as u8;
        2
    } else if len <= usize::from(u16::MAX) {
        out[1] = 126;
        out[2..4].copy_from_slice(&(len as u16).to_be_bytes());
        4
    } else {
        out[1] = 127;
        out[2..10].copy_from_slice(&(len as u64).to_be_bytes());
        10
    }
}

/// Encodes a control frame (pong/close). Payloads over 125 bytes are truncated
/// as required for control frames.
pub fn control_frame(kind: Control<'_>) -> Vec<u8> {
    let (opcode, payload): (u8, Vec<u8>) = match kind {
        Control::Pong(data) => (OP_PONG, data[..data.len().min(125)].to_vec()),
        Control::Close(code, reason) => {
            let mut p = code.to_be_bytes().to_vec();
            let mut end = reason.len().min(123);
            while !reason.is_char_boundary(end) {
                end -= 1;
            }
            p.extend_from_slice(&reason.as_bytes()[..end]);
            (OP_CLOSE, p)
        }
    };
    let mut out = Vec::with_capacity(2 + payload.len());
    out.push(0x80 | opcode);
    out.push(payload.len() as u8);
    out.extend_from_slice(&payload);
    out
}

pub enum Control<'a> {
    Pong(&'a [u8]),
    Close(u16, &'a str),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mask = [0x37, 0xfa, 0x21, 0x3d];
        let mut out = vec![(if fin { 0x80 } else { 0 }) | opcode];
        if payload.len() < 126 {
            out.push(0x80 | payload.len() as u8);
        } else if payload.len() <= 0xFFFF {
            out.push(0x80 | 126);
            out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            out.push(0x80 | 127);
            out.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        out.extend_from_slice(&mask);
        out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        out
    }

    fn decoder() -> Decoder {
        Decoder::new(WsConfig { max_message_size: 1 << 20 })
    }

    #[test]
    fn decodes_masked_text_split_across_reads() {
        let frame = client_frame(true, OP_TEXT, b"Hello");
        let mut d = decoder();
        for byte in &frame[..frame.len() - 1] {
            d.feed(std::slice::from_ref(byte));
            assert_eq!(d.next_message(), Ok(None));
        }
        d.feed(&frame[frame.len() - 1..]);
        assert_eq!(d.next_message(), Ok(Some(Message::Text("Hello".into()))));
        assert_eq!(d.next_message(), Ok(None));
        assert_eq!(d.buffered(), 0);
    }

    #[test]
    fn decodes_ascii_and_utf8_text_across_chunk_boundaries() {
        for pad in [0, 1, 7, 8, 15, 16, 31, 32, 33, 63, 64, 100] {
            let ascii = "a".repeat(pad);
            let mut d = decoder();
            d.feed(&client_frame(true, OP_TEXT, ascii.as_bytes()));
            assert_eq!(d.next_message(), Ok(Some(Message::Text(ascii))), "ascii pad {pad}");

            let utf8 = format!("{}é😀", "b".repeat(pad));
            let mut d = decoder();
            d.feed(&client_frame(true, OP_TEXT, utf8.as_bytes()));
            assert_eq!(d.next_message(), Ok(Some(Message::Text(utf8))), "utf8 pad {pad}");

            let mut bad = vec![b'c'; pad];
            bad.push(0x80);
            let mut d = decoder();
            d.feed(&client_frame(true, OP_TEXT, &bad));
            assert_eq!(d.next_message(), Err(WsError::InvalidUtf8), "bad utf8 pad {pad}");
        }
    }

    #[test]
    fn decodes_extended_lengths_and_odd_unmask_tails() {
        for len in [0, 1, 7, 8, 9, 125, 126, 127, 65535, 65536, 70001] {
            let payload: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let mut d = decoder();
            d.feed(&client_frame(true, OP_BINARY, &payload));
            assert_eq!(d.next_message(), Ok(Some(Message::Binary(payload))), "len {len}");
        }
    }

    #[test]
    fn reassembles_fragments_with_interleaved_ping() {
        let mut d = decoder();
        d.feed(&client_frame(false, OP_TEXT, b"{\"id\":"));
        d.feed(&client_frame(true, OP_PING, b"p"));
        d.feed(&client_frame(true, OP_CONTINUATION, b"1}"));
        assert_eq!(d.next_message(), Ok(Some(Message::Ping(b"p".to_vec()))));
        assert!(d.in_progress(), "fragmented message still open after the ping");
        assert_eq!(d.next_message(), Ok(Some(Message::Text("{\"id\":1}".into()))));
        assert!(!d.in_progress());
    }

    #[test]
    fn rejects_unmasked_frames() {
        let mut d = decoder();
        d.feed(&[0x81, 0x01, b'a']);
        assert_eq!(d.next_message(), Err(WsError::Protocol("client frames must be masked")));
        assert!(d.next_message().is_err(), "decoder stays failed");
    }

    #[test]
    fn rejects_oversized_message_before_buffering_payload() {
        let mut d = Decoder::new(WsConfig { max_message_size: 10 });
        d.feed(&client_frame(true, OP_TEXT, &[b'a'; 11])[..8]);
        assert_eq!(d.next_message(), Err(WsError::MessageTooBig));
        assert_eq!(WsError::MessageTooBig.close_code(), 1009);
        assert_eq!(WsError::MessageTooBig.close_reason(), "message exceeds --cdp-max-message-size");

        let mut d = Decoder::new(WsConfig { max_message_size: 10 });
        d.feed(&client_frame(false, OP_TEXT, &[b'a'; 6]));
        d.feed(&client_frame(true, OP_CONTINUATION, &[b'a'; 5]));
        assert_eq!(d.next_message(), Err(WsError::MessageTooBig));
    }

    #[test]
    fn rejects_invalid_utf8_and_bad_sequences() {
        let mut d = decoder();
        d.feed(&client_frame(true, OP_TEXT, &[0xff, 0xfe]));
        assert_eq!(d.next_message(), Err(WsError::InvalidUtf8));

        let mut d = decoder();
        d.feed(&client_frame(true, OP_CONTINUATION, b"x"));
        assert!(matches!(d.next_message(), Err(WsError::Protocol(_))));

        let mut d = decoder();
        d.feed(&client_frame(false, OP_PING, b"x"));
        assert!(matches!(d.next_message(), Err(WsError::Protocol(_))));

        let mut d = decoder();
        d.feed(&client_frame(true, 0x3, b""));
        assert!(matches!(d.next_message(), Err(WsError::Protocol(_))));
    }

    #[test]
    fn rejects_non_minimal_lengths() {
        let mut d = decoder();
        d.feed(&[0x81, 0xFE, 0x00, 0x01, 0, 0, 0, 0, b'x']);
        assert!(matches!(d.next_message(), Err(WsError::Protocol(_))));
        let mut d = decoder();
        d.feed(&[0x81, 0xFF, 0, 0, 0, 0, 0, 0, 0x01, 0x00, 0, 0, 0, 0]);
        assert!(matches!(d.next_message(), Err(WsError::Protocol(_))));
        let mut d = decoder();
        d.feed(&[0x89, 0xFE, 0x00, 0x01, 0, 0, 0, 0, b'x']);
        assert!(d.next_message().is_err(), "control frames too");
    }

    #[test]
    fn parses_close_frames() {
        let mut d = decoder();
        let mut payload = 1000u16.to_be_bytes().to_vec();
        payload.extend_from_slice(b"bye");
        d.feed(&client_frame(true, OP_CLOSE, &payload));
        assert_eq!(d.next_message(), Ok(Some(Message::Close(Some((1000, "bye".into()))))));

        let mut d = decoder();
        d.feed(&client_frame(true, OP_CLOSE, &1005u16.to_be_bytes()));
        assert!(d.next_message().is_err(), "1005 must not appear on the wire");
    }

    #[test]
    fn out_frame_writes_minimal_header_in_place() {
        for len in [0usize, 125, 126, 65535, 65536] {
            let mut f = OutFrame::with_capacity(len);
            f.payload().resize(MAX_HEADER + len, b'x');
            let bytes = f.finish_text();
            let wire = bytes.as_ref();
            assert_eq!(wire[0], 0x81);
            let (decoded_len, header) = match wire[1] {
                126 => (u16::from_be_bytes([wire[2], wire[3]]) as usize, 4),
                127 => (u64::from_be_bytes(wire[2..10].try_into().unwrap()) as usize, 10),
                n => (n as usize, 2),
            };
            assert_eq!(decoded_len, len);
            assert_eq!(wire.len(), header + len);
        }
    }

    #[test]
    fn read_from_decodes_directly_without_staging_copy() {
        let mut wire = client_frame(true, OP_TEXT, b"first");
        wire.extend_from_slice(&client_frame(true, OP_TEXT, b"second"));
        let mut cursor = std::io::Cursor::new(wire);
        let mut d = decoder();
        let n = d.read_from(&mut cursor, 1024).unwrap();
        assert!(n > 0);
        assert_eq!(d.next_message(), Ok(Some(Message::Text("first".into()))));
        assert_eq!(d.next_message(), Ok(Some(Message::Text("second".into()))));
        assert_eq!(d.next_message(), Ok(None));
        assert_eq!(d.buffered(), 0);
    }

    #[test]
    fn control_frames_respect_limits() {
        let long = "é".repeat(100);
        let close = control_frame(Control::Close(1000, &long));
        assert!(close.len() - 2 <= 125);
        assert!(std::str::from_utf8(&close[4..]).is_ok(), "truncated on a char boundary");
        let pong = control_frame(Control::Pong(&[1; 200]));
        assert_eq!(pong[1], 125);
    }
}
