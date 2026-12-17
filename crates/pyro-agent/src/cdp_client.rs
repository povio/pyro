//! Minimal async RFC 6455 WebSocket + CDP JSON-RPC client over `tokio::net::TcpStream`.
//!
//! Used by the `pyro-agent` daemon to talk both to its in-process `pyro-cdp`
//! loopback server (`ws://127.0.0.1:<port>/`) and to remote `--ws <url>`
//! endpoints (`ws://...` or `http://host:port` via `/json/version`).

use std::borrow::Cow;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc, oneshot};
use url::Url;

const MAX_RETAINED_BUF: usize = 256 * 1024;
const SHRINK_BUF_TO: usize = 64 * 1024;
const FRAME_HEADER_SLACK: usize = 14;

/// A CDP event received from the server.
#[derive(Debug, Clone)]
pub struct CdpEvent {
    pub method: String,
    pub params: Value,
    pub session_id: Option<String>,
}

type PendingWaiter = oneshot::Sender<Result<Value, String>>;
type PendingList = Vec<(u64, PendingWaiter)>;

/// Pre-framed masked RFC 6455 message: valid bytes are `&buf[start..]`.
struct OutboundFrame {
    buf: Vec<u8>,
    start: usize,
}

/// Async handle to a CDP WebSocket connection.
#[derive(Clone)]
pub struct CdpClient {
    next_id: Arc<AtomicU64>,
    rng_state: Arc<AtomicU64>,
    tx: mpsc::UnboundedSender<OutboundFrame>,
    pending: Arc<Mutex<PendingList>>,
    events: broadcast::Sender<CdpEvent>,
}

#[derive(Serialize)]
struct CdpRequest<'a> {
    id: u64,
    method: &'a str,
    params: Value,
    #[serde(skip_serializing_if = "Option::is_none", rename = "sessionId")]
    session_id: Option<&'a str>,
}

impl CdpClient {
    /// Connect to a `ws://...` URL, or resolve `http://host:port` via `/json/version`.
    pub async fn connect(endpoint: &str) -> Result<Self, String> {
        Self::connect_with_filter(endpoint, None).await
    }

    /// Connect with an optional event method filter. Events for which `filter(method)`
    /// returns `false` skip `params` JSON parsing and broadcast delivery.
    pub async fn connect_with_filter(
        endpoint: &str,
        event_filter: Option<fn(&str) -> bool>,
    ) -> Result<Self, String> {
        let ws_url = if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
            discover_ws_url(endpoint).await?
        } else {
            endpoint.to_string()
        };
        let url = Url::parse(&ws_url).map_err(|e| format!("invalid ws URL '{ws_url}': {e}"))?;
        if url.scheme() != "ws" {
            return Err(format!("unsupported WebSocket scheme '{}': only ws:// is supported", url.scheme()));
        }
        let host = url.host_str().ok_or_else(|| format!("ws URL '{ws_url}' has no host"))?;
        let port = url.port().unwrap_or(80);
        let path = match url.query() {
            Some(q) => format!("{}?{q}", url.path()),
            None => {
                if url.path().is_empty() {
                    "/".to_string()
                } else {
                    url.path().to_string()
                }
            }
        };

        let mut stream = TcpStream::connect((host, port))
            .await
            .map_err(|e| format!("connect {host}:{port}: {e}"))?;
        let _ = stream.set_nodelay(true);

        // RFC 6455 client opening handshake.
        let mut key_bytes = [0u8; 16];
        getrandom::fill(&mut key_bytes).map_err(|e| format!("rng failed: {e}"))?;
        let key = base64::engine::general_purpose::STANDARD.encode(key_bytes);
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| format!("ws handshake write: {e}"))?;

        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::with_capacity(64 * 1024, read_half);

        // Read HTTP status line + headers until empty line.
        let mut status_line = String::new();
        reader
            .read_line(&mut status_line)
            .await
            .map_err(|e| format!("ws handshake read: {e}"))?;
        if !status_line.contains("101") {
            return Err(format!("ws upgrade rejected: {}", status_line.trim()));
        }
        let mut hdr_line = String::new();
        loop {
            hdr_line.clear();
            let n = reader
                .read_line(&mut hdr_line)
                .await
                .map_err(|e| format!("ws handshake header read: {e}"))?;
            if n == 0 || hdr_line == "\r\n" || hdr_line == "\n" {
                break;
            }
        }

        let mut seed_bytes = [0u8; 8];
        let _ = getrandom::fill(&mut seed_bytes);
        let rng_state = Arc::new(AtomicU64::new(u64::from_ne_bytes(seed_bytes) | 1));

        let (tx, mut rx) = mpsc::unbounded_channel::<OutboundFrame>();
        let (pong_tx, mut pong_rx) = mpsc::unbounded_channel::<OutboundFrame>();
        let pending: Arc<Mutex<PendingList>> = Arc::new(Mutex::new(Vec::with_capacity(8)));
        let (events, _) = broadcast::channel::<CdpEvent>(1024);

        // Writer task: writes pre-framed messages directly with zero copy for single frames,
        // and coalesces queued pipelined frames into one write syscall.
        tokio::spawn(async move {
            let mut coalesce_buf: Vec<u8> = Vec::new();
            loop {
                tokio::select! {
                    Some(first) = rx.recv() => {
                        match rx.try_recv() {
                            Err(_) => {
                                if write_half.write_all(&first.buf[first.start..]).await.is_err() {
                                    break;
                                }
                            }
                            Ok(second) => {
                                coalesce_buf.clear();
                                coalesce_buf.extend_from_slice(&first.buf[first.start..]);
                                coalesce_buf.extend_from_slice(&second.buf[second.start..]);
                                while coalesce_buf.len() < 64 * 1024 {
                                    match rx.try_recv() {
                                        Ok(next) => coalesce_buf.extend_from_slice(&next.buf[next.start..]),
                                        Err(_) => break,
                                    }
                                }
                                if write_half.write_all(&coalesce_buf).await.is_err() {
                                    break;
                                }
                                if coalesce_buf.capacity() > MAX_RETAINED_BUF {
                                    coalesce_buf = Vec::new();
                                }
                            }
                        }
                    }
                    Some(pong) = pong_rx.recv() => {
                        if write_half.write_all(&pong.buf[pong.start..]).await.is_err() {
                            break;
                        }
                    }
                    else => break,
                }
            }
        });

        // Reader task: decodes server frames and dispatches replies/events.
        let pending_r = pending.clone();
        let events_r = events.clone();
        let rng_r = rng_state.clone();
        tokio::spawn(async move {
            let mut payload_buf: Vec<u8> = Vec::with_capacity(4096);
            let mut frag_buf: Vec<u8> = Vec::new();
            let mut in_frag = false;
            while let Ok(Some((fin, opcode))) = read_server_frame(&mut reader, &mut payload_buf).await {
                match opcode {
                    0x8 => break, // Close
                    0x9 => {
                        let mask = next_mask_atomic(&rng_r);
                        let mut buf = Vec::with_capacity(FRAME_HEADER_SLACK + payload_buf.len());
                        buf.resize(FRAME_HEADER_SLACK, 0);
                        buf.extend_from_slice(&payload_buf);
                        let start = finalize_client_frame(&mut buf, 0xA, mask);
                        let _ = pong_tx.send(OutboundFrame { buf, start });
                        continue;
                    }
                    0xA => continue, // Pong
                    0x1 | 0x2 => {
                        if fin {
                            dispatch_cdp_message(&payload_buf, &pending_r, &events_r, event_filter);
                        } else {
                            frag_buf.clear();
                            frag_buf.extend_from_slice(&payload_buf);
                            in_frag = true;
                        }
                    }
                    0x0 if in_frag => {
                        frag_buf.extend_from_slice(&payload_buf);
                        if fin {
                            in_frag = false;
                            dispatch_cdp_message(&frag_buf, &pending_r, &events_r, event_filter);
                            frag_buf.clear();
                            if frag_buf.capacity() > MAX_RETAINED_BUF {
                                frag_buf.shrink_to(SHRINK_BUF_TO);
                            }
                        }
                    }
                    _ => {}
                }
                if payload_buf.capacity() > MAX_RETAINED_BUF {
                    payload_buf.clear();
                    payload_buf.shrink_to(SHRINK_BUF_TO);
                }
            }
            // Fail any in-flight waiters on disconnect.
            if let Ok(mut list) = pending_r.lock() {
                for (_, waiter) in list.drain(..) {
                    let _ = waiter.send(Err("CDP connection closed".into()));
                }
            }
        });

        Ok(Self {
            next_id: Arc::new(AtomicU64::new(1)),
            rng_state,
            tx,
            pending,
            events,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CdpEvent> {
        self.events.subscribe()
    }

    fn build_request_frame(
        &self,
        id: u64,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<OutboundFrame, String> {
        let req = CdpRequest {
            id,
            method,
            params,
            session_id,
        };
        let mut buf = Vec::with_capacity(512);
        buf.resize(FRAME_HEADER_SLACK, 0);
        serde_json::to_writer(&mut buf, &req).map_err(|e| format!("serialize CDP: {e}"))?;
        let mask = next_mask_atomic(&self.rng_state);
        let start = finalize_client_frame(&mut buf, 0x1, mask);
        Ok(OutboundFrame { buf, start })
    }

    /// Fire-and-forget CDP command (no waiter registration, no `oneshot`, no task spawn).
    pub fn send_no_reply(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<(), String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let frame = self.build_request_frame(id, method, params, session_id)?;
        self.tx
            .send(frame)
            .map_err(|_| "CDP connection closed".to_string())
    }

    /// Send a CDP command and await its `result` object.
    pub async fn send(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let frame = self.build_request_frame(id, method, params, session_id)?;
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .map_err(|_| "CDP pending lock poisoned".to_string())?
            .push((id, tx));
        if self.tx.send(frame).is_err() {
            if let Ok(mut list) = self.pending.lock() {
                if let Some(pos) = list.iter().position(|(k, _)| *k == id) {
                    list.swap_remove(pos);
                }
            }
            return Err("CDP connection closed".into());
        }
        rx.await.map_err(|_| "CDP connection closed".to_string())?
    }
}

#[derive(Deserialize)]
struct CdpErrorObj {
    message: Option<String>,
}

enum CdpIncoming {
    Reply {
        id: u64,
        result: Option<Value>,
        error: Option<CdpErrorObj>,
    },
    Event {
        method: String,
        params: Value,
        session_id: Option<String>,
    },
    Ignored,
}

struct CdpIncomingSeed {
    want_events: bool,
    event_filter: Option<fn(&str) -> bool>,
}

impl<'de> DeserializeSeed<'de> for CdpIncomingSeed {
    type Value = CdpIncoming;

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for CdpIncomingSeed {
    type Value = CdpIncoming;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a CDP JSON-RPC object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut id: Option<u64> = None;
        let mut result: Option<Value> = None;
        let mut error: Option<CdpErrorObj> = None;
        let mut method: Option<String> = None;
        let mut method_ignored = false;
        let mut params: Option<Value> = None;
        let mut session_id: Option<String> = None;

        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            match key.as_ref() {
                "id" => {
                    id = map.next_value::<Option<u64>>()?;
                }
                "result" => {
                    result = Some(map.next_value::<Value>()?);
                }
                "error" => {
                    error = map.next_value::<Option<CdpErrorObj>>()?;
                }
                "method" => {
                    if !self.want_events {
                        let _ = map.next_value::<IgnoredAny>()?;
                        method_ignored = true;
                    } else {
                        let m = map.next_value::<String>()?;
                        if self.event_filter.is_some_and(|f| !f(&m)) {
                            method_ignored = true;
                        } else {
                            method = Some(m);
                        }
                    }
                }
                "params" => {
                    if !self.want_events || method_ignored {
                        let _ = map.next_value::<IgnoredAny>()?;
                    } else {
                        params = Some(map.next_value::<Value>()?);
                    }
                }
                "sessionId" => {
                    if !self.want_events || method_ignored {
                        let _ = map.next_value::<IgnoredAny>()?;
                    } else {
                        session_id = map.next_value::<Option<String>>()?;
                    }
                }
                _ => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }

        if let Some(id) = id {
            Ok(CdpIncoming::Reply { id, result, error })
        } else if !method_ignored {
            if let Some(method) = method {
                Ok(CdpIncoming::Event {
                    method,
                    params: params.unwrap_or(Value::Null),
                    session_id,
                })
            } else {
                Ok(CdpIncoming::Ignored)
            }
        } else {
            Ok(CdpIncoming::Ignored)
        }
    }
}

fn dispatch_cdp_message(
    payload: &[u8],
    pending: &Arc<Mutex<PendingList>>,
    events: &broadcast::Sender<CdpEvent>,
    event_filter: Option<fn(&str) -> bool>,
) {
    let seed = CdpIncomingSeed {
        want_events: events.receiver_count() > 0,
        event_filter,
    };
    let mut de = serde_json::Deserializer::from_slice(payload);
    let Ok(msg) = seed.deserialize(&mut de) else {
        return;
    };
    match msg {
        CdpIncoming::Reply { id, result, error } => {
            let waiter = pending.lock().ok().and_then(|mut list| {
                let pos = list.iter().position(|(k, _)| *k == id)?;
                Some(list.swap_remove(pos).1)
            });
            if let Some(waiter) = waiter {
                if let Some(err) = error {
                    let msg = err.message.unwrap_or_else(|| "CDP error".to_string());
                    let _ = waiter.send(Err(msg));
                } else {
                    let _ = waiter.send(Ok(result.unwrap_or(Value::Null)));
                }
            }
        }
        CdpIncoming::Event {
            method,
            params,
            session_id,
        } => {
            let _ = events.send(CdpEvent {
                method,
                params,
                session_id,
            });
        }
        CdpIncoming::Ignored => {}
    }
}

async fn discover_ws_url(http_url: &str) -> Result<String, String> {
    let url = Url::parse(http_url).map_err(|e| format!("invalid URL '{http_url}': {e}"))?;
    let host = url.host_str().ok_or_else(|| format!("URL '{http_url}' has no host"))?;
    let port = url.port_or_known_default().unwrap_or(9222);
    let mut stream = TcpStream::connect((host, port))
        .await
        .map_err(|e| format!("connect {host}:{port}: {e}"))?;
    let req = format!("GET /json/version HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.map_err(|e| e.to_string())?;
    let s = String::from_utf8_lossy(&buf);
    let body = s
        .split_once("\r\n\r\n")
        .map(|(_, b)| b)
        .ok_or_else(|| "invalid HTTP response from /json/version".to_string())?;
    let json: Value = serde_json::from_str(body)
        .map_err(|e| format!("invalid JSON from /json/version: {e}"))?;
    json.get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .map(String::from)
        .ok_or_else(|| "/json/version missing webSocketDebuggerUrl".to_string())
}

#[inline]
fn next_mask_atomic(state: &AtomicU64) -> [u8; 4] {
    let mut z = state.fetch_add(0x9e3779b97f4a7c15, Ordering::Relaxed);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^= z >> 31;
    (z as u32).to_ne_bytes()
}

#[inline]
fn xor_mask_in_place(buf: &mut [u8], mask: [u8; 4]) {
    let mask8 = [
        mask[0], mask[1], mask[2], mask[3], mask[0], mask[1], mask[2], mask[3],
    ];
    let mask_u64 = u64::from_ne_bytes(mask8);
    let mut chunks = buf.chunks_exact_mut(8);
    for chunk in &mut chunks {
        let v = u64::from_ne_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]) ^ mask_u64;
        chunk.copy_from_slice(&v.to_ne_bytes());
    }
    for (i, b) in chunks.into_remainder().iter_mut().enumerate() {
        *b ^= mask[i & 3];
    }
}

/// Write the RFC 6455 client frame header into the 14-byte slack prefix of `buf`
/// (payload occupies `buf[FRAME_HEADER_SLACK..]`), mask the payload in-place,
/// and return the starting byte index of the complete frame.
#[inline]
fn finalize_client_frame(buf: &mut [u8], opcode: u8, mask: [u8; 4]) -> usize {
    let len = buf.len() - FRAME_HEADER_SLACK;
    let start = if len < 126 {
        let s = FRAME_HEADER_SLACK - 6;
        buf[s] = 0x80 | (opcode & 0x0F);
        buf[s + 1] = 0x80 | (len as u8);
        buf[s + 2..s + 6].copy_from_slice(&mask);
        s
    } else if len <= 0xFFFF {
        let s = FRAME_HEADER_SLACK - 8;
        buf[s] = 0x80 | (opcode & 0x0F);
        buf[s + 1] = 0x80 | 126;
        buf[s + 2..s + 4].copy_from_slice(&(len as u16).to_be_bytes());
        buf[s + 4..s + 8].copy_from_slice(&mask);
        s
    } else {
        let s = FRAME_HEADER_SLACK - 14;
        buf[s] = 0x80 | (opcode & 0x0F);
        buf[s + 1] = 0x80 | 127;
        buf[s + 2..s + 10].copy_from_slice(&(len as u64).to_be_bytes());
        buf[s + 10..s + 14].copy_from_slice(&mask);
        s
    };
    xor_mask_in_place(&mut buf[FRAME_HEADER_SLACK..], mask);
    start
}

async fn read_server_frame<R: AsyncReadExt + Unpin>(
    r: &mut R,
    payload: &mut Vec<u8>,
) -> std::io::Result<Option<(bool, u8)>> {
    let mut hdr = [0u8; 2];
    if let Err(e) = r.read_exact(&mut hdr).await {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            return Ok(None);
        }
        return Err(e);
    }
    let fin = (hdr[0] & 0x80) != 0;
    let opcode = hdr[0] & 0x0F;
    let masked = (hdr[1] & 0x80) != 0;
    let mut len = (hdr[1] & 0x7F) as u64;
    if len == 126 {
        let mut ext = [0u8; 2];
        r.read_exact(&mut ext).await?;
        len = u16::from_be_bytes(ext) as u64;
    } else if len == 127 {
        let mut ext = [0u8; 8];
        r.read_exact(&mut ext).await?;
        len = u64::from_be_bytes(ext);
    }
    let mask = if masked {
        let mut m = [0u8; 4];
        r.read_exact(&mut m).await?;
        Some(m)
    } else {
        None
    };
    payload.resize(len as usize, 0);
    r.read_exact(payload).await?;
    if let Some(m) = mask {
        xor_mask_in_place(payload, m);
    }
    Ok(Some((fin, opcode)))
}
