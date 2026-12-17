//! WebSocket client connections (RFC 6455) on a context's I/O thread.
//!
//! A connection is one task on the I/O thread's `LocalSet`: it opens the
//! transport through the context's connector stack (TCP, the context proxy as
//! a CONNECT tunnel, rustls for `wss:`), sends the opening handshake with the
//! context's cookies, user agent and extra headers over hyper's HTTP/1.1
//! upgrade (or an HTTP/2 extended CONNECT, below), then reads frames and
//! writes the owner's messages until the closing handshake ends. The owner (a page or a worker) only sees
//! [`WsEvent`]s through its sink, which posts them to its event loop, and
//! talks back through a [`WebSocketHandle`]; nothing polls.
//!
//! permessage-deflate (RFC 7692) is offered as Chrome offers it and runs in
//! [`crate::ws_deflate`] when the server accepts it. Not implemented: other
//! extensions, and WebSockets over HTTP/3 or cleartext HTTP/2. Redirects fail
//! the connection, as in browsers.
//!
//! WebSockets over HTTP/2 (RFC 8441): when the context's pool already holds an
//! HTTP/2 connection to a `wss:` origin whose server sent
//! `SETTINGS_ENABLE_CONNECT_PROTOCOL = 1` ([`crate::h2_probe`]), the handshake
//! is an extended CONNECT stream on that connection (`:protocol websocket`,
//! answered with 200) and the frames run on the stream. Without such a
//! connection the WebSocket makes its own, offering `h2` and `http/1.1` by
//! ALPN: when the server negotiates `h2` and its first SETTINGS frame allows
//! the extended CONNECT, the handshake is a stream of that connection;
//! otherwise (HTTP/1.1 negotiated, no setting, or a stream that cannot be
//! opened) it is HTTP/1.1 (a connection that offers only `http/1.1`).
//! Framing, deflate, close handling, cookies and events are the same on both.

use std::time::Duration;

use bytes::{Buf, Bytes, BytesMut};
use http::{header, HeaderMap, HeaderValue, Method};
use http_body_util::{Empty, Full};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use url::Url;

use super::{wall_time, Cmd, Io, NetClient, NetEvent};
use crate::cookies::{site_context, SiteContext};
use crate::proxy::{ProxyConnector, ProxyError};
use crate::request::{RequestDefaults, RequestId};
use crate::ws_deflate::{self, Deflate, InflateError};

/// How long the client waits for the server's Close frame after sending its
/// own (Chromium's closing handshake timeout).
const CLOSING_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the client waits for the server to close the TCP connection once
/// both Close frames were exchanged (Chromium's underlying connection close
/// timeout).
const CONNECTION_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// What [`NetClient::websocket`] opens.
#[derive(Clone, Debug)]
pub struct WebSocketRequest {
    /// A `ws:` or `wss:` URL without a fragment. User info, if any, becomes
    /// Basic credentials and is not sent in the URL.
    pub url: Url,
    /// Requested subprotocols, already validated by the caller.
    pub protocols: Vec<String>,
    /// Serialized origin of the client (`Origin`, cookie site checks).
    pub origin: String,
    /// Top-level schemeful site of the initiating environment.
    pub top_level_site: Option<String>,
    pub cross_site_ancestor: bool,
    /// Frame of the creating document, for CDP routing.
    pub frame_id: Option<String>,
    /// CSP guard checked for the initial URL and any redirect targets encountered in the handshake.
    pub csp: Option<std::sync::Arc<crate::csp::RequestCsp>>,
    /// The owner's user agent, language and extra headers.
    pub defaults: RequestDefaults,
}

/// A connection's events, in order. `Closed` is always the last one, and
/// every connection gets exactly one unless its handle was dropped first.
#[derive(Debug)]
pub enum WsEvent {
    /// The opening handshake succeeded. `headers` are the handshake
    /// response's (the owner stores their cookies when it handles the event).
    Open {
        protocol: String,
        extensions: String,
        headers: HeaderMap,
    },
    Text(String),
    Binary(Bytes),
    /// Payload bytes of data messages written to the transport since the
    /// last such event (`bufferedAmount` decreases by them).
    Sent(usize),
    /// The connection is closed. `failed`: the client failed it (handshake or
    /// protocol error), which fires `error` before `close`.
    Closed {
        clean: bool,
        code: u16,
        reason: String,
        failed: bool,
    },
}

/// Consumer of one connection's events; wrap it to post to the owner's loop.
pub type WsSink = Box<dyn FnMut(WsEvent) + Send>;

enum WsCommand {
    Pull,
    Text(String),
    Binary(Bytes),
    Close(Option<u16>, String),
}

/// The owner's end of a connection. Dropping it aborts the connection at
/// once, without further events.
#[derive(Debug)]
pub struct WebSocketHandle {
    tx: mpsc::UnboundedSender<WsCommand>,
    // Dropping a stream may need to interrupt a transport write already
    // awaiting capacity, when the command receiver cannot observe its EOF.
    stream_lifetime: Option<oneshot::Sender<()>>,
}

impl WebSocketHandle {
    /// Request one more incoming message on a demand-controlled connection.
    pub fn pull(&self) {
        if self.stream_lifetime.is_some() {
            let _ = self.tx.send(WsCommand::Pull);
        }
    }
    pub fn send_text(&self, text: String) {
        let _ = self.tx.send(WsCommand::Text(text));
    }
    pub fn send_binary(&self, bytes: Bytes) {
        let _ = self.tx.send(WsCommand::Binary(bytes));
    }
    /// Starts the closing handshake: a Close frame with `code` (and
    /// `reason`, at most 123 bytes), or an empty one without a code.
    pub fn close(&self, code: Option<u16>, reason: String) {
        let _ = self.tx.send(WsCommand::Close(code, reason));
    }
}

/// What CDP's `Network.webSocket*` events report ([`NetEvent::WebSocket`]).
#[derive(Clone, Debug)]
pub enum WebSocketActivity {
    Created {
        url: Url,
        frame_id: Option<String>,
    },
    WillSendHandshakeRequest {
        headers: HeaderMap,
        wall_time: f64,
    },
    HandshakeResponseReceived {
        status: u16,
        status_text: String,
        headers: HeaderMap,
        request_headers: HeaderMap,
    },
    /// A data message: opcode 1 (text) or 2 (binary).
    FrameSent {
        opcode: u8,
        payload: Bytes,
    },
    FrameReceived {
        opcode: u8,
        payload: Bytes,
    },
    FrameError {
        message: String,
    },
    Closed,
}

impl WebSocketActivity {
    /// Heap bytes the event retains (subscription budgets).
    pub(crate) fn retained_bytes(&self) -> usize {
        let headers = |h: &HeaderMap| h.iter().map(|(k, v)| k.as_str().len() + v.len() + 16).sum::<usize>();
        match self {
            WebSocketActivity::Created { url, frame_id } => {
                url.as_str().len() + frame_id.as_ref().map_or(0, String::len)
            }
            WebSocketActivity::WillSendHandshakeRequest { headers: h, .. } => headers(h),
            WebSocketActivity::HandshakeResponseReceived { status_text, headers: h, request_headers, .. } => {
                status_text.len() + headers(h) + headers(request_headers)
            }
            WebSocketActivity::FrameSent { payload, .. } | WebSocketActivity::FrameReceived { payload, .. } => {
                payload.len()
            }
            WebSocketActivity::FrameError { message } => message.len(),
            WebSocketActivity::Closed => 0,
        }
    }
}

impl NetClient {
    /// Opens a WebSocket connection. The id is the connection's CDP request
    /// id (from this client's request counter). The sink gets the events on
    /// the I/O thread; if that thread has stopped it gets `Closed` at once,
    /// on the caller's thread.
    pub fn websocket(&self, req: WebSocketRequest, sink: WsSink) -> (RequestId, WebSocketHandle) {
        self.start_websocket(req, sink, false)
    }

    /// Like [`Self::websocket`], with each incoming data message delivered
    /// on demand. Control frames use the same handshake and protocol handling.
    pub fn websocket_stream(&self, req: WebSocketRequest, sink: WsSink) -> (RequestId, WebSocketHandle) {
        self.start_websocket(req, sink, true)
    }

    fn start_websocket(&self, req: WebSocketRequest, sink: WsSink, demand_controlled: bool) -> (RequestId, WebSocketHandle) {
        let id = self.next_request_id();
        let (tx, rx) = mpsc::unbounded_channel();
        let shared = &self.inner.shared;
        if shared.observed() {
            shared.emit(NetEvent::WebSocket {
                id,
                activity: Box::new(WebSocketActivity::Created { url: req.url.clone(), frame_id: req.frame_id.clone() }),
                timestamp: shared.now(),
            });
        }
        let (stream_lifetime, dropped) = if demand_controlled {
            let (owner, dropped) = oneshot::channel();
            (Some(owner), Some(dropped))
        } else {
            (None, None)
        };
        let start = Box::new(Start { id, req, rx, sink, dropped });
        if let Err(mpsc::error::SendError(Cmd::WebSocket(start))) =
            self.inner.tx.lock().unwrap_or_else(|e| e.into_inner()).send(Cmd::WebSocket(start))
        {
            let mut sink = start.sink;
            sink(WsEvent::Closed { clean: false, code: 1006, reason: String::new(), failed: true });
            // End the CDP connection too, so its route is released.
            if shared.observed() {
                shared.emit(NetEvent::WebSocket {
                    id,
                    activity: Box::new(WebSocketActivity::Closed),
                    timestamp: shared.now(),
                });
            }
        }
        (id, WebSocketHandle { tx, stream_lifetime })
    }
}

impl NetClient {
    /// Stores the cookies of a WebSocket handshake response (`headers` of
    /// [`WsEvent::Open`]) for `url`, a `ws:`/`wss:` URL. The owner calls it
    /// when it handles the event, so script sees them from then on.
    pub fn store_websocket_cookies(&self, url: &Url, headers: &HeaderMap) {
        self.store_websocket_cookies_for(url, headers, None, SiteContext::SameSite);
    }

    pub fn store_websocket_cookies_for(&self, url: &Url, headers: &HeaderMap, top_level_site: Option<&str>, site: SiteContext) {
        let mut http_url = url.clone();
        let _ = http_url.set_scheme(if url.scheme() == "wss" { "https" } else { "http" });
        let now = crate::cookies::now_secs();
        let mut jar = self.inner.cookies.lock().unwrap_or_else(|e| e.into_inner());
        for value in headers.get_all(header::SET_COOKIE) {
            if let Ok(value) = value.to_str() {
                jar.set_from_header_in(&http_url, value, crate::cookies::Access::Http, now, top_level_site, site);
            }
        }
    }
}

pub(crate) struct Start {
    id: RequestId,
    req: WebSocketRequest,
    rx: mpsc::UnboundedReceiver<WsCommand>,
    sink: WsSink,
    dropped: Option<oneshot::Receiver<()>>,
}

/// Whether `port` is a Fetch "bad port": connections to it fail.
pub fn is_bad_port(port: u16) -> bool {
    const BAD: [u16; 81] = [
        0, 1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101, 102, 103, 104,
        109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427, 465, 512, 513, 514, 515, 526,
        530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990, 993, 995, 1719, 1720, 1723, 2049, 3659, 4045,
        4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667, 6668, 6669, 6679,
    ];
    BAD.contains(&port) || port == 6697 || port == 10080
}

/// A connection's CDP reporting: nothing is built unless a client observes.
struct Observer {
    shared: std::sync::Arc<super::Shared>,
    id: RequestId,
}

impl Observer {
    fn observe(&self, activity: impl FnOnce() -> WebSocketActivity) {
        if self.shared.observed() {
            self.shared.emit(NetEvent::WebSocket {
                id: self.id,
                activity: Box::new(activity()),
                timestamp: self.shared.now(),
            });
        }
    }
}

/// The connection's sink and its CDP reporting.
struct Delivery {
    sink: Option<WsSink>,
    observer: Observer,
    closed: bool,
}

impl Delivery {
    fn send(&mut self, event: WsEvent) {
        if let Some(sink) = self.sink.as_mut() {
            sink(event);
        }
    }
    fn observe(&self, activity: impl FnOnce() -> WebSocketActivity) {
        self.observer.observe(activity);
    }
    /// The terminal event (once).
    fn close(&mut self, clean: bool, code: u16, reason: String, failed: bool) {
        if std::mem::replace(&mut self.closed, true) {
            return;
        }
        self.send(WsEvent::Closed { clean, code, reason, failed });
        self.sink = None;
        self.observe(|| WebSocketActivity::Closed);
    }
    fn fail(&mut self, message: String) {
        if !self.closed {
            self.observe(|| WebSocketActivity::FrameError { message });
        }
        self.close(false, 1006, String::new(), true);
    }
}

impl Drop for Delivery {
    /// The I/O thread stopped (shutdown, fork) with the connection open.
    fn drop(&mut self) {
        self.close(false, 1006, String::new(), false);
    }
}

/// A protocol violation: the Close code sent to the server and the message.
struct Violation(u16, String);

struct Frame {
    fin: bool,
    /// RSV1: the message is compressed (permessage-deflate only).
    rsv1: bool,
    opcode: u8,
    payload: Bytes,
}

/// The next complete frame at the front of `buf`, if there is one. RSV1 is
/// allowed when `rsv1` (permessage-deflate was negotiated).
fn parse_frame(buf: &mut BytesMut, max: usize, rsv1: bool) -> Result<Option<Frame>, Violation> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let (b0, b1) = (buf[0], buf[1]);
    let reserved = if rsv1 { 0x30 } else { 0x70 };
    if b0 & reserved != 0 {
        return Err(Violation(
            1002,
            format!(
                "One or more reserved bits are on: reserved1 = {}, reserved2 = {}, reserved3 = {}",
                (b0 >> 6) & 1,
                (b0 >> 5) & 1,
                (b0 >> 4) & 1
            ),
        ));
    }
    let fin = b0 & 0x80 != 0;
    let opcode = b0 & 0x0f;
    if b1 & 0x80 != 0 {
        return Err(Violation(1002, "A server must not mask any frames that it sends to the client.".into()));
    }
    let (len, header) = match b1 & 0x7f {
        126 => {
            if buf.len() < 4 {
                return Ok(None);
            }
            (u16::from_be_bytes([buf[2], buf[3]]) as u64, 4)
        }
        127 => {
            if buf.len() < 10 {
                return Ok(None);
            }
            let len = u64::from_be_bytes(buf[2..10].try_into().expect("8 bytes"));
            if len >> 63 != 0 {
                return Err(Violation(1002, "The most significant bit of a 64-bit length must be 0".into()));
            }
            (len, 10)
        }
        n => (n as u64, 2),
    };
    if opcode & 0x08 != 0 {
        if !fin {
            return Err(Violation(1002, format!("Received fragmented control frame: opcode = {opcode}")));
        }
        if len > 125 {
            return Err(Violation(1002, format!("Received control frame having too long payload: {len}")));
        }
    }
    if len > max as u64 {
        return Err(Violation(1009, format!("Message is too big: {len} bytes")));
    }
    let len = len as usize;
    if buf.len() < header + len {
        // A hint only, capped: the declared length is the server's claim.
        buf.reserve((header + len - buf.len()).min(1 << 20));
        return Ok(None);
    }
    buf.advance(header);
    Ok(Some(Frame { fin, rsv1: b0 & 0x40 != 0, opcode, payload: buf.split_to(len).freeze() }))
}

/// Fast per-thread PRNG for WebSocket masking keys (seeded once per thread from `getrandom`):
/// avoids a `getrandom` syscall on every frame while preserving unpredictable per-frame masks.
fn next_mask_key() -> [u8; 4] {
    thread_local! {
        static RNG: std::cell::Cell<u64> = {
            let mut seed = [0u8; 8];
            let _ = getrandom::fill(&mut seed);
            let s = u64::from_ne_bytes(seed);
            std::cell::Cell::new(if s == 0 { 0x9e37_79b9_7f4a_7c15 } else { s })
        };
    }
    let v = RNG.with(|c| {
        let mut x = c.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        c.set(x);
        x
    });
    (v as u32).to_ne_bytes()
}

/// Copies `payload` into `out`'s spare capacity while applying a 4-byte WebSocket XOR mask
/// in a single pass (64-byte unrolled NEON on aarch64, 8-byte SWAR elsewhere).
#[inline]
fn copy_masked_into(out: &mut Vec<u8>, payload: &[u8], key: [u8; 4]) {
    let len = payload.len();
    if len == 0 {
        return;
    }
    out.reserve(len);
    let start = out.len();
    let src = payload.as_ptr();
    let dst = out.spare_capacity_mut().as_mut_ptr().cast::<u8>();
    let mut i = 0usize;

    #[cfg(target_arch = "aarch64")]
    // SAFETY: aarch64 always supports NEON; `src` is valid for `len` bytes, `dst` is uniquely
    // owned spare capacity of at least `len` bytes, and `src`/`dst` do not overlap.
    unsafe {
        use std::arch::aarch64::*;
        let key16 = [
            key[0], key[1], key[2], key[3], key[0], key[1], key[2], key[3],
            key[0], key[1], key[2], key[3], key[0], key[1], key[2], key[3],
        ];
        let k = vld1q_u8(key16.as_ptr());
        while i + 64 <= len {
            let v0 = veorq_u8(vld1q_u8(src.add(i)), k);
            let v1 = veorq_u8(vld1q_u8(src.add(i + 16)), k);
            let v2 = veorq_u8(vld1q_u8(src.add(i + 32)), k);
            let v3 = veorq_u8(vld1q_u8(src.add(i + 48)), k);
            vst1q_u8(dst.add(i), v0);
            vst1q_u8(dst.add(i + 16), v1);
            vst1q_u8(dst.add(i + 32), v2);
            vst1q_u8(dst.add(i + 48), v3);
            i += 64;
        }
        while i + 16 <= len {
            vst1q_u8(dst.add(i), veorq_u8(vld1q_u8(src.add(i)), k));
            i += 16;
        }
    }

    // SAFETY: `i <= len`, `src` and `dst` are valid for `len` bytes and non-overlapping.
    unsafe {
        let key8 = u64::from_ne_bytes([key[0], key[1], key[2], key[3], key[0], key[1], key[2], key[3]]);
        while i + 8 <= len {
            let w = src.add(i).cast::<u64>().read_unaligned() ^ key8;
            dst.add(i).cast::<u64>().write_unaligned(w);
            i += 8;
        }
        while i < len {
            dst.add(i).write(*src.add(i) ^ key[i & 3]);
            i += 1;
        }
        out.set_len(start + len);
    }
}

/// Appends a masked client frame to `out`; `rsv1` marks a compressed message.
fn encode_frame_into(out: &mut Vec<u8>, opcode: u8, rsv1: bool, payload: &[u8]) {
    out.reserve(payload.len() + 14);
    out.push(0x80 | if rsv1 { 0x40 } else { 0 } | opcode);
    match payload.len() {
        n @ 0..=125 => out.push(0x80 | n as u8),
        n @ 126..=0xffff => {
            out.push(0x80 | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(0x80 | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    let key = next_mask_key();
    out.extend_from_slice(&key);
    copy_masked_into(out, payload, key);
}

/// A masked client frame; `rsv1` marks a compressed message.
#[cfg(test)]
fn encode_frame(opcode: u8, rsv1: bool, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    encode_frame_into(&mut out, opcode, rsv1, payload);
    out
}

fn close_payload(code: Option<u16>, reason: &str) -> Vec<u8> {
    match code {
        Some(code) => {
            let mut payload = code.to_be_bytes().to_vec();
            payload.extend_from_slice(reason.as_bytes());
            payload
        }
        None => Vec::new(),
    }
}

/// Chromium's check of a received Close code.
fn valid_close_code(code: u16) -> bool {
    !(code < 1000 || code == 1006 || (1014..3000).contains(&code) || code >= 5000)
}

/// `Sec-WebSocket-Accept` for a `Sec-WebSocket-Key`.
pub fn accept_key(key: &str) -> String {
    use base64::Engine;
    use sha1::{Digest, Sha1};
    let digest = Sha1::digest(format!("{key}{GUID}").as_bytes());
    base64::engine::general_purpose::STANDARD.encode(digest)
}

fn header_has_token(headers: &HeaderMap, name: header::HeaderName, token: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|t| t.trim().eq_ignore_ascii_case(token))
}

/// A connect failure's text, as Chromium words the common ones.
fn connect_error(e: &(dyn std::error::Error + 'static)) -> String {
    let mut src = Some(e);
    while let Some(s) = src {
        match s.downcast_ref::<ProxyError>() {
            Some(ProxyError::Unreachable(_)) => return "net::ERR_PROXY_CONNECTION_FAILED".into(),
            Some(ProxyError::Tunnel(_) | ProxyError::Challenge { .. }) => {
                return "net::ERR_TUNNEL_CONNECTION_FAILED".into()
            }
            None => {}
        }
        if let Some(io) = s.downcast_ref::<std::io::Error>() {
            if super::certificate_error(io).is_some() {
                return "net::ERR_CERT_AUTHORITY_INVALID".into();
            }
            match io.kind() {
                std::io::ErrorKind::ConnectionRefused => return "net::ERR_CONNECTION_REFUSED".into(),
                std::io::ErrorKind::TimedOut => return "net::ERR_TIMED_OUT".into(),
                _ => {}
            }
        }
        if s.to_string().contains("dns error") || s.to_string().contains("failed to lookup") {
            return "net::ERR_NAME_NOT_RESOLVED".into();
        }
        src = s.source();
    }
    format!("Error in connection establishment: {e}")
}

impl Io {
    /// The connector for a handshake's new connection. `h2`: the TLS handshake also offers `h2` by ALPN (RFC 8441);
    /// without it only `http/1.1` is offered, for the upgrade is an HTTP/1.1 mechanism.
    fn ws_connector(&self, h2: bool) -> hyper_rustls::HttpsConnector<ProxyConnector> {
        let config = &self.shared.config;
        let mut tcp = HttpConnector::new_with_resolver(self.shared.resolver.clone());
        tcp.set_connect_timeout(Some(config.connect_timeout));
        tcp.set_nodelay(true);
        tcp.enforce_http(false);
        let proxy = ProxyConnector::new(tcp, self.shared.proxy.clone(), config.connect_timeout).tunneling();
        let tls = if self.shared.ignore_certificate_errors.load(std::sync::atomic::Ordering::Relaxed) {
            self.shared.tls.insecure()
        } else {
            self.shared.tls.verified()
        };
        let builder = hyper_rustls::HttpsConnectorBuilder::new().with_tls_config((*tls).clone()).https_or_http().enable_http1();
        if h2 {
            builder.enable_http2().wrap_connector(proxy)
        } else {
            builder.wrap_connector(proxy)
        }
    }

    /// The handshake request's headers, Chrome's set and order. `key` is the
    /// HTTP/1.1 `Sec-WebSocket-Key`; without it the headers are for an HTTP/2
    /// extended CONNECT, which has no `Host`, `Connection`, `Upgrade` or key
    /// (RFC 8441 §5).
    fn ws_headers(&self, req: &WebSocketRequest, http_url: &Url, key: Option<&str>) -> HeaderMap {
        let settings = self.shared.settings.lock().unwrap().clone();
        let config = &self.shared.config;
        let mut h = HeaderMap::new();
        let host = match http_url.port() {
            Some(port) => format!("{}:{port}", http_url.host_str().unwrap_or("")),
            None => http_url.host_str().unwrap_or("").to_owned(),
        };
        if key.is_some() {
            if let Ok(v) = HeaderValue::from_str(&host) {
                h.insert(header::HOST, v);
            }
            h.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
        }
        h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        let ua = settings.user_agent.as_deref().unwrap_or(&config.user_agent);
        if let Some(v) = req.defaults.user_agent.clone().or_else(|| HeaderValue::from_str(ua).ok()) {
            h.insert(header::USER_AGENT, v);
        }
        if key.is_some() {
            h.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        }
        if let Ok(v) = HeaderValue::from_str(&req.origin) {
            h.insert(header::ORIGIN, v);
        }
        h.insert(header::SEC_WEBSOCKET_VERSION, HeaderValue::from_static("13"));
        h.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip, deflate, br"));
        let lang = settings.accept_language.as_deref().unwrap_or(&config.accept_language);
        if let Some(v) = req.defaults.accept_language.clone().or_else(|| HeaderValue::from_str(lang).ok()) {
            h.insert(header::ACCEPT_LANGUAGE, v);
        }
        if let Some(hints) = &req.defaults.client_hints {
            if crate::cookies::is_trustworthy(http_url) {
                for (name, value) in hints.iter() {
                    h.entry(name.clone()).or_insert_with(|| value.clone());
                }
            }
        }
        // Credentials mode "include": the jar's cookies for the http(s) URL.
        let origin = Url::parse(&req.origin).ok().filter(|o| o.host_str().is_some());
        let context = match &origin {
            Some(_) if req.cross_site_ancestor => SiteContext::CrossSite,
            Some(origin) => site_context(Some(origin), http_url, false, true),
            None => SiteContext::CrossSite,
        };
        let blocked = req.defaults.cookie_blocking.as_ref().is_some_and(|b| b.blocks(http_url));
        let cookie = if blocked { None } else { self.cookies.lock().unwrap().header_for_partition(http_url, context, crate::cookies::now_secs(), req.top_level_site.as_deref()) };
        if let Some(v) = cookie.and_then(|c| HeaderValue::from_str(&c).ok()) {
            h.insert(header::COOKIE, v);
        }
        if !req.url.username().is_empty() || req.url.password().is_some() {
            let decode = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned();
            let user = decode(req.url.username());
            let password = decode(req.url.password().unwrap_or(""));
            if let Ok(v) = crate::proxy::basic_authorization(&user, &password) {
                h.insert(header::AUTHORIZATION, v);
            }
        }
        if let Some(v) = key.and_then(|key| HeaderValue::from_str(key).ok()) {
            h.insert(header::SEC_WEBSOCKET_KEY, v);
        }
        h.insert(header::SEC_WEBSOCKET_EXTENSIONS, HeaderValue::from_static(ws_deflate::OFFER));
        if !req.protocols.is_empty() {
            if let Ok(v) = HeaderValue::from_str(&req.protocols.join(", ")) {
                h.insert(header::SEC_WEBSOCKET_PROTOCOL, v);
            }
        }
        for (k, v) in settings.extra_headers.iter().chain(req.defaults.extra_headers.iter()) {
            // Connection-specific headers are not allowed in HTTP/2.
            if key.is_none() && is_connection_specific(k) {
                continue;
            }
            h.insert(k.clone(), v.clone());
        }
        // The response is validated against this offer, so extra headers do
        // not replace it (it keeps its place in the order).
        h.insert(header::SEC_WEBSOCKET_EXTENSIONS, HeaderValue::from_static(ws_deflate::OFFER));
        h
    }

    /// Runs one connection to its end.
    pub(crate) async fn websocket(self: std::rc::Rc<Self>, start: Start) {
        let Start { id, req, mut rx, sink, mut dropped } = start;
        let observer = Observer { shared: self.shared.clone(), id };
        let opened = tokio::select! {
            opened = self.ws_open(&req, &observer) => Some(opened),
            // The owner dropped its handle: no more events.
            _ = async {
                match &mut dropped {
                    Some(owner) => { let _ = owner.await; }
                    None => wait_for_drop(&mut rx).await,
                }
            } => None,
        };
        let mut delivery = Delivery { sink: Some(sink), observer, closed: false };
        let Some(opened) = opened else {
            delivery.sink = None;
            return delivery.close(false, 1006, String::new(), false);
        };
        let Opened { io, protocol, extensions, headers, deflate } = match opened {
            Ok(opened) => opened,
            Err(message) => return delivery.fail(message),
        };
        delivery.send(WsEvent::Open { protocol, extensions, headers });
        if let Some(dropped) = dropped {
            tokio::select! {
                () = self.ws_run(io, deflate, &mut rx, &mut delivery, true) => {}
                _ = dropped => {
                    delivery.sink = None;
                    delivery.close(false, 1006, String::new(), false);
                }
            }
        } else {
            self.ws_run(io, deflate, &mut rx, &mut delivery, false).await;
        }
    }

    async fn ws_open(&self, req: &WebSocketRequest, delivery: &Observer) -> Result<Opened, String> {
        let secure = match req.url.scheme() {
            "ws" => false,
            "wss" => true,
            other => return Err(format!("The URL's scheme must be either 'ws' or 'wss'. '{other}' is not allowed.")),
        };
        let mut http_url = req.url.clone();
        let _ = http_url.set_scheme(if secure { "https" } else { "http" });
        let _ = http_url.set_username("");
        let _ = http_url.set_password(None);
        http_url.set_fragment(None);
        if http_url.port_or_known_default().is_some_and(is_bad_port) {
            return Err("net::ERR_UNSAFE_PORT".into());
        }
        if self.shared.offline.load(std::sync::atomic::Ordering::Acquire) {
            return Err("net::ERR_INTERNET_DISCONNECTED".into());
        }
        // Device Bound Session Credentials: the handshake is a request in scope of a session too.
        if self.shared.dbsc_active.load(std::sync::atomic::Ordering::Relaxed) {
            self.dbsc_refresh_websocket(req, &http_url).await;
        }
        if secure {
            match self.ws_open_h2(req, &http_url, delivery).await {
                H2Attempt::Opened(opened) => return Ok(opened),
                H2Attempt::Failed(message) => return Err(message),
                H2Attempt::Unavailable => {}
            }
        }
        // RFC 6455 § 4.1: serialize opening handshakes per (host, port) so at most one
        // connection to the same host/port is in the CONNECTING handshake state at a time.
        let handshake_lock = {
            static LOCKS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<(String, u16), std::sync::Arc<tokio::sync::Mutex<()>>>>> =
                std::sync::OnceLock::new();
            let key = (
                http_url.host_str().unwrap_or_default().to_ascii_lowercase(),
                http_url.port_or_known_default().unwrap_or(80),
            );
            LOCKS
                .get_or_init(Default::default)
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(key)
                .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _handshake_guard = handshake_lock.lock().await;
        let mut target = http_url.clone();
        target.set_path("/");
        target.set_query(None);
        let uri: http::Uri = target.as_str().parse().map_err(|_| "Invalid URL".to_owned())?;
        if secure {
            // A new connection that offers `h2`: when the server negotiates it and allows the extended CONNECT, the
            // handshake is that stream; otherwise (HTTP/1.1 negotiated, or HTTP/2 without WebSockets) HTTP/1.1.
            let mut connector = crate::h2_probe::ProbeConnector::new(self.ws_connector(true), Default::default());
            let io = tower_service::Service::call(&mut connector, uri.clone()).await.map_err(|e| connect_error(&*e))?;
            if !hyper_util::client::legacy::connect::Connection::connected(&io).is_negotiated_h2() {
                return self.ws_handshake_h1(io, req, &http_url, delivery).await;
            }
            match self.ws_open_h2_new(io, req, &http_url, delivery).await {
                H2Attempt::Opened(opened) => return Ok(opened),
                H2Attempt::Failed(message) => return Err(message),
                H2Attempt::Unavailable => {}
            }
        }
        let mut connector = self.ws_connector(false);
        let io = tower_service::Service::call(&mut connector, uri).await.map_err(|e| connect_error(&*e))?;
        self.ws_handshake_h1(io, req, &http_url, delivery).await
    }

    /// The HTTP/1.1 opening handshake over `io` (an upgrade).
    async fn ws_handshake_h1<T>(&self, io: T, req: &WebSocketRequest, http_url: &Url, delivery: &Observer) -> Result<Opened, String>
    where
        T: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
    {
        let key = {
            use base64::Engine;
            let mut nonce = [0u8; 16];
            let _ = getrandom::fill(&mut nonce);
            base64::engine::general_purpose::STANDARD.encode(nonce)
        };
        let headers = self.ws_headers(req, http_url, Some(&key));
        delivery.observe(|| WebSocketActivity::WillSendHandshakeRequest {
            headers: headers.clone(),
            wall_time: wall_time(),
        });
        let (mut sender, connection) = hyper::client::conn::http1::handshake::<_, Empty<Bytes>>(io)
            .await
            .map_err(|e| format!("Error in connection establishment: {e}"))?;
        tokio::task::spawn_local(async move {
            let _ = connection.with_upgrades().await;
        });
        let path = match http_url.query() {
            Some(query) => format!("{}?{query}", http_url.path()),
            None => http_url.path().to_owned(),
        };
        let mut request = http::Request::builder()
            .method(Method::GET)
            .uri(path)
            .body(Empty::new())
            .map_err(|_| "Invalid URL".to_owned())?;
        if crate::client::has_line_break(&headers) {
            return Err("Error during WebSocket handshake: Invalid header value".into());
        }
        *request.headers_mut() = headers.clone();
        let response = sender.send_request(request).await.map_err(|e| {
            if e.is_incomplete_message() || e.is_closed() {
                "Connection closed before receiving a handshake response".to_owned()
            } else {
                format!("Error during WebSocket handshake: {e}")
            }
        })?;
        let status = response.status();
        delivery.observe(|| WebSocketActivity::HandshakeResponseReceived {
            status: status.as_u16(),
            status_text: status.canonical_reason().unwrap_or("").to_owned(),
            headers: response.headers().clone(),
            request_headers: headers.clone(),
        });
        if status.is_redirection() {
            record_redirect_csp(req, http_url, response.headers());
        }
        if status != http::StatusCode::SWITCHING_PROTOCOLS {
            return Err(format!("Error during WebSocket handshake: Unexpected response code: {}", status.as_u16()));
        }
        let h = response.headers();
        if !header_has_token(h, header::UPGRADE, "websocket") {
            return Err("Error during WebSocket handshake: 'Upgrade' header is missing".into());
        }
        if !header_has_token(h, header::CONNECTION, "upgrade") {
            return Err("Error during WebSocket handshake: 'Connection' header is missing".into());
        }
        let accept = h.get(header::SEC_WEBSOCKET_ACCEPT).and_then(|v| v.to_str().ok());
        if accept != Some(accept_key(&key).as_str()) {
            return Err("Error during WebSocket handshake: Incorrect 'Sec-WebSocket-Accept' header value".into());
        }
        let (protocol, extensions, deflate) = negotiate(req, h)?;
        let response_headers = h.clone();
        let upgraded =
            hyper::upgrade::on(response).await.map_err(|e| format!("Error during WebSocket handshake: {e}"))?;
        Ok(Opened { io: TokioIo::new(upgraded), protocol, extensions, headers: response_headers, deflate })
    }

    /// The opening handshake as an extended CONNECT on a new HTTP/2 connection `io` made for it (RFC 8441): it
    /// waits for the server's first SETTINGS frame and sends `:protocol` only when the server allows it
    /// (`Unavailable` otherwise: the caller connects again over HTTP/1.1, as Chrome does).
    async fn ws_open_h2_new<T>(
        &self,
        io: crate::h2_probe::ProbeStream<T>,
        req: &WebSocketRequest,
        http_url: &Url,
        delivery: &Observer,
    ) -> H2Attempt
    where
        crate::h2_probe::ProbeStream<T>: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
    {
        let Some(session) = io.session() else { return H2Attempt::Unavailable };
        let Ok(uri) = http_url.as_str().parse::<http::Uri>() else { return H2Attempt::Unavailable };
        let Ok((mut sender, connection)) =
            hyper::client::conn::http2::handshake::<_, _, Full<Bytes>>(hyper_util::rt::TokioExecutor::new(), io).await
        else {
            return H2Attempt::Unavailable;
        };
        tokio::task::spawn_local(async move {
            let _ = connection.await;
        });
        let settled = tokio::time::timeout(self.shared.config.connect_timeout, session.settled()).await;
        if settled.is_err() || !session.connect_protocol() {
            return H2Attempt::Unavailable;
        }
        let headers = self.ws_headers(req, http_url, None);
        let mut request = http::Request::new(Full::new(Bytes::new()));
        *request.method_mut() = Method::CONNECT;
        *request.uri_mut() = uri;
        *request.version_mut() = http::Version::HTTP_2;
        *request.headers_mut() = headers.clone();
        request.extensions_mut().insert(hyper::ext::Protocol::from_static("websocket"));
        delivery.observe(|| WebSocketActivity::WillSendHandshakeRequest {
            headers: headers.clone(),
            wall_time: wall_time(),
        });
        let Ok(response) = sender.send_request(request).await else { return H2Attempt::Unavailable };
        Self::ws_h2_response(response, req, http_url, headers, delivery).await
    }

    /// The opening handshake as an extended CONNECT on a pooled HTTP/2
    /// connection (RFC 8441), when the pool has one that allows it.
    async fn ws_open_h2(&self, req: &WebSocketRequest, http_url: &Url, delivery: &Observer) -> H2Attempt {
        let Ok(uri) = http_url.as_str().parse::<http::Uri>() else { return H2Attempt::Unavailable };
        let (client, sessions) = self.pooled();
        let Some(session) = sessions.websocket_session(&uri) else { return H2Attempt::Unavailable };
        let headers = self.ws_headers(req, http_url, None);
        let mut request = http::Request::new(Full::new(Bytes::new()));
        *request.method_mut() = Method::CONNECT;
        *request.uri_mut() = uri;
        // HTTP/2 only: a pooled HTTP/1.1 connection refuses it before sending.
        *request.version_mut() = http::Version::HTTP_2;
        *request.headers_mut() = headers.clone();
        request.extensions_mut().insert(hyper::ext::Protocol::from_static("websocket"));
        delivery.observe(|| WebSocketActivity::WillSendHandshakeRequest {
            headers: headers.clone(),
            wall_time: wall_time(),
        });
        // The stream could not be opened (the connection went away, or the
        // pool connected anew): try HTTP/1.1, as Chrome does.
        let Ok(response) = client.request(request).await else { return H2Attempt::Unavailable };
        let on_session = response
            .extensions()
            .get::<crate::h2_probe::SessionTag>()
            .is_some_and(|tag| std::sync::Arc::ptr_eq(&tag.0, &session));
        // A refusal from a connection that never allowed the extended
        // CONNECT (the pool replaced the one found) is not the server's answer.
        if !on_session && response.status() != http::StatusCode::OK {
            return H2Attempt::Unavailable;
        }
        Self::ws_h2_response(response, req, http_url, headers, delivery).await
    }

    /// The server's answer to an extended CONNECT: 200 with the negotiated subprotocol and extensions, and
    /// then the stream carries the frames.
    async fn ws_h2_response(
        response: http::Response<hyper::body::Incoming>,
        req: &WebSocketRequest,
        http_url: &Url,
        headers: HeaderMap,
        delivery: &Observer,
    ) -> H2Attempt {
        let status = response.status();
        delivery.observe(|| WebSocketActivity::HandshakeResponseReceived {
            status: status.as_u16(),
            status_text: status.canonical_reason().unwrap_or("").to_owned(),
            headers: response.headers().clone(),
            request_headers: headers.clone(),
        });
        if status.is_redirection() {
            record_redirect_csp(req, http_url, response.headers());
        }
        if status != http::StatusCode::OK {
            return H2Attempt::Failed(format!(
                "Error during WebSocket handshake: Unexpected response code: {}",
                status.as_u16()
            ));
        }
        let h = response.headers();
        let (protocol, extensions, deflate) = match negotiate(req, h) {
            Ok(negotiated) => negotiated,
            Err(message) => return H2Attempt::Failed(message),
        };
        let response_headers = h.clone();
        match hyper::upgrade::on(response).await {
            Ok(upgraded) => H2Attempt::Opened(Opened {
                io: TokioIo::new(upgraded),
                protocol,
                extensions,
                headers: response_headers,
                deflate,
            }),
            Err(e) => H2Attempt::Failed(format!("Error during WebSocket handshake: {e}")),
        }
    }
}

/// How an HTTP/2 opening handshake ended.
enum H2Attempt {
    Opened(Opened),
    /// The handshake failed: the connection fails.
    Failed(String),
    /// No HTTP/2 connection took it: use HTTP/1.1.
    Unavailable,
}

/// Headers HTTP/2 forbids (RFC 9113 §8.2.2).
fn is_connection_specific(name: &header::HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection" | "keep-alive" | "proxy-connection" | "transfer-encoding" | "upgrade" | "host" | "te"
    )
}

/// Checks CSP `connect-src` against a WebSocket handshake redirect target so
/// `securitypolicyviolation` still fires before the connection fails.
fn record_redirect_csp(req: &WebSocketRequest, http_url: &Url, headers: &HeaderMap) {
    let Some(csp) = req.csp.as_ref() else { return };
    let Some(loc) = headers.get(header::LOCATION).and_then(|v| v.to_str().ok()) else { return };
    let Ok(mut target) = http_url.join(loc) else { return };
    if target.scheme() == "https" {
        let _ = target.set_scheme("wss");
    } else if target.scheme() == "http" {
        let _ = target.set_scheme("ws");
    }
    let _ = csp.allows_redirect(&target);
}

/// The subprotocol, `extensions` and deflate state a handshake response
/// selects, checked as Chromium checks them (subprotocol first).
#[allow(clippy::type_complexity)]
fn negotiate(req: &WebSocketRequest, h: &HeaderMap) -> Result<(String, String, Option<Box<Deflate>>), String> {
    let mut protocols = h.get_all(header::SEC_WEBSOCKET_PROTOCOL).iter();
    let protocol = match (protocols.next(), protocols.next()) {
        (None, _) => String::new(),
        (Some(_), Some(_)) => {
            return Err("Error during WebSocket handshake: 'Sec-WebSocket-Protocol' header must not appear more than once in a response".into())
        }
        (Some(v), None) => v.to_str().unwrap_or("").to_owned(),
    };
    if protocol.is_empty() && !req.protocols.is_empty() {
        return Err(
            "Error during WebSocket handshake: Sent non-empty 'Sec-WebSocket-Protocol' header but no response was received"
                .into(),
        );
    }
    if !protocol.is_empty() && !req.protocols.contains(&protocol) {
        return Err("Error during WebSocket handshake: 'Sec-WebSocket-Protocol' header value '".to_owned()
            + &protocol
            + "' in response does not match any of sent values");
    }
    // Chromium checks the extensions after the subprotocol.
    let (deflate, extensions) = match ws_deflate::negotiate(h)? {
        Some((params, descriptor)) => (Some(Box::new(Deflate::new(params))), descriptor),
        None => (None, String::new()),
    };
    Ok((protocol, extensions, deflate))
}

impl Io {
    /// Frames in and out until the connection ends.
    async fn ws_run(
        &self,
        mut io: TokioIo<hyper::upgrade::Upgraded>,
        mut deflate: Option<Box<Deflate>>,
        rx: &mut mpsc::UnboundedReceiver<WsCommand>,
        delivery: &mut Delivery,
        demand_controlled: bool,
    ) {
        let mut credit = demand_controlled.then_some(0usize);
        let max = self.shared.config.max_body;
        let mut inbuf = BytesMut::with_capacity(8 * 1024);
        let mut outbuf: Vec<u8> = Vec::with_capacity(8 * 1024);
        // An unfinished fragmented message: its opcode, whether it is
        // compressed, and its bytes so far.
        let mut fragment: Option<(u8, bool, BytesMut)> = None;
        let mut close_sent = false;
        let mut close_received: Option<(u16, String)> = None;
        let mut deadline: Option<tokio::time::Instant> = None;
        loop {
            let read_allowed = loop {
                // Peek only the opcode while out of credit. A Close or Ping
                // at the front can still be handled without a pending read.
                // On local close, drain to the peer's Close without posting data.
                if credit == Some(0) && !close_sent && inbuf.first().is_some_and(|b| b & 0x0f <= 2) {
                    break false;
                }
                let frame = match parse_frame(&mut inbuf, max, deflate.is_some()) {
                    Ok(Some(frame)) => frame,
                    Ok(None) => break true,
                    Err(Violation(code, message)) => {
                        return self.ws_fail(&mut io, delivery, close_sent, code, message).await;
                    }
                };
                // RSV1 is the "compressed" bit of a data message's first frame.
                if frame.rsv1 && !matches!(frame.opcode, 0x1 | 0x2) {
                    let message = if frame.opcode == 0x0 {
                        "Received a continuation frame with RSV1 set.".to_owned()
                    } else {
                        format!("Received a control frame with RSV1 set: opcode = {}", frame.opcode)
                    };
                    return self.ws_fail(&mut io, delivery, close_sent, 1002, message).await;
                }
                let complete = match frame.opcode {
                    0x0 => {
                        let Some((opcode, compressed, mut bytes)) = fragment.take() else {
                            return self.ws_fail(&mut io, delivery, close_sent, 1002, "Received unexpected continuation frame.".into()).await;
                        };
                        if bytes.len() + frame.payload.len() > max {
                            return self.ws_fail(&mut io, delivery, close_sent, 1009, "Message is too big".into()).await;
                        }
                        bytes.extend_from_slice(&frame.payload);
                        if frame.fin {
                            Some((opcode, compressed, bytes.freeze()))
                        } else {
                            fragment = Some((opcode, compressed, bytes));
                            None
                        }
                    }
                    0x1 | 0x2 => {
                        if fragment.is_some() {
                            return self.ws_fail(&mut io, delivery, close_sent, 1002, "Received start of new message but previous message is unfinished.".into()).await;
                        }
                        if frame.fin {
                            Some((frame.opcode, frame.rsv1, frame.payload))
                        } else {
                            fragment = Some((frame.opcode, frame.rsv1, BytesMut::from(&frame.payload[..])));
                            None
                        }
                    }
                    0x8 => {
                        let payload = frame.payload;
                        let (code, reason) = match payload.len() {
                            0 => (1005, String::new()),
                            1 => return self.ws_fail(&mut io, delivery, close_sent, 1002, "Received a broken close frame containing an invalid size body.".into()).await,
                            _ => {
                                let code = u16::from_be_bytes([payload[0], payload[1]]);
                                if !valid_close_code(code) {
                                    return self.ws_fail(&mut io, delivery, close_sent, 1002, format!("Received a broken close frame containing an invalid close code: {code}")).await;
                                }
                                match std::str::from_utf8(&payload[2..]) {
                                    Ok(reason) => (code, reason.to_owned()),
                                    Err(_) => return self.ws_fail(&mut io, delivery, close_sent, 1007, "Received a broken close frame containing invalid UTF-8.".into()).await,
                                }
                            }
                        };
                        if !close_sent {
                            // Echo the code, as Chromium does.
                            let echo = if code == 1005 { None } else { Some(code) };
                            let _ = write_frame(&mut io, &mut outbuf, 0x8, false, &close_payload(echo, "")).await;
                            close_sent = true;
                        }
                        // The first Close frame is the one reported (a
                        // peer answering our echo sends another).
                        close_received.get_or_insert((code, reason));
                        deadline = Some(tokio::time::Instant::now() + CONNECTION_CLOSE_TIMEOUT);
                        None
                    }
                    0x9 => {
                        if !close_sent {
                            let _ = write_frame(&mut io, &mut outbuf, 0xA, false, &frame.payload).await;
                        }
                        None
                    }
                    0xA => None,
                    other => {
                        return self.ws_fail(&mut io, delivery, close_sent, 1002, format!("Unrecognized frame opcode: {other}")).await;
                    }
                };
                let Some((opcode, compressed, payload)) = complete else { continue };
                if close_received.is_some() {
                    continue;
                }
                let deliver_message = !demand_controlled || !close_sent;
                if let Some(remaining) = &mut credit {
                    if deliver_message {
                        *remaining -= 1;
                    }
                }
                enum Payload {
                    Owned(Vec<u8>),
                    Shared(Bytes),
                }
                let payload = match (compressed, deflate.as_mut()) {
                    (true, Some(deflate)) => match deflate.decompress(&payload, max).await {
                        Ok(inflated) => Payload::Owned(inflated),
                        Err(InflateError(code, message)) => {
                            return self.ws_fail(&mut io, delivery, close_sent, code, message).await;
                        }
                    },
                    _ => Payload::Shared(payload),
                };
                if opcode == 0x1 {
                    match payload {
                        Payload::Owned(vec) => {
                            let Ok(text) = String::from_utf8(vec) else {
                                return self.ws_fail(&mut io, delivery, close_sent, 1007, "Could not decode a text frame as UTF-8.".into()).await;
                            };
                            delivery.observe(|| WebSocketActivity::FrameReceived {
                                opcode,
                                payload: Bytes::copy_from_slice(text.as_bytes()),
                            });
                            if deliver_message {
                                delivery.send(WsEvent::Text(text));
                            }
                        }
                        Payload::Shared(bytes) => {
                            let Ok(text) = std::str::from_utf8(&bytes) else {
                                return self.ws_fail(&mut io, delivery, close_sent, 1007, "Could not decode a text frame as UTF-8.".into()).await;
                            };
                            delivery.observe(|| WebSocketActivity::FrameReceived { opcode, payload: bytes.clone() });
                            if deliver_message {
                                delivery.send(WsEvent::Text(text.to_owned()));
                            }
                        }
                    }
                } else {
                    let bytes = match payload {
                        Payload::Owned(vec) => Bytes::from(vec),
                        Payload::Shared(bytes) => bytes,
                    };
                    delivery.observe(|| WebSocketActivity::FrameReceived { opcode, payload: bytes.clone() });
                    if deliver_message {
                        delivery.send(WsEvent::Binary(bytes));
                    }
                }
            };
            let timeout = async {
                match deadline {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                read = async {
                    if credit == Some(0) && !close_sent {
                        // At most one control frame's worth of lookahead.
                        (&mut io).take(127).read_buf(&mut inbuf).await
                    } else {
                        io.read_buf(&mut inbuf).await
                    }
                }, if read_allowed => {
                    let n = match read {
                        Ok(n) => n,
                        Err(_) => 0,
                    };
                    if n == 0 {
                        match close_received.take() {
                            Some((code, reason)) => delivery.close(close_sent, code, reason, false),
                            None => delivery.close(false, 1006, String::new(), false),
                        }
                        return;
                    }
                }
                command = rx.recv() => {
                    let Some(first_cmd) = command else {
                        // The owner dropped its handle: abort.
                        delivery.sink = None;
                        delivery.close(false, 1006, String::new(), false);
                        return;
                    };
                    // Coalesce queued outbound commands into a single write+flush batch.
                    const MAX_BATCH_BYTES: usize = 256 * 1024;
                    const MAX_BATCH_FRAMES: usize = 64;
                    outbuf.clear();
                    let mut sent_lens: Vec<usize> = Vec::new();
                    let mut observed_frames: Vec<(u8, Bytes)> = Vec::new();
                    let observe = delivery.observer.shared.observed();
                    let mut current = Some(first_cmd);
                    let mut count = 0usize;
                    while let Some(cmd) = current {
                        match cmd {
                            WsCommand::Pull => {
                                if let Some(remaining) = &mut credit {
                                    *remaining = remaining.saturating_add(1);
                                }
                            }
                            WsCommand::Close(code, reason) => {
                                if !close_sent {
                                    close_sent = true;
                                    encode_frame_into(&mut outbuf, 0x8, false, &close_payload(code, &reason));
                                    if deadline.is_none() {
                                        deadline = Some(tokio::time::Instant::now() + CLOSING_HANDSHAKE_TIMEOUT);
                                    }
                                }
                                break;
                            }
                            WsCommand::Text(text) => {
                                if !close_sent {
                                    let len = text.len();
                                    let payload = Bytes::from(text);
                                    let compressed = match deflate.as_mut() {
                                        Some(d) => d.compress(&payload).await,
                                        None => None,
                                    };
                                    match &compressed {
                                        Some(wire) => encode_frame_into(&mut outbuf, 0x1, true, wire),
                                        None => encode_frame_into(&mut outbuf, 0x1, false, &payload),
                                    }
                                    sent_lens.push(len);
                                    if observe {
                                        observed_frames.push((0x1, payload));
                                    }
                                }
                            }
                            WsCommand::Binary(bytes) => {
                                if !close_sent {
                                    let len = bytes.len();
                                    let compressed = match deflate.as_mut() {
                                        Some(d) => d.compress(&bytes).await,
                                        None => None,
                                    };
                                    match &compressed {
                                        Some(wire) => encode_frame_into(&mut outbuf, 0x2, true, wire),
                                        None => encode_frame_into(&mut outbuf, 0x2, false, &bytes),
                                    }
                                    sent_lens.push(len);
                                    if observe {
                                        observed_frames.push((0x2, bytes));
                                    }
                                }
                            }
                        }
                        count += 1;
                        if outbuf.len() >= MAX_BATCH_BYTES || count >= MAX_BATCH_FRAMES {
                            break;
                        }
                        current = rx.try_recv().ok();
                    }
                    if !outbuf.is_empty() {
                        if io.write_all(&outbuf).await.is_err() || io.flush().await.is_err() {
                            delivery.close(false, 1006, String::new(), false);
                            return;
                        }
                        outbuf.clear();
                        if outbuf.capacity() > 1 << 20 {
                            outbuf = Vec::with_capacity(8 * 1024);
                        }
                    }
                    for (opcode, payload) in observed_frames {
                        delivery.observe(|| WebSocketActivity::FrameSent { opcode, payload });
                    }
                    for len in sent_lens {
                        delivery.send(WsEvent::Sent(len));
                    }
                }
                () = timeout => {
                    match close_received.take() {
                        Some((code, reason)) => delivery.close(true, code, reason, false),
                        None => delivery.close(false, 1006, String::new(), false),
                    }
                    let _ = io.shutdown().await;
                    return;
                }
            }
        }
    }

    /// "Fail the WebSocket connection".
    async fn ws_fail(
        &self,
        io: &mut TokioIo<hyper::upgrade::Upgraded>,
        delivery: &mut Delivery,
        close_sent: bool,
        code: u16,
        message: String,
    ) {
        if !close_sent {
            let mut outbuf = Vec::with_capacity(16);
            let _ = write_frame(io, &mut outbuf, 0x8, false, &close_payload(Some(code), "")).await;
        }
        let _ = io.shutdown().await;
        delivery.fail(message);
    }
}

async fn write_frame(
    io: &mut TokioIo<hyper::upgrade::Upgraded>,
    outbuf: &mut Vec<u8>,
    opcode: u8,
    rsv1: bool,
    payload: &[u8],
) -> std::io::Result<()> {
    outbuf.clear();
    encode_frame_into(outbuf, opcode, rsv1, payload);
    io.write_all(outbuf).await?;
    io.flush().await
}

/// A successful opening handshake.
struct Opened {
    io: TokioIo<hyper::upgrade::Upgraded>,
    protocol: String,
    /// `WebSocket.extensions`.
    extensions: String,
    headers: HeaderMap,
    /// permessage-deflate state, when negotiated.
    deflate: Option<Box<Deflate>>,
}

/// Resolves when the owner drops its handle (commands sent while the
/// connection opens wait in the channel).
async fn wait_for_drop(rx: &mut mpsc::UnboundedReceiver<WsCommand>) {
    // Commands cannot arrive before `Open` (the owner sends only once open,
    // except Close, which it turns into a drop while connecting).
    while rx.recv().await.is_some() {}
}

#[cfg(test)]
pub(crate) fn bench_encode_frame(opcode: u8, rsv1: bool, payload: &[u8]) -> Vec<u8> {
    encode_frame(opcode, rsv1, payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_key_matches_rfc_example() {
        assert_eq!(accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[test]
    fn frames_round_trip_and_violations_are_reported() {
        let encoded = encode_frame(0x1, false, b"hello");
        assert_eq!(encoded[0], 0x81);
        assert_eq!(encoded[1], 0x80 | 5);
        // Server frames are unmasked.
        let mut buf = BytesMut::from(&[0x81u8, 3, b'a', b'b', b'c'][..]);
        let frame = parse_frame(&mut buf, 100, false).ok().flatten().unwrap();
        assert!(frame.fin);
        assert_eq!(frame.opcode, 1);
        assert_eq!(&frame.payload[..], b"abc");
        assert!(buf.is_empty());
        let mut partial = BytesMut::from(&[0x82u8, 126, 0x01][..]);
        assert!(parse_frame(&mut partial, 1000, false).ok().unwrap().is_none());
        let mut masked = BytesMut::from(&[0x81u8, 0x81, 0, 0, 0, 0, b'a'][..]);
        assert!(matches!(parse_frame(&mut masked, 100, false), Err(Violation(1002, _))));
        let mut rsv = BytesMut::from(&[0xC1u8, 0][..]);
        assert!(matches!(parse_frame(&mut rsv, 100, false), Err(Violation(1002, _))));
        // With permessage-deflate RSV1 is allowed, RSV2 and RSV3 are not.
        let mut rsv = BytesMut::from(&[0xC1u8, 0][..]);
        assert!(parse_frame(&mut rsv, 100, true).ok().flatten().unwrap().rsv1);
        let mut rsv = BytesMut::from(&[0xE1u8, 0][..]);
        assert!(matches!(parse_frame(&mut rsv, 100, true), Err(Violation(1002, _))));
        assert_eq!(encode_frame(0x2, true, b"")[0], 0xC2);
        let mut fragmented_ping = BytesMut::from(&[0x09u8, 0][..]);
        assert!(matches!(parse_frame(&mut fragmented_ping, 100, false), Err(Violation(1002, _))));
        let mut big = BytesMut::from(&[0x82u8, 126, 0x01, 0x00][..]);
        assert!(matches!(parse_frame(&mut big, 100, false), Err(Violation(1009, _))));
    }

    #[test]
    fn close_codes_and_bad_ports_follow_chromium_and_fetch() {
        assert!(valid_close_code(1000) && valid_close_code(1011) && valid_close_code(3000) && valid_close_code(4999));
        assert!(
            !valid_close_code(999) && !valid_close_code(1006) && !valid_close_code(1015) && !valid_close_code(5000)
        );
        assert!(is_bad_port(6667) && is_bad_port(10080) && is_bad_port(0) && !is_bad_port(8080) && !is_bad_port(443));
    }
}
