//! Minimal async RFC 6455 WebSocket + CDP JSON-RPC client over `tokio::net::TcpStream`.
//!
//! Used by the `pyro-agent` daemon to talk both to its in-process `pyro-cdp`
//! loopback server (`ws://127.0.0.1:<port>/`) and to remote `--ws <url>`
//! endpoints (`ws://...` or `http://host:port` via `/json/version`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc, oneshot};
use url::Url;

/// A CDP event received from the server.
#[derive(Debug, Clone)]
pub struct CdpEvent {
    pub method: String,
    pub params: Value,
    pub session_id: Option<String>,
}

/// Async handle to a CDP WebSocket connection.
#[derive(Clone)]
pub struct CdpClient {
    next_id: Arc<AtomicU64>,
    tx: mpsc::UnboundedSender<Vec<u8>>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>,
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
        let mut reader = BufReader::new(read_half);

        // Read HTTP status line + headers until empty line.
        let mut status_line = String::new();
        reader
            .read_line(&mut status_line)
            .await
            .map_err(|e| format!("ws handshake read: {e}"))?;
        if !status_line.contains("101") {
            return Err(format!("ws upgrade rejected: {}", status_line.trim()));
        }
        loop {
            let mut line = String::new();
            let n = reader
                .read_line(&mut line)
                .await
                .map_err(|e| format!("ws handshake header read: {e}"))?;
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
        }

        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (pong_tx, mut pong_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (events, _) = broadcast::channel::<CdpEvent>(1024);

        // Writer task: sends masked RFC 6455 text/pong frames using a reusable buffer.
        tokio::spawn(async move {
            let mut frame_buf: Vec<u8> = Vec::with_capacity(4096);
            let mut seed_bytes = [0u8; 8];
            let _ = getrandom::fill(&mut seed_bytes);
            let mut rng_state = u64::from_ne_bytes(seed_bytes) | 1;
            loop {
                tokio::select! {
                    Some(text) = rx.recv() => {
                        if write_client_frame(&mut write_half, &mut frame_buf, &mut rng_state, 0x1, &text).await.is_err() {
                            break;
                        }
                    }
                    Some(payload) = pong_rx.recv() => {
                        if write_client_frame(&mut write_half, &mut frame_buf, &mut rng_state, 0xA, &payload).await.is_err() {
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
        tokio::spawn(async move {
            let mut payload_buf: Vec<u8> = Vec::with_capacity(4096);
            let mut frag_buf: Vec<u8> = Vec::new();
            let mut in_frag = false;
            while let Ok(Some((fin, opcode))) = read_server_frame(&mut reader, &mut payload_buf).await {
                match opcode {
                    0x8 => break, // Close
                    0x9 => {
                        let _ = pong_tx.send(payload_buf.clone());
                        continue;
                    }
                    0xA => continue, // Pong
                    0x1 | 0x2 => {
                        if fin {
                            dispatch_cdp_message(&payload_buf, &pending_r, &events_r);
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
                            let msg = std::mem::take(&mut frag_buf);
                            dispatch_cdp_message(&msg, &pending_r, &events_r);
                        }
                    }
                    _ => {}
                }
            }
            // Fail any in-flight waiters on disconnect.
            if let Ok(mut map) = pending_r.lock() {
                for (_, waiter) in map.drain() {
                    let _ = waiter.send(Err("CDP connection closed".into()));
                }
            }
        });

        Ok(Self {
            next_id: Arc::new(AtomicU64::new(1)),
            tx,
            pending,
            events,
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CdpEvent> {
        self.events.subscribe()
    }

    /// Send a CDP command and await its `result` object.
    pub async fn send(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = CdpRequest {
            id,
            method,
            params,
            session_id,
        };
        let raw = serde_json::to_vec(&req).map_err(|e| format!("serialize CDP: {e}"))?;
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .map_err(|_| "CDP pending lock poisoned".to_string())?
            .insert(id, tx);
        if self.tx.send(raw).is_err() {
            if let Ok(mut map) = self.pending.lock() {
                map.remove(&id);
            }
            return Err("CDP connection closed".into());
        }
        rx.await.map_err(|_| "CDP connection closed".to_string())?
    }
}

fn dispatch_cdp_message(
    payload: &[u8],
    pending: &Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>,
    events: &broadcast::Sender<CdpEvent>,
) {
    let Ok(mut val) = serde_json::from_slice::<Value>(payload) else {
        return;
    };
    if let Some(id) = val.get("id").and_then(Value::as_u64) {
        let waiter = pending.lock().ok().and_then(|mut m| m.remove(&id));
        if let Some(waiter) = waiter {
            if let Some(err) = val.get("error") {
                let msg = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("CDP error")
                    .to_string();
                let _ = waiter.send(Err(msg));
            } else {
                let result = val
                    .as_object_mut()
                    .and_then(|o| o.remove("result"))
                    .unwrap_or(Value::Null);
                let _ = waiter.send(Ok(result));
            }
        }
    } else if let Some(method) = val.get("method").and_then(Value::as_str) {
        let method = method.to_string();
        let obj = val.as_object_mut();
        let (params, session_id) = match obj {
            Some(o) => (
                o.remove("params").unwrap_or(Value::Null),
                o.remove("sessionId").and_then(|v| match v {
                    Value::String(s) => Some(s),
                    _ => None,
                }),
            ),
            None => (Value::Null, None),
        };
        let ev = CdpEvent {
            method,
            params,
            session_id,
        };
        let _ = events.send(ev);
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
fn next_mask(state: &mut u64) -> [u8; 4] {
    *state = state.wrapping_add(0x9e3779b97f4a7c15);
    let mut z = *state;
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

async fn write_client_frame<W: AsyncWriteExt + Unpin>(
    w: &mut W,
    frame_buf: &mut Vec<u8>,
    rng_state: &mut u64,
    opcode: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let mask = next_mask(rng_state);
    let len = payload.len();
    frame_buf.clear();
    frame_buf.reserve(14 + len);
    frame_buf.push(0x80 | (opcode & 0x0F));
    if len < 126 {
        frame_buf.push(0x80 | (len as u8));
    } else if len <= 0xFFFF {
        frame_buf.push(0x80 | 126);
        frame_buf.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame_buf.push(0x80 | 127);
        frame_buf.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame_buf.extend_from_slice(&mask);
    let payload_start = frame_buf.len();
    frame_buf.extend_from_slice(payload);
    xor_mask_in_place(&mut frame_buf[payload_start..], mask);
    w.write_all(frame_buf).await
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
