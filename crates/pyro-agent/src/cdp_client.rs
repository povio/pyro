//! Async CDP JSON-RPC client supporting both:
//! - **Local in-process transport** (`CdpClient::connect_local`): drives
//!   `pyro_cdp::target::Browser<EngineHost>` directly on a dedicated browser
//!   thread via in-memory queues + `LoopHandle` wakeup (zero TCP, zero HTTP
//!   upgrade, zero RFC 6455 framing/masking).
//! - **Remote WebSocket transport** (`CdpClient::connect`): minimal RFC 6455
//!   client over `tokio::net::TcpStream` for `--ws <url>` / `http://host:port`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use pyro_cdp::engine::{DialogPump, EngineHost, PumpStep};
use pyro_cdp::outbox::{Outbound, Outbox, DEFAULT_OUTBOUND_BUDGET};
use pyro_cdp::target::Browser;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::TcpStream;
use tokio::sync::{broadcast, oneshot};
use url::Url;

/// Stack size for the dedicated browser thread (matching `pyro serve`'s 8 MB).
const BROWSER_STACK_BYTES: usize = 8 * 1024 * 1024;

/// A CDP event received from the server.
#[derive(Debug, Clone)]
pub struct CdpEvent {
    pub method: String,
    pub params: Value,
    pub session_id: Option<String>,
}

type PendingEntry = (u64, oneshot::Sender<Result<Value, String>>);
type PendingTable = Arc<Mutex<Vec<PendingEntry>>>;

struct WsWriter {
    half: OwnedWriteHalf,
    frame_buf: Vec<u8>,
    rng_state: u64,
}

struct LocalInbound {
    queue: Mutex<VecDeque<String>>,
    cond: Condvar,
    has_cmd: AtomicBool,
    closed: AtomicBool,
}

struct LocalBridge {
    inbound: Arc<LocalInbound>,
    loop_handle: pyro_runtime::LoopHandle<pyro_browser::Browser>,
}

impl Drop for LocalBridge {
    fn drop(&mut self) {
        self.inbound.closed.store(true, Ordering::Release);
        self.inbound.cond.notify_all();
        let _ = self.loop_handle.post(|_| {});
    }
}

#[derive(Clone)]
enum Transport {
    Local(Arc<LocalBridge>),
    WebSocket(Arc<tokio::sync::Mutex<WsWriter>>),
}

/// Async handle to a CDP connection (either direct in-process or WebSocket).
#[derive(Clone)]
pub struct CdpClient {
    next_id: Arc<AtomicU64>,
    transport: Transport,
    pending: PendingTable,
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

#[derive(Deserialize)]
struct CdpEnvelope<'a> {
    id: Option<u64>,
    #[serde(borrow)]
    method: Option<&'a str>,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
    #[serde(borrow)]
    error: Option<&'a RawValue>,
    #[serde(borrow)]
    params: Option<&'a RawValue>,
    #[serde(rename = "sessionId", borrow)]
    session_id: Option<&'a str>,
}

#[derive(Deserialize)]
struct CdpErrorObj<'a> {
    #[serde(borrow)]
    message: Option<&'a str>,
}

#[inline]
fn take_pending(pending: &PendingTable, id: u64) -> Option<oneshot::Sender<Result<Value, String>>> {
    let mut vec = pending.lock().ok()?;
    let pos = vec.iter().position(|(k, _)| *k == id)?;
    Some(vec.swap_remove(pos).1)
}

#[inline]
fn fail_all_pending(pending: &PendingTable) {
    if let Ok(mut vec) = pending.lock() {
        for (_, waiter) in vec.drain(..) {
            let _ = waiter.send(Err("CDP connection closed".into()));
        }
    }
}

/// Strip the unmasked server WebSocket frame header (2, 4, or 10 bytes) produced by `Outbox`.
#[inline]
fn unwrap_server_ws_frame(frame: &[u8]) -> &[u8] {
    if frame.len() < 2 {
        return &[];
    }
    let len_byte = frame[1] & 0x7F;
    let hdr = match len_byte {
        126 => 4,
        127 => 10,
        _ => 2,
    };
    if frame.len() >= hdr {
        &frame[hdr..]
    } else {
        &[]
    }
}

impl CdpClient {
    /// Start an in-process `pyro-cdp` `Browser<EngineHost>` on a dedicated browser
    /// thread and talk to it directly over memory queues (no TCP, no WebSocket).
    pub fn connect_local() -> Result<Self, String> {
        let pending: PendingTable = Arc::new(Mutex::new(Vec::with_capacity(8)));
        let (events, _) = broadcast::channel::<CdpEvent>(1024);
        let inbound = Arc::new(LocalInbound {
            queue: Mutex::new(VecDeque::with_capacity(16)),
            cond: Condvar::new(),
            has_cmd: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        });

        let (ready_tx, ready_rx) =
            std::sync::mpsc::sync_channel::<Result<pyro_runtime::LoopHandle<pyro_browser::Browser>, String>>(1);

        let inbound_bg = inbound.clone();
        let pending_bg = pending.clone();
        let events_bg = events.clone();

        std::thread::Builder::new()
            .name("pyro-agent-browser".into())
            .stack_size(BROWSER_STACK_BYTES)
            .spawn(move || {
                let (outbox, mut rx) = Outbox::channel(DEFAULT_OUTBOUND_BUDGET);
                let host = match EngineHost::new(outbox.clone()) {
                    Ok(h) => h,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("init local EngineHost: {}", e.message)));
                        return;
                    }
                };
                let loop_handle = host.thread.handle();
                let wake_handle = loop_handle.clone();
                outbox.set_waker(Box::new(move || {
                    let _ = wake_handle.post(|_| {});
                }));

                // Install a DialogPump so blocking JS dialogs can be answered via
                // `Page.handleJavaScriptDialog` on the same in-process queue.
                let held_after_dialog = std::rc::Rc::new(std::cell::RefCell::new(VecDeque::<String>::new()));
                {
                    let inbound_dlg = inbound_bg.clone();
                    let held_dlg = held_after_dialog.clone();
                    let pump: DialogPump = std::rc::Rc::new(move |take: &mut dyn FnMut(&str) -> PumpStep| {
                        loop {
                            let msg = {
                                let mut q = inbound_dlg.queue.lock().unwrap_or_else(|e| e.into_inner());
                                loop {
                                    if let Some(m) = q.pop_front() {
                                        if q.is_empty() {
                                            inbound_dlg.has_cmd.store(false, Ordering::Release);
                                        }
                                        break Some(m);
                                    }
                                    if inbound_dlg.closed.load(Ordering::Acquire) {
                                        break None;
                                    }
                                    q = inbound_dlg.cond.wait(q).unwrap_or_else(|e| e.into_inner());
                                }
                            };
                            let Some(msg) = msg else {
                                return false;
                            };
                            let step = take(&msg);
                            if step.hold {
                                held_dlg.borrow_mut().push_back(msg);
                            }
                            if step.done {
                                return true;
                            }
                        }
                    });
                    host.set_dialog_pump(Some(pump));
                }

                let mut browser = Browser::new(host);
                let _ = ready_tx.send(Ok(loop_handle));

                let mut sink = outbox.clone();
                let mut local_cmds: VecDeque<String> = VecDeque::with_capacity(8);

                loop {
                    // Drain any commands held during a dialog first, then inbound queue.
                    if !held_after_dialog.borrow().is_empty() {
                        local_cmds.extend(held_after_dialog.borrow_mut().drain(..));
                    }
                    if inbound_bg.has_cmd.load(Ordering::Acquire) {
                        let mut q = inbound_bg.queue.lock().unwrap_or_else(|e| e.into_inner());
                        local_cmds.extend(q.drain(..));
                        inbound_bg.has_cmd.store(false, Ordering::Release);
                    }

                    while let Some(text) = local_cmds.pop_front() {
                        browser.handle_text(&text, &mut sink);
                        browser.host_mut().flush();
                        browser.adopt_popups(&mut sink);
                        drain_outbox(&mut rx, &pending_bg, &events_bg);
                    }

                    // Flush any async completions (renders, timers, network).
                    browser.host_mut().flush();
                    browser.adopt_popups(&mut sink);
                    drain_outbox(&mut rx, &pending_bg, &events_bg);

                    if inbound_bg.closed.load(Ordering::Acquire) {
                        break;
                    }
                    if inbound_bg.has_cmd.load(Ordering::Acquire) {
                        continue;
                    }

                    browser.host_mut().run_until_work(
                        Some(Instant::now() + Duration::from_millis(200)),
                        || {
                            inbound_bg.has_cmd.load(Ordering::Acquire)
                                || inbound_bg.closed.load(Ordering::Acquire)
                        },
                    );
                }

                browser.shutdown();
                fail_all_pending(&pending_bg);
            })
            .map_err(|e| format!("spawn local browser thread: {e}"))?;

        let loop_handle = ready_rx
            .recv()
            .map_err(|_| "local browser thread exited during startup".to_string())??;

        Ok(Self {
            next_id: Arc::new(AtomicU64::new(1)),
            transport: Transport::Local(Arc::new(LocalBridge {
                inbound,
                loop_handle,
            })),
            pending,
            events,
        })
    }

    /// Connect to a `ws://...` URL, or resolve `http://host:port` via `/json/version`.
    pub async fn connect(endpoint: &str) -> Result<Self, String> {
        let ws_url = if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
            discover_ws_url(endpoint).await?
        } else {
            endpoint.to_string()
        };
        let url = Url::parse(&ws_url).map_err(|e| format!("invalid ws URL '{ws_url}': {e}"))?;
        if url.scheme() != "ws" {
            return Err(format!(
                "unsupported WebSocket scheme '{}': only ws:// is supported",
                url.scheme()
            ));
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

        let (read_half, write_half) = stream.into_split();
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
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader
                .read_line(&mut line)
                .await
                .map_err(|e| format!("ws handshake header read: {e}"))?;
            if n == 0 || line == "\r\n" || line == "\n" {
                break;
            }
        }

        let mut seed_bytes = [0u8; 8];
        let _ = getrandom::fill(&mut seed_bytes);
        let rng_state = u64::from_ne_bytes(seed_bytes) | 1;

        let writer = Arc::new(tokio::sync::Mutex::new(WsWriter {
            half: write_half,
            frame_buf: Vec::with_capacity(4096),
            rng_state,
        }));
        let pending: PendingTable = Arc::new(Mutex::new(Vec::with_capacity(8)));
        let (events, _) = broadcast::channel::<CdpEvent>(1024);

        // Reader task: decodes server frames and dispatches replies/events directly.
        let pending_r = pending.clone();
        let events_r = events.clone();
        let writer_r = writer.clone();
        tokio::spawn(async move {
            let mut payload_buf: Vec<u8> = Vec::with_capacity(4096);
            let mut frag_buf: Vec<u8> = Vec::new();
            let mut in_frag = false;
            while let Ok(Some((fin, opcode))) = read_server_frame(&mut reader, &mut payload_buf).await {
                match opcode {
                    0x8 => break, // Close
                    0x9 => {
                        let mut w = writer_r.lock().await;
                        let WsWriter { half, frame_buf, rng_state } = &mut *w;
                        let _ = write_client_frame_slice(half, frame_buf, rng_state, 0xA, &payload_buf).await;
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
            fail_all_pending(&pending_r);
        });

        Ok(Self {
            next_id: Arc::new(AtomicU64::new(1)),
            transport: Transport::WebSocket(writer),
            pending,
            events,
        })
    }

    #[inline]
    pub fn is_local(&self) -> bool {
        matches!(self.transport, Transport::Local(_))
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
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .map_err(|_| "CDP pending lock poisoned".to_string())?
            .push((id, tx));

        match &self.transport {
            Transport::Local(bridge) => {
                let text = serde_json::to_string(&req).map_err(|e| format!("serialize CDP: {e}"))?;
                {
                    let mut q = bridge.inbound.queue.lock().unwrap_or_else(|e| e.into_inner());
                    q.push_back(text);
                    bridge.inbound.has_cmd.store(true, Ordering::Release);
                    bridge.inbound.cond.notify_one();
                }
                if bridge.loop_handle.post(|_| {}).is_err() {
                    let _ = take_pending(&self.pending, id);
                    return Err("CDP connection closed".into());
                }
            }
            Transport::WebSocket(writer) => {
                let mut w = writer.lock().await;
                let WsWriter { half, frame_buf, rng_state } = &mut *w;
                // Reserve 14 bytes of headroom so we serialize JSON directly into
                // `frame_buf` and prepend the 6/8/14-byte RFC 6455 header in-place
                // with zero payload copy or per-message Vec allocation.
                frame_buf.clear();
                frame_buf.resize(14, 0);
                if let Err(e) = serde_json::to_writer(&mut *frame_buf, &req) {
                    let _ = take_pending(&self.pending, id);
                    return Err(format!("serialize CDP: {e}"));
                }
                let payload_len = frame_buf.len() - 14;
                let mask = next_mask(rng_state);
                let start = write_ws_header_before(frame_buf, 0x1, payload_len, mask);
                xor_mask_in_place(&mut frame_buf[14..], mask);
                if half.write_all(&frame_buf[start..]).await.is_err() {
                    let _ = take_pending(&self.pending, id);
                    return Err("CDP connection closed".into());
                }
            }
        }

        rx.await.map_err(|_| "CDP connection closed".to_string())?
    }
}

fn drain_outbox(
    rx: &mut pyro_cdp::outbox::OutboundRx,
    pending: &PendingTable,
    events: &broadcast::Sender<CdpEvent>,
) {
    while let Some(item) = rx.try_recv() {
        match item {
            Outbound::Frame(frame) => {
                let payload = unwrap_server_ws_frame(frame.as_ref());
                if !payload.is_empty() {
                    dispatch_cdp_message(payload, pending, events);
                }
            }
            Outbound::Exceeded => {
                fail_all_pending(pending);
                break;
            }
        }
    }
}

fn dispatch_cdp_message(
    payload: &[u8],
    pending: &PendingTable,
    events: &broadcast::Sender<CdpEvent>,
) {
    let Ok(env) = serde_json::from_slice::<CdpEnvelope<'_>>(payload) else {
        return;
    };
    if let Some(id) = env.id {
        if let Some(waiter) = take_pending(pending, id) {
            if let Some(err_raw) = env.error {
                let msg = serde_json::from_str::<CdpErrorObj<'_>>(err_raw.get())
                    .ok()
                    .and_then(|e| e.message)
                    .unwrap_or("CDP error")
                    .to_string();
                let _ = waiter.send(Err(msg));
            } else {
                let result = env
                    .result
                    .and_then(|r| serde_json::from_str::<Value>(r.get()).ok())
                    .unwrap_or(Value::Null);
                let _ = waiter.send(Ok(result));
            }
        }
    } else if let Some(method) = env.method {
        if events.receiver_count() == 0 {
            return;
        }
        let params = env
            .params
            .and_then(|p| serde_json::from_str::<Value>(p.get()).ok())
            .unwrap_or(Value::Null);
        let ev = CdpEvent {
            method: method.to_string(),
            params,
            session_id: env.session_id.map(str::to_string),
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

/// Write a masked RFC 6455 client header immediately before index 14 of `frame_buf`,
/// returning the starting byte offset of the frame.
#[inline]
fn write_ws_header_before(frame_buf: &mut [u8], opcode: u8, len: usize, mask: [u8; 4]) -> usize {
    let b0 = 0x80 | (opcode & 0x0F);
    if len < 126 {
        let start = 14 - 6;
        frame_buf[start] = b0;
        frame_buf[start + 1] = 0x80 | (len as u8);
        frame_buf[start + 2..start + 6].copy_from_slice(&mask);
        start
    } else if len <= 0xFFFF {
        let start = 14 - 8;
        frame_buf[start] = b0;
        frame_buf[start + 1] = 0x80 | 126;
        frame_buf[start + 2..start + 4].copy_from_slice(&(len as u16).to_be_bytes());
        frame_buf[start + 4..start + 8].copy_from_slice(&mask);
        start
    } else {
        frame_buf[0] = b0;
        frame_buf[1] = 0x80 | 127;
        frame_buf[2..10].copy_from_slice(&(len as u64).to_be_bytes());
        frame_buf[10..14].copy_from_slice(&mask);
        0
    }
}

async fn write_client_frame_slice<W: AsyncWriteExt + Unpin>(
    w: &mut W,
    frame_buf: &mut Vec<u8>,
    rng_state: &mut u64,
    opcode: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let mask = next_mask(rng_state);
    frame_buf.clear();
    frame_buf.resize(14, 0);
    frame_buf.extend_from_slice(payload);
    let start = write_ws_header_before(frame_buf, opcode, payload.len(), mask);
    xor_mask_in_place(&mut frame_buf[14..], mask);
    w.write_all(&frame_buf[start..]).await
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
