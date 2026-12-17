//! CDP message envelope: parsing commands and serializing responses/events.
//!
//! `params` stay as borrowed raw JSON until a domain handler deserializes them
//! into its own typed struct, so routing never builds an intermediate value tree.

use std::borrow::Cow;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::ws::OutFrame;

/// JSON-RPC style error codes used by Chrome's DevTools protocol.
pub mod code {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const SERVER_ERROR: i64 = -32000;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdpError {
    pub code: i64,
    pub message: String,
    /// JSON-RPC `error.data`: structured details (a failed screenshot match
    /// carries its images).
    pub data: Option<serde_json::Value>,
}

impl CdpError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), data: None }
    }

    pub fn with_data(mut self, data: Option<serde_json::Value>) -> Self {
        self.data = data;
        self
    }

    pub fn server(message: impl Into<String>) -> Self {
        Self::new(code::SERVER_ERROR, message)
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(code::INVALID_PARAMS, message)
    }

    pub fn method_not_found(method: &str) -> Self {
        Self::new(code::METHOD_NOT_FOUND, format!("'{method}' wasn't found"))
    }

    /// Explicit refusal for protocol surface the rewrite does not implement yet.
    pub fn unsupported(method: &str) -> Self {
        Self::new(code::SERVER_ERROR, format!("{method} is not supported by pyro"))
    }
}

pub type CdpResult<T> = Result<T, CdpError>;

/// Borrowed raw JSON slice for command parameters.
#[derive(Debug, Clone, Copy)]
pub struct RawParams<'a>(&'a str);

impl<'a> RawParams<'a> {
    pub fn get(&self) -> &'a str {
        self.0
    }
}

/// A parsed command. Borrows from the message text.
#[derive(Debug)]
pub struct Command<'a> {
    pub id: u64,
    pub method: Cow<'a, str>,
    params: Option<&'a str>,
    pub session_id: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct SerdeCommand<'a> {
    id: u64,
    #[serde(borrow)]
    method: Cow<'a, str>,
    #[serde(borrow, default)]
    params: Option<&'a RawValue>,
    #[serde(rename = "sessionId", borrow, default)]
    session_id: Option<Cow<'a, str>>,
}

impl<'a> Command<'a> {
    /// Splits `Domain.method`.
    pub fn domain_and_action(&self) -> Option<(&str, &str)> {
        self.method.split_once('.')
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Deserializes params into `T`; absent params deserialize from `{}`.
    pub fn params<T: DeserializeOwned>(&self) -> CdpResult<T> {
        let _t = crate::perf::span("cdp.params");
        let raw = self.params.unwrap_or("{}");
        serde_json::from_str(raw).map_err(|e| CdpError::invalid_params(format!("Invalid parameters: {e}")))
    }

    /// `params` for a type that borrows from the message text (`Cow<str>`
    /// fields with `#[serde(borrow)]` avoid copying large strings such as a
    /// `functionDeclaration`).
    pub fn params_borrowed<T: Deserialize<'a>>(&self) -> CdpResult<T> {
        let _t = crate::perf::span("cdp.params");
        let raw = self.params.unwrap_or("{}");
        serde_json::from_str(raw).map_err(|e| CdpError::invalid_params(format!("Invalid parameters: {e}")))
    }

    pub fn raw_params(&self) -> Option<RawParams<'a>> {
        self.params.map(RawParams)
    }
}

/// Why an incoming text frame could not be parsed into a command. When the id
/// was recoverable an error response must still be sent for it.
#[derive(Debug)]
pub struct ParseFailure {
    pub id: Option<u64>,
    pub session_id: Option<String>,
    pub error: CdpError,
}

#[inline]
pub fn skip_json_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

#[inline]
fn parse_hex4(hex: &[u8]) -> Option<u16> {
    let mut v = 0u16;
    for &c in hex {
        let d = match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => return None,
        };
        v = (v << 4) | u16::from(d);
    }
    Some(v)
}

/// Scans a JSON string literal starting at the opening `"` (`b[start] == b'"'`),
/// validating RFC 8259 syntax (no unescaped control chars `< 0x20`, valid escapes
/// including UTF-16 surrogate pairs). Returns the byte index immediately after
/// the closing `"`, or `None` on invalid syntax.
pub fn skip_json_string(b: &[u8], start: usize) -> Option<usize> {
    if b.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = start + 1;
    loop {
        i = scan_plain_json_bytes(b, i);
        loop {
            let byte = *b.get(i)?;
            if byte == b'"' {
                return Some(i + 1);
            } else if byte == b'\\' {
                i += 1;
                let esc = *b.get(i)?;
                match esc {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => i += 1,
                    b'u' => {
                        let code = parse_hex4(b.get(i + 1..i + 5)?)?;
                        i += 5;
                        if (0xD800..=0xDBFF).contains(&code) {
                            // High surrogate must be followed by `\u` + low surrogate.
                            if b.get(i) != Some(&b'\\') || b.get(i + 1) != Some(&b'u') {
                                return None;
                            }
                            let low = parse_hex4(b.get(i + 2..i + 6)?)?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return None;
                            }
                            i += 6;
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            // Unpaired low surrogate is invalid JSON.
                            return None;
                        }
                    }
                    _ => return None,
                }
                break; // resume SIMD/SWAR loop after escape
            } else if byte < 0x20 {
                return None;
            } else {
                i += 1;
            }
        }
    }
}

/// Advances `i` past all bytes that are plain JSON string characters
/// (`b >= 0x20 && b != b'"' && b != b'\\'`), using NEON on aarch64 and SWAR
/// elsewhere.
#[inline]
fn scan_plain_json_bytes(b: &[u8], mut i: usize) -> usize {
    #[cfg(target_arch = "aarch64")]
    {
        if b.len() - i >= 16 {
            // SAFETY: NEON is mandatory on aarch64 and bounds are checked in loop.
            i = unsafe { scan_plain_json_neon(b, i) };
        }
    }
    while i + 8 <= b.len() {
        let w = u64::from_ne_bytes(b[i..i + 8].try_into().expect("8 bytes"));
        let ctrl = w.wrapping_sub(0x2020_2020_2020_2020) & !w & 0x8080_8080_8080_8080;
        let q = w ^ 0x2222_2222_2222_2222;
        let quote = q.wrapping_sub(0x0101_0101_0101_0101) & !q & 0x8080_8080_8080_8080;
        let s = w ^ 0x5c5c_5c5c_5c5c_5c5c;
        let slash = s.wrapping_sub(0x0101_0101_0101_0101) & !s & 0x8080_8080_8080_8080;
        if (ctrl | quote | slash) == 0 {
            i += 8;
        } else {
            break;
        }
    }
    i
}

#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn scan_plain_json_neon(b: &[u8], mut i: usize) -> usize {
    use std::arch::aarch64::{vceqq_u8, vcltq_u8, vdupq_n_u8, vld1q_u8, vmaxvq_u8, vorrq_u8};
    // SAFETY: pure NEON register intrinsics; pointer accesses are bounded by `len`.
    unsafe {
        let v_ctrl = vdupq_n_u8(0x20);
        let v_quote = vdupq_n_u8(b'"');
        let v_slash = vdupq_n_u8(b'\\');
        let ptr = b.as_ptr();
        let len = b.len();
        while i + 32 <= len {
            let a = vld1q_u8(ptr.add(i));
            let c = vld1q_u8(ptr.add(i + 16));
            let bad_a = vorrq_u8(vorrq_u8(vcltq_u8(a, v_ctrl), vceqq_u8(a, v_quote)), vceqq_u8(a, v_slash));
            let bad_c = vorrq_u8(vorrq_u8(vcltq_u8(c, v_ctrl), vceqq_u8(c, v_quote)), vceqq_u8(c, v_slash));
            if vmaxvq_u8(vorrq_u8(bad_a, bad_c)) == 0 {
                i += 32;
            } else {
                break;
            }
        }
        while i + 16 <= len {
            let a = vld1q_u8(ptr.add(i));
            let bad_a = vorrq_u8(vorrq_u8(vcltq_u8(a, v_ctrl), vceqq_u8(a, v_quote)), vceqq_u8(a, v_slash));
            if vmaxvq_u8(bad_a) == 0 {
                i += 16;
            } else {
                break;
            }
        }
    }
    i
}

fn skip_json_number(b: &[u8], mut i: usize) -> Option<usize> {
    if b.get(i) == Some(&b'-') {
        i += 1;
    }
    match *b.get(i)? {
        b'0' => i += 1,
        b'1'..=b'9' => {
            i += 1;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
        }
        _ => return None,
    }
    if b.get(i) == Some(&b'.') {
        i += 1;
        if !b.get(i).is_some_and(u8::is_ascii_digit) {
            return None;
        }
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        if !b.get(i).is_some_and(u8::is_ascii_digit) {
            return None;
        }
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    Some(i)
}

pub fn skip_json_value(b: &[u8], start: usize, depth: usize) -> Option<usize> {
    if depth > 64 {
        return None;
    }
    let i = skip_json_ws(b, start);
    match *b.get(i)? {
        b'"' => skip_json_string(b, i),
        b'{' => {
            let mut j = skip_json_ws(b, i + 1);
            if b.get(j) == Some(&b'}') {
                return Some(j + 1);
            }
            loop {
                j = skip_json_string(b, j)?;
                j = skip_json_ws(b, j);
                if b.get(j) != Some(&b':') {
                    return None;
                }
                j = skip_json_value(b, j + 1, depth + 1)?;
                j = skip_json_ws(b, j);
                match b.get(j) {
                    Some(&b',') => j = skip_json_ws(b, j + 1),
                    Some(&b'}') => return Some(j + 1),
                    _ => return None,
                }
            }
        }
        b'[' => {
            let mut j = skip_json_ws(b, i + 1);
            if b.get(j) == Some(&b']') {
                return Some(j + 1);
            }
            loop {
                j = skip_json_value(b, j, depth + 1)?;
                j = skip_json_ws(b, j);
                match b.get(j) {
                    Some(&b',') => j = skip_json_ws(b, j + 1),
                    Some(&b']') => return Some(j + 1),
                    _ => return None,
                }
            }
        }
        b't' => b[i..].starts_with(b"true").then_some(i + 4),
        b'f' => b[i..].starts_with(b"false").then_some(i + 5),
        b'n' => b[i..].starts_with(b"null").then_some(i + 4),
        b'-' | b'0'..=b'9' => skip_json_number(b, i),
        _ => None,
    }
}

/// Scans an unescaped JSON string starting at `b[start] == b'"'`, returning
/// `(inner_slice, end_index_after_quote)`. Returns `None` if it contains `\` or
/// unescaped control bytes `< 0x20`.
pub fn scan_plain_str(text: &str, start: usize) -> Option<(&str, usize)> {
    let b = text.as_bytes();
    if b.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = scan_plain_json_bytes(b, start + 1);
    while i < b.len() {
        let byte = b[i];
        if byte == b'"' {
            return Some((&text[start + 1..i], i + 1));
        }
        if byte == b'\\' || byte < 0x20 {
            return None;
        }
        i += 1;
    }
    None
}

pub fn parse_u64_digits(b: &[u8], start: usize) -> Option<(u64, usize)> {
    let first = *b.get(start)?;
    if first == b'0' {
        if b.get(start + 1).is_some_and(u8::is_ascii_digit) {
            return None;
        }
        return Some((0, start + 1));
    }
    if !matches!(first, b'1'..=b'9') {
        return None;
    }
    let mut val = u64::from(first - b'0');
    let mut i = start + 1;
    while i < b.len() && b[i].is_ascii_digit() {
        val = val.checked_mul(10)?.checked_add(u64::from(b[i] - b'0'))?;
        i += 1;
    }
    // Reject float syntax like 1.0 or 1e2 so serde_json handles it.
    if matches!(b.get(i), Some(b'.' | b'e' | b'E')) {
        return None;
    }
    Some((val, i))
}

pub fn parse_i64_digits(b: &[u8], start: usize) -> Option<(i64, usize)> {
    let (neg, dstart) = if b.get(start) == Some(&b'-') { (true, start + 1) } else { (false, start) };
    let (abs, end) = parse_u64_digits(b, dstart)?;
    let val = if neg {
        if abs == (i64::MAX as u64) + 1 {
            i64::MIN
        } else {
            -i64::try_from(abs).ok()?
        }
    } else {
        i64::try_from(abs).ok()?
    };
    Some((val, end))
}

#[inline]
pub fn parse_json_bool(b: &[u8], pos: usize) -> Option<(bool, usize)> {
    if b[pos..].starts_with(b"true") {
        Some((true, pos + 4))
    } else if b[pos..].starts_with(b"false") {
        Some((false, pos + 5))
    } else {
        None
    }
}

/// Fast parser for single-field JSON objects of the form `{"<expected_key>":"<plain_value>"}`.
/// Returns `None` on escapes, extra fields, or unexpected syntax so callers fall back to `serde_json`.
pub fn parse_single_string_param<'a>(raw: &'a str, expected_key: &str) -> Option<&'a str> {
    let b = raw.as_bytes();
    let mut i = skip_json_ws(b, 0);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    i = skip_json_ws(b, i + 1);
    let (key, next) = scan_plain_str(raw, i)?;
    if key != expected_key {
        return None;
    }
    i = skip_json_ws(b, next);
    if b.get(i) != Some(&b':') {
        return None;
    }
    i = skip_json_ws(b, i + 1);
    let (val, next) = scan_plain_str(raw, i)?;
    i = skip_json_ws(b, next);
    if b.get(i) != Some(&b'}') {
        return None;
    }
    i = skip_json_ws(b, i + 1);
    if i != b.len() {
        return None;
    }
    Some(val)
}

/// True when `s` can be written verbatim inside JSON quotes without escaping.
#[inline]
pub fn is_plain_json_str(s: &str) -> bool {
    let b = s.as_bytes();
    let i = scan_plain_json_bytes(b, 0);
    b[i..].iter().all(|&c| c >= 0x20 && c != b'"' && c != b'\\')
}

/// Appends the JSON-escaped contents of `s` (without surrounding quotes) to `buf`,
/// copying plain spans in bulk using SIMD/SWAR scanning.
pub fn write_json_str_contents(buf: &mut Vec<u8>, s: &str) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let b = s.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < b.len() {
        i = scan_plain_json_bytes(b, i);
        while i < b.len() {
            let c = b[i];
            if c >= 0x20 && c != b'"' && c != b'\\' {
                i += 1;
                continue;
            }
            if i > start {
                buf.extend_from_slice(&b[start..i]);
            }
            match c {
                b'"' => buf.extend_from_slice(br#"\""#),
                b'\\' => buf.extend_from_slice(br#"\\"#),
                b'\x08' => buf.extend_from_slice(br#"\b"#),
                b'\x0c' => buf.extend_from_slice(br#"\f"#),
                b'\n' => buf.extend_from_slice(br#"\n"#),
                b'\r' => buf.extend_from_slice(br#"\r"#),
                b'\t' => buf.extend_from_slice(br#"\t"#),
                other => {
                    buf.extend_from_slice(&[b'\\', b'u', b'0', b'0', HEX[(other >> 4) as usize], HEX[(other & 0xF) as usize]]);
                }
            }
            i += 1;
            start = i;
            break;
        }
    }
    if start < b.len() {
        buf.extend_from_slice(&b[start..]);
    }
}

/// Appends decimal ASCII representation of `v` to `buf` without `core::fmt`.
#[inline]
pub fn write_u64(buf: &mut Vec<u8>, mut v: u64) {
    let mut tmp = [0u8; 20];
    let mut pos = tmp.len();
    loop {
        pos -= 1;
        tmp[pos] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    buf.extend_from_slice(&tmp[pos..]);
}

/// Appends decimal ASCII representation of `v` to `buf` without `core::fmt`.
#[inline]
pub fn write_i64(buf: &mut Vec<u8>, v: i64) {
    if v < 0 {
        buf.push(b'-');
    }
    write_u64(buf, v.unsigned_abs());
}

fn fast_parse_command(text: &str) -> Option<Command<'_>> {
    let b = text.as_bytes();
    let mut i = skip_json_ws(b, 0);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    i = skip_json_ws(b, i + 1);
    if b.get(i) == Some(&b'}') {
        return None; // missing id/method
    }
    let mut id: Option<u64> = None;
    let mut method: Option<&str> = None;
    let mut params: Option<&str> = None;
    let mut saw_params = false;
    let mut session_id: Option<&str> = None;
    let mut saw_session = false;
    loop {
        let (key, next) = scan_plain_str(text, i)?;
        i = skip_json_ws(b, next);
        if b.get(i) != Some(&b':') {
            return None;
        }
        i = skip_json_ws(b, i + 1);
        match key {
            "id" => {
                if id.is_some() {
                    return None;
                }
                let (v, end) = parse_u64_digits(b, i)?;
                id = Some(v);
                i = end;
            }
            "method" => {
                if method.is_some() {
                    return None;
                }
                let (v, end) = scan_plain_str(text, i)?;
                method = Some(v);
                i = end;
            }
            "params" => {
                if saw_params {
                    return None;
                }
                saw_params = true;
                if b[i..].starts_with(b"null") {
                    i += 4;
                } else {
                    let end = skip_json_value(b, i, 0)?;
                    params = Some(&text[i..end]);
                    i = end;
                }
            }
            "sessionId" => {
                if saw_session {
                    return None;
                }
                saw_session = true;
                if b[i..].starts_with(b"null") {
                    i += 4;
                } else {
                    let (v, end) = scan_plain_str(text, i)?;
                    session_id = Some(v);
                    i = end;
                }
            }
            _ => {
                i = skip_json_value(b, i, 0)?;
            }
        }
        i = skip_json_ws(b, i);
        match b.get(i) {
            Some(&b',') => i = skip_json_ws(b, i + 1),
            Some(&b'}') => {
                i = skip_json_ws(b, i + 1);
                break;
            }
            _ => return None,
        }
    }
    if i != b.len() {
        return None;
    }
    Some(Command {
        id: id?,
        method: Cow::Borrowed(method?),
        params,
        session_id: session_id.map(Cow::Borrowed),
    })
}

/// Serializes `{"id":..,"result":{"data":"<base64>","pyro":..},"sessionId":..}`
/// straight into a frame without an intermediate base64 `String` allocation.
pub fn binary_result_frame(id: u64, data: &[u8], pyro: &serde_json::Value, session_id: Option<&str>) -> OutFrame {
    use std::io::Write;
    let _t = crate::perf::span("json.serialize");
    let b64_len = data.len().div_ceil(3) * 4;
    let mut frame = OutFrame::with_capacity(b64_len + 512);
    {
        let payload = frame.payload();
        write!(payload, "{{\"id\":{id},\"result\":{{\"data\":\"").expect("write to Vec");
        crate::network_protocol::base64_encode_into(data, payload);
        payload.extend_from_slice(b"\",\"pyro\":");
        serde_json::to_writer(&mut *payload, pyro).expect("CDP pyro metadata serializes");
        payload.push(b'}');
        if let Some(sid) = session_id {
            payload.extend_from_slice(b",\"sessionId\":");
            serde_json::to_writer(&mut *payload, sid).expect("CDP sessionId serializes");
        }
        payload.push(b'}');
    }
    frame
}

pub fn parse_command(text: &str) -> Result<Command<'_>, ParseFailure> {
    if let Some(cmd) = fast_parse_command(text) {
        return Ok(cmd);
    }
    serde_json::from_str::<SerdeCommand<'_>>(text)
        .map(|c| Command {
            id: c.id,
            method: c.method,
            params: c.params.map(RawValue::get),
            session_id: c.session_id,
        })
        .map_err(|e| {
            // Recover id/sessionId so a client waiting on that id is answered.
            #[derive(Deserialize)]
            struct Loose<'a> {
                id: Option<u64>,
                #[serde(rename = "sessionId", borrow)]
                session_id: Option<Cow<'a, str>>,
            }
            let loose = serde_json::from_str::<Loose<'_>>(text).ok();
            let code = if loose.is_some() { code::INVALID_REQUEST } else { code::PARSE_ERROR };
            ParseFailure {
                id: loose.as_ref().and_then(|l| l.id),
                session_id: loose.and_then(|l| l.session_id.map(Cow::into_owned)),
                error: CdpError::new(code, format!("Message must be a valid command: {e}")),
            }
        })
}

/// Serializes `{"id":..,"result":{},"sessionId":..}` straight into a pooled
/// frame without `serde_json` overhead when `session_id` needs no escaping.
pub fn empty_result_frame(id: u64, session_id: Option<&str>) -> OutFrame {
    if let Some(sid) = session_id {
        if !is_plain_json_str(sid) {
            return result_frame(id, &Empty {}, session_id);
        }
    }
    let _t = crate::perf::span("json.serialize");
    let mut frame = OutFrame::take_pooled(96);
    let buf = frame.payload();
    buf.extend_from_slice(br#"{"id":"#);
    write_u64(buf, id);
    buf.extend_from_slice(br#","result":{}"#);
    if let Some(sid) = session_id {
        buf.extend_from_slice(br#","sessionId":""#);
        buf.extend_from_slice(sid.as_bytes());
        buf.push(b'"');
    }
    buf.push(b'}');
    frame
}

/// Serializes `{"id":..,"result":..,"sessionId":..}` straight into a frame.
pub fn result_frame<T: Serialize + ?Sized>(id: u64, result: &T, session_id: Option<&str>) -> OutFrame {
    #[derive(Serialize)]
    struct Out<'a, T: ?Sized> {
        id: u64,
        result: &'a T,
        #[serde(rename = "sessionId", skip_serializing_if = "Option::is_none")]
        session_id: Option<&'a str>,
    }
    to_frame(&Out { id, result, session_id })
}

pub fn error_frame(id: Option<u64>, error: &CdpError, session_id: Option<&str>) -> OutFrame {
    #[derive(Serialize)]
    struct ErrorBody<'a> {
        code: i64,
        message: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<&'a serde_json::Value>,
    }
    #[derive(Serialize)]
    struct Out<'a> {
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        error: ErrorBody<'a>,
        #[serde(rename = "sessionId", skip_serializing_if = "Option::is_none")]
        session_id: Option<&'a str>,
    }
    to_frame(&Out {
        id,
        error: ErrorBody { code: error.code, message: &error.message, data: error.data.as_ref() },
        session_id,
    })
}

pub fn event_frame<T: Serialize + ?Sized>(method: &str, params: &T, session_id: Option<&str>) -> OutFrame {
    #[derive(Serialize)]
    struct Out<'a, T: ?Sized> {
        method: &'a str,
        params: &'a T,
        #[serde(rename = "sessionId", skip_serializing_if = "Option::is_none")]
        session_id: Option<&'a str>,
    }
    to_frame(&Out { method, params, session_id })
}

fn to_frame<T: Serialize>(value: &T) -> OutFrame {
    let _t = crate::perf::span("json.serialize");
    let mut frame = OutFrame::take_pooled(256);
    serde_json::to_writer(frame.payload(), value).expect("CDP message serializes");
    frame
}

/// Empty `{}` result for commands that return nothing.
#[derive(Serialize)]
pub struct Empty {}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(frame: OutFrame) -> String {
        let bytes = frame.finish_text();
        let wire = bytes.as_ref();
        let header = match wire[1] {
            126 => 4,
            127 => 10,
            _ => 2,
        };
        String::from_utf8(wire[header..].to_vec()).unwrap()
    }

    #[test]
    fn parses_command_with_raw_params() {
        let cmd = parse_command(r#"{"id":7,"method":"Page.navigate","params":{"url":"http://x/"},"sessionId":"S1"}"#)
            .unwrap();
        assert_eq!(cmd.id, 7);
        assert_eq!(cmd.domain_and_action(), Some(("Page", "navigate")));
        assert_eq!(cmd.session_id(), Some("S1"));
        #[derive(Deserialize)]
        struct P {
            url: String,
        }
        assert_eq!(cmd.params::<P>().unwrap().url, "http://x/");
    }

    /// Params parse doubles correctly rounded: serde_json's `float_roundtrip`
    /// (workspace manifest). Without it this one reads as 0.9591810769706008.
    #[test]
    fn params_parse_doubles_exactly() {
        #[derive(Deserialize)]
        struct P {
            x: f64,
        }
        let cmd = parse_command(r#"{"id":1,"method":"X.y","params":{"x":0.9591810769706007}}"#).unwrap();
        assert_eq!(cmd.params::<P>().unwrap().x, 0.9591810769706007);
    }

    #[test]
    fn missing_params_deserialize_from_empty_object() {
        #[derive(Deserialize)]
        struct P {
            #[serde(default)]
            enabled: bool,
        }
        let cmd = parse_command(r#"{"id":1,"method":"Page.enable"}"#).unwrap();
        assert!(!cmd.params::<P>().unwrap().enabled);
    }

    #[test]
    fn bad_params_are_invalid_params() {
        #[derive(Debug, Deserialize)]
        #[allow(dead_code)]
        struct P {
            url: String,
        }
        let cmd = parse_command(r#"{"id":1,"method":"Page.navigate","params":{"url":3}}"#).unwrap();
        assert_eq!(cmd.params::<P>().unwrap_err().code, code::INVALID_PARAMS);
    }

    #[test]
    fn parse_failures_recover_id_when_possible() {
        let f = parse_command(r#"{"id":3,"sessionId":"S"}"#).unwrap_err();
        assert_eq!((f.id, f.session_id.as_deref(), f.error.code), (Some(3), Some("S"), code::INVALID_REQUEST));
        let f = parse_command("not json").unwrap_err();
        assert_eq!((f.id, f.error.code), (None, code::PARSE_ERROR));
    }

    #[test]
    fn fast_parser_matches_serde_on_edge_cases() {
        // Escaped function declaration with newlines, quotes, unicode.
        let big = format!(
            r#"{{"id":42,"method":"Runtime.callFunctionOn","params":{{"functionDeclaration":"function(a){{\n  const s = \"hi\\t\\u0041\";\n  return a + 1;\n}}","arguments":[{{"value":1.5e-2}},{{"value":null}},{{"value":true}},{{"value":false}}]}},"sessionId":"S9"}}"#
        );
        let cmd = parse_command(&big).unwrap();
        assert_eq!(cmd.id, 42);
        assert_eq!(cmd.method, "Runtime.callFunctionOn");
        assert_eq!(cmd.session_id(), Some("S9"));
        assert!(cmd.raw_params().unwrap().get().starts_with('{'));

        // Null params / sessionId
        let cmd = parse_command(r#"{"id":0,"method":"Page.enable","params":null,"sessionId":null}"#).unwrap();
        assert_eq!(cmd.id, 0);
        assert!(cmd.raw_params().is_none());
        assert!(cmd.session_id().is_none());

        // Malformed JSON inside params must still fail with PARSE_ERROR
        let err = parse_command(r#"{"id":9,"method":"X.y","params":{bad}}"#).unwrap_err();
        assert_eq!(err.error.code, code::PARSE_ERROR);

        // Unescaped control char inside string must fail with PARSE_ERROR
        let err = parse_command("{\"id\":9,\"method\":\"X.y\",\"params\":{\"a\":\"x\ny\"}}").unwrap_err();
        assert_eq!(err.error.code, code::PARSE_ERROR);

        // Trailing garbage must fail with PARSE_ERROR
        let err = parse_command(r#"{"id":9,"method":"X.y"} trailing"#).unwrap_err();
        assert_eq!(err.error.code, code::PARSE_ERROR);

        // Surrogate pair in params succeeds directly in fast_parse_command
        let cmd = fast_parse_command(r#"{"id":5,"method":"X.y","params":{"s":"\uD83D\uDE00"}}"#).unwrap();
        assert_eq!(cmd.id, 5);
        // Unpaired high or low surrogate falls back to serde_json (returns None from fast path)
        assert!(fast_parse_command(r#"{"id":5,"method":"X.y","params":{"s":"\uD83D"}}"#).is_none());
        assert!(fast_parse_command(r#"{"id":5,"method":"X.y","params":{"s":"\uDE00"}}"#).is_none());

        // write_json_str_contents matches serde_json string escaping
        let tricky = "plain ".repeat(10) + "\"quoted\"\\\n\t\r\x08\x0c\x01\x1f tail";
        let mut buf = Vec::new();
        buf.push(b'"');
        write_json_str_contents(&mut buf, &tricky);
        buf.push(b'"');
        assert_eq!(String::from_utf8(buf).unwrap(), serde_json::to_string(&tricky).unwrap());
    }

    #[test]
    fn serializes_envelopes() {
        assert_eq!(text(result_frame(1, &Empty {}, None)), r#"{"id":1,"result":{}}"#);
        assert_eq!(text(empty_result_frame(1, None)), r#"{"id":1,"result":{}}"#);
        assert_eq!(text(empty_result_frame(42, Some("S1"))), r#"{"id":42,"result":{},"sessionId":"S1"}"#);
        assert_eq!(parse_single_string_param(r#"{"objectId":"1.2"}"#, "objectId"), Some("1.2"));
        assert_eq!(parse_single_string_param(r#"{"objectId":"1.2","extra":1}"#, "objectId"), None);
        assert_eq!(
            text(error_frame(Some(2), &CdpError::method_not_found("X.y"), Some("S"))),
            r#"{"id":2,"error":{"code":-32601,"message":"'X.y' wasn't found"},"sessionId":"S"}"#
        );
        assert_eq!(
            text(event_frame("Page.loadEventFired", &serde_json::json!({"timestamp":1.5}), Some("S"))),
            r#"{"method":"Page.loadEventFired","params":{"timestamp":1.5},"sessionId":"S"}"#
        );
        let pyro = serde_json::json!({"ok": true});
        let raw = b"hello world\x00\xff";
        let expected = text(result_frame(
            7,
            &serde_json::json!({"data": crate::network_protocol::base64_encode(raw), "pyro": pyro}),
            Some("S1"),
        ));
        assert_eq!(text(binary_result_frame(7, raw, &pyro, Some("S1"))), expected);
        let expected_no_sid = text(result_frame(
            8,
            &serde_json::json!({"data": crate::network_protocol::base64_encode(raw), "pyro": pyro}),
            None,
        ));
        assert_eq!(text(binary_result_frame(8, raw, &pyro, None)), expected_no_sid);
    }
}
