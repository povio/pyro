//! Async CDP JSON-RPC client supporting both:
//! - **Local in-process transport** (`CdpClient::connect_local` / `connect_local_with_handler`):
//!   drives `pyro_cdp::target::Browser<EngineHost>` directly on a dedicated browser thread
//!   via in-memory queues + `LoopHandle` wakeup (zero TCP, zero HTTP upgrade, zero RFC 6455
//!   framing/masking).
//! - **Remote WebSocket transport** (`CdpClient::connect` / `connect_with_handler`): minimal
//!   RFC 6455 client over `tokio::net::TcpStream` for `--ws <url>` / `http://host:port`.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use pyro_cdp::engine::{DialogPump, EngineHost, PumpStep};
use pyro_cdp::outbox::{Outbound, Outbox, DEFAULT_OUTBOUND_BUDGET};
use pyro_cdp::target::Browser;
use serde::de::{DeserializeOwned, DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc, oneshot};
use url::Url;

const MAX_RETAINED_BUF: usize = 256 * 1024;
const SHRINK_BUF_TO: usize = 64 * 1024;
const FRAME_HEADER_SLACK: usize = 14;
/// Stack size for the dedicated browser thread (matching `pyro serve`'s 8 MB).
const BROWSER_STACK_BYTES: usize = 8 * 1024 * 1024;

/// Empty JSON object `{}` for parameterless CDP methods without allocating a `Value::Object`.
#[derive(Serialize)]
pub struct EmptyParams {}

/// A CDP event received from the server.
#[derive(Debug, Clone)]
pub struct CdpEvent {
    pub method: String,
    pub params: Value,
    pub session_id: Option<String>,
}

/// Synchronous direct event callback invoked on the WebSocket reader task with borrowed
/// `(client, method, session_id, params_raw)` — avoids `serde_json::Value` DOM construction,
/// `broadcast::channel` deep-cloning, and extra Tokio task wakeups.
pub type RawEventHandler = Box<dyn Fn(&CdpClient, &str, Option<&str>, &RawValue) + Send + 'static>;

type PendingWaiter = oneshot::Sender<Result<Vec<u8>, String>>;
type PendingList = Vec<(u64, PendingWaiter)>;

/// Pre-framed masked RFC 6455 message: valid bytes are `&buf[start..]`.
struct OutboundFrame {
    buf: Vec<u8>,
    start: usize,
}

struct LocalInbound {
    queue: Mutex<VecDeque<String>>,
    cond: Condvar,
    has_cmd: AtomicBool,
    closed: AtomicBool,
}

struct LocalDropGuard {
    inbound: Arc<LocalInbound>,
    loop_handle: pyro_runtime::LoopHandle<pyro_browser::Browser>,
}

impl Drop for LocalDropGuard {
    fn drop(&mut self) {
        self.inbound.closed.store(true, Ordering::Release);
        self.inbound.cond.notify_all();
        let _ = self.loop_handle.post(|_| {});
    }
}

#[derive(Clone)]
struct LocalTransport {
    inbound: Arc<LocalInbound>,
    loop_handle: pyro_runtime::LoopHandle<pyro_browser::Browser>,
    _guard: Option<Arc<LocalDropGuard>>,
}

impl LocalTransport {
    #[inline]
    fn enqueue(&self, text: String) -> Result<(), String> {
        {
            let mut q = self.inbound.queue.lock().unwrap_or_else(|e| e.into_inner());
            if self.inbound.closed.load(Ordering::Acquire) {
                return Err("CDP connection closed".into());
            }
            q.push_back(text);
            self.inbound.has_cmd.store(true, Ordering::Release);
            self.inbound.cond.notify_one();
        }
        self.loop_handle
            .post(|_| {})
            .map_err(|_| "CDP connection closed".to_string())
    }
}

#[derive(Clone)]
struct WsTransport {
    rng_state: Arc<AtomicU64>,
    tx: mpsc::UnboundedSender<OutboundFrame>,
}

#[derive(Clone)]
enum Transport {
    Local(LocalTransport),
    WebSocket(WsTransport),
}

/// Async handle to a CDP connection (either direct in-process or WebSocket).
#[derive(Clone)]
pub struct CdpClient {
    next_id: Arc<AtomicU64>,
    transport: Transport,
    pending: Arc<Mutex<PendingList>>,
    events: broadcast::Sender<CdpEvent>,
}

#[inline]
fn take_pending(pending: &Arc<Mutex<PendingList>>, id: u64) -> Option<PendingWaiter> {
    let mut list = pending.lock().ok()?;
    let pos = list.iter().position(|(k, _)| *k == id)?;
    Some(list.swap_remove(pos).1)
}

#[inline]
fn fail_all_pending(pending: &Arc<Mutex<PendingList>>) {
    if let Ok(mut list) = pending.lock() {
        for (_, waiter) in list.drain(..) {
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

#[derive(Serialize)]
struct CdpRequest<'a, P: Serialize> {
    id: u64,
    method: &'a str,
    params: P,
    #[serde(skip_serializing_if = "Option::is_none", rename = "sessionId")]
    session_id: Option<&'a str>,
}

impl CdpClient {
    /// Start an in-process `pyro-cdp` `Browser<EngineHost>` on a dedicated browser
    /// thread and talk to it directly over memory queues (no TCP, no WebSocket).
    pub fn connect_local() -> Result<Self, String> {
        Self::connect_local_with_handler(None, None)
    }

    /// Start an in-process `pyro-cdp` `Browser<EngineHost>` with an optional event
    /// method filter and direct synchronous raw-JSON event handler.
    pub fn connect_local_with_handler(
        event_filter: Option<fn(&str) -> bool>,
        event_handler: Option<RawEventHandler>,
    ) -> Result<Self, String> {
        let next_id = Arc::new(AtomicU64::new(1));
        let pending: Arc<Mutex<PendingList>> = Arc::new(Mutex::new(Vec::with_capacity(8)));
        let (events, _) = broadcast::channel::<CdpEvent>(1024);
        let inbound = Arc::new(LocalInbound {
            queue: Mutex::new(VecDeque::with_capacity(16)),
            cond: Condvar::new(),
            has_cmd: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        });

        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<
            Result<pyro_runtime::LoopHandle<pyro_browser::Browser>, String>,
        >(1);

        let next_id_bg = next_id.clone();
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
                let held_after_dialog =
                    std::rc::Rc::new(std::cell::RefCell::new(VecDeque::<String>::new()));
                {
                    let inbound_dlg = inbound_bg.clone();
                    let held_dlg = held_after_dialog.clone();
                    let pump: DialogPump =
                        std::rc::Rc::new(move |take: &mut dyn FnMut(&str) -> PumpStep| loop {
                            let msg = {
                                let mut q =
                                    inbound_dlg.queue.lock().unwrap_or_else(|e| e.into_inner());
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
                                    q = inbound_dlg
                                        .cond
                                        .wait(q)
                                        .unwrap_or_else(|e| e.into_inner());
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
                        });
                    host.set_dialog_pump(Some(pump));
                }

                let client_bg = CdpClient {
                    next_id: next_id_bg,
                    transport: Transport::Local(LocalTransport {
                        inbound: inbound_bg.clone(),
                        loop_handle: loop_handle.clone(),
                        _guard: None,
                    }),
                    pending: pending_bg.clone(),
                    events: events_bg,
                };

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
                        drain_outbox(
                            &mut rx,
                            &client_bg,
                            event_filter,
                            event_handler.as_deref(),
                        );
                    }

                    // Flush any async completions (renders, timers, network).
                    browser.host_mut().flush();
                    browser.adopt_popups(&mut sink);
                    drain_outbox(
                        &mut rx,
                        &client_bg,
                        event_filter,
                        event_handler.as_deref(),
                    );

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

        let guard = Arc::new(LocalDropGuard {
            inbound: inbound.clone(),
            loop_handle: loop_handle.clone(),
        });

        Ok(Self {
            next_id,
            transport: Transport::Local(LocalTransport {
                inbound,
                loop_handle,
                _guard: Some(guard),
            }),
            pending,
            events,
        })
    }

    /// Returns `true` when backed by the direct in-process `Browser<EngineHost>` transport.
    #[inline]
    pub fn is_local(&self) -> bool {
        matches!(self.transport, Transport::Local(_))
    }

    /// Connect to a `ws://...` URL, or resolve `http://host:port` via `/json/version`.
    pub async fn connect(endpoint: &str) -> Result<Self, String> {
        Self::connect_with_handler(endpoint, None, None).await
    }

    /// Connect with an optional event method filter. Events for which `filter(method)`
    /// returns `false` skip `params` JSON parsing and broadcast delivery.
    pub async fn connect_with_filter(
        endpoint: &str,
        event_filter: Option<fn(&str) -> bool>,
    ) -> Result<Self, String> {
        Self::connect_with_handler(endpoint, event_filter, None).await
    }

    /// Connect with an optional event method filter and direct synchronous raw-JSON event handler.
    pub async fn connect_with_handler(
        endpoint: &str,
        event_filter: Option<fn(&str) -> bool>,
        event_handler: Option<RawEventHandler>,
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
        let (events, _) = broadcast::channel::<CdpEvent>(16_384);

        let client = Self {
            next_id: Arc::new(AtomicU64::new(1)),
            transport: Transport::WebSocket(WsTransport {
                rng_state: rng_state.clone(),
                tx,
            }),
            pending: pending.clone(),
            events: events.clone(),
        };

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
        let client_r = client.clone();
        tokio::spawn(async move {
            let mut payload_buf: Vec<u8> = Vec::with_capacity(4096);
            let mut frag_buf: Vec<u8> = Vec::new();
            let mut in_frag = false;
            while let Ok(Some((fin, opcode))) = read_server_frame(&mut reader, &mut payload_buf).await {
                match opcode {
                    0x8 => break, // Close
                    0x9 => {
                        let mask = next_mask_atomic(&rng_state);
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
                            dispatch_cdp_message(
                                &mut payload_buf,
                                &client_r,
                                event_filter,
                                event_handler.as_deref(),
                            );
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
                            dispatch_cdp_message(
                                &mut frag_buf,
                                &client_r,
                                event_filter,
                                event_handler.as_deref(),
                            );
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
            fail_all_pending(&client_r.pending);
        });

        Ok(client)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CdpEvent> {
        self.events.subscribe()
    }

    fn build_request_frame<P: Serialize>(
        rng_state: &AtomicU64,
        id: u64,
        method: &str,
        params: P,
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
        let mask = next_mask_atomic(rng_state);
        let start = finalize_client_frame(&mut buf, 0x1, mask);
        Ok(OutboundFrame { buf, start })
    }

    /// Fire-and-forget CDP command (no waiter registration, no `oneshot`, no task spawn).
    pub fn send_no_reply<P: Serialize>(
        &self,
        method: &str,
        params: P,
        session_id: Option<&str>,
    ) -> Result<(), String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        match &self.transport {
            Transport::Local(local) => {
                let req = CdpRequest {
                    id,
                    method,
                    params,
                    session_id,
                };
                let text = serde_json::to_string(&req).map_err(|e| format!("serialize CDP: {e}"))?;
                local.enqueue(text)
            }
            Transport::WebSocket(ws) => {
                let frame = Self::build_request_frame(&ws.rng_state, id, method, params, session_id)?;
                ws.tx
                    .send(frame)
                    .map_err(|_| "CDP connection closed".to_string())
            }
        }
    }

    /// Send a CDP command and await the raw JSON-RPC reply envelope bytes (zero intermediate parse/copy).
    pub async fn send_reply_bytes<P: Serialize>(
        &self,
        method: &str,
        params: P,
        session_id: Option<&str>,
    ) -> Result<Vec<u8>, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        match &self.transport {
            Transport::Local(local) => {
                let req = CdpRequest {
                    id,
                    method,
                    params,
                    session_id,
                };
                let text = serde_json::to_string(&req).map_err(|e| format!("serialize CDP: {e}"))?;
                let (tx, rx) = oneshot::channel();
                self.pending
                    .lock()
                    .map_err(|_| "CDP pending lock poisoned".to_string())?
                    .push((id, tx));
                if local.enqueue(text).is_err() {
                    let _ = take_pending(&self.pending, id);
                    return Err("CDP connection closed".into());
                }
                rx.await.map_err(|_| "CDP connection closed".to_string())?
            }
            Transport::WebSocket(ws) => {
                let frame = Self::build_request_frame(&ws.rng_state, id, method, params, session_id)?;
                let (tx, rx) = oneshot::channel();
                self.pending
                    .lock()
                    .map_err(|_| "CDP pending lock poisoned".to_string())?
                    .push((id, tx));
                if ws.tx.send(frame).is_err() {
                    let _ = take_pending(&self.pending, id);
                    return Err("CDP connection closed".into());
                }
                rx.await.map_err(|_| "CDP connection closed".to_string())?
            }
        }
    }

    /// Send a CDP command and await its raw JSON `result` without parsing into a `Value` tree.
    pub async fn send_raw<P: Serialize>(
        &self,
        method: &str,
        params: P,
        session_id: Option<&str>,
    ) -> Result<Box<RawValue>, String> {
        let bytes = self.send_reply_bytes(method, params, session_id).await?;
        Ok(decode_cdp_reply_opt::<Box<RawValue>>(&bytes, method)?
            .unwrap_or_else(|| RawValue::from_string("null".to_string()).unwrap()))
    }

    /// Send a CDP command and deserialize its `result` directly into `R` in a single pass.
    pub async fn send_typed<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: P,
        session_id: Option<&str>,
    ) -> Result<R, String> {
        let bytes = self.send_reply_bytes(method, params, session_id).await?;
        decode_cdp_reply(&bytes, method)
    }

    /// Send a CDP command and await its `result` as a dynamic `serde_json::Value` in a single pass.
    pub async fn send<P: Serialize>(
        &self,
        method: &str,
        params: P,
        session_id: Option<&str>,
    ) -> Result<Value, String> {
        let bytes = self.send_reply_bytes(method, params, session_id).await?;
        Ok(decode_cdp_reply_opt::<Value>(&bytes, method)?.unwrap_or(Value::Null))
    }
}

#[derive(Deserialize)]
struct CdpErrorObj {
    message: Option<String>,
}

#[derive(Deserialize)]
struct CdpReplyEnvelope<R> {
    result: Option<R>,
    error: Option<CdpErrorObj>,
}

/// Decode a raw CDP JSON-RPC reply envelope directly into `Option<R>` in a single pass.
pub fn decode_cdp_reply_opt<R: DeserializeOwned>(
    bytes: &[u8],
    method: &str,
) -> Result<Option<R>, String> {
    let env: CdpReplyEnvelope<R> = serde_json::from_slice(bytes)
        .map_err(|e| format!("parse CDP reply for {method}: {e}"))?;
    if let Some(err) = env.error {
        return Err(err.message.unwrap_or_else(|| "CDP error".to_string()));
    }
    Ok(env.result)
}

/// Decode a raw CDP JSON-RPC reply envelope directly into `R` in a single pass.
pub fn decode_cdp_reply<R: DeserializeOwned>(bytes: &[u8], method: &str) -> Result<R, String> {
    decode_cdp_reply_opt(bytes, method)?
        .ok_or_else(|| format!("CDP reply for {method} missing result"))
}

enum CdpIncoming<'de> {
    Reply {
        id: u64,
    },
    Event {
        method: Cow<'de, str>,
        params: Option<&'de RawValue>,
        session_id: Option<Cow<'de, str>>,
    },
    Ignored,
}

struct CdpIncomingSeed {
    want_events: bool,
    event_filter: Option<fn(&str) -> bool>,
}

impl<'de> DeserializeSeed<'de> for CdpIncomingSeed {
    type Value = CdpIncoming<'de>;

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for CdpIncomingSeed {
    type Value = CdpIncoming<'de>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a CDP JSON-RPC object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut id: Option<u64> = None;
        let mut method: Option<Cow<'de, str>> = None;
        let mut method_ignored = false;
        let mut params: Option<&'de RawValue> = None;
        let mut session_id: Option<Cow<'de, str>> = None;

        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            match key.as_ref() {
                "id" => {
                    id = map.next_value::<Option<u64>>()?;
                }
                "method" => {
                    if !self.want_events {
                        let _ = map.next_value::<IgnoredAny>()?;
                        method_ignored = true;
                    } else {
                        let m = map.next_value::<Cow<'de, str>>()?;
                        if self.event_filter.is_some_and(|f| !f(m.as_ref())) {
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
                        params = Some(map.next_value::<&'de RawValue>()?);
                    }
                }
                "sessionId" => {
                    if !self.want_events || method_ignored {
                        let _ = map.next_value::<IgnoredAny>()?;
                    } else {
                        session_id = map.next_value::<Option<Cow<'de, str>>>()?;
                    }
                }
                _ => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }

        if let Some(id) = id {
            Ok(CdpIncoming::Reply { id })
        } else if !method_ignored {
            if let Some(method) = method {
                Ok(CdpIncoming::Event {
                    method,
                    params,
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

/// Fast-path O(1) prefix peek for standard JSON-RPC replies `{"id":<u64>,...}`.
#[inline]
fn peek_leading_reply_id(data: &[u8]) -> Option<u64> {
    let mut i = 0;
    let len = data.len();
    while i < len && matches!(data[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    if i >= len || data[i] != b'{' {
        return None;
    }
    i += 1;
    while i < len && matches!(data[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    if i + 4 > len || &data[i..i + 4] != b"\"id\"" {
        return None;
    }
    i += 4;
    while i < len && matches!(data[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    if i >= len || data[i] != b':' {
        return None;
    }
    i += 1;
    while i < len && matches!(data[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    let start = i;
    let mut id: u64 = 0;
    while i < len && data[i].is_ascii_digit() {
        id = id.checked_mul(10)?.checked_add((data[i] - b'0') as u64)?;
        i += 1;
    }
    if i == start || i >= len {
        return None;
    }
    if !matches!(data[i], b',' | b'}' | b' ' | b'\t' | b'\r' | b'\n') {
        return None;
    }
    Some(id)
}

/// Fast-path O(1) prefix peek for standard CDP events `{"method":"<ascii>",...}`.
#[inline]
fn peek_leading_event_method(data: &[u8]) -> Option<&str> {
    let mut i = 0;
    let len = data.len();
    while i < len && matches!(data[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    if i >= len || data[i] != b'{' {
        return None;
    }
    i += 1;
    while i < len && matches!(data[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    if i + 8 > len || &data[i..i + 8] != b"\"method\"" {
        return None;
    }
    i += 8;
    while i < len && matches!(data[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    if i >= len || data[i] != b':' {
        return None;
    }
    i += 1;
    while i < len && matches!(data[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    if i >= len || data[i] != b'"' {
        return None;
    }
    i += 1;
    let start = i;
    while i < len {
        let b = data[i];
        if b == b'"' {
            return std::str::from_utf8(&data[start..i]).ok();
        }
        if b == b'\\' || b < 0x20 || b >= 0x80 {
            return None;
        }
        i += 1;
    }
    None
}

fn drain_outbox(
    rx: &mut pyro_cdp::outbox::OutboundRx,
    client: &CdpClient,
    event_filter: Option<fn(&str) -> bool>,
    event_handler: Option<&(dyn Fn(&CdpClient, &str, Option<&str>, &RawValue) + Send + 'static)>,
) {
    while let Some(item) = rx.try_recv() {
        match item {
            Outbound::Frame(frame) => {
                let payload = unwrap_server_ws_frame(frame.as_ref());
                if !payload.is_empty() {
                    dispatch_cdp_message_slice(payload, client, event_filter, event_handler);
                }
            }
            Outbound::Exceeded => {
                fail_all_pending(&client.pending);
                break;
            }
        }
    }
}

#[inline]
fn deliver_reply_bytes(payload: &mut Vec<u8>, client: &CdpClient, id: u64) {
    if let Some(waiter) = take_pending(&client.pending, id) {
        // Transfer large buffers (e.g. 120 KB snapshots) with zero memcpy;
        // clone tiny replies so the reader's 4 KB buffer stays warm.
        let owned = if payload.len() > 512 {
            std::mem::replace(payload, Vec::with_capacity(4096))
        } else {
            payload.clone()
        };
        let _ = waiter.send(Ok(owned));
    }
}

#[inline]
fn deliver_reply_slice(payload: &[u8], client: &CdpClient, id: u64) {
    if let Some(waiter) = take_pending(&client.pending, id) {
        let _ = waiter.send(Ok(payload.to_vec()));
    }
}

#[inline]
fn dispatch_cdp_event(
    client: &CdpClient,
    method: Cow<'_, str>,
    params: Option<&RawValue>,
    session_id: Option<Cow<'_, str>>,
    has_broadcast: bool,
    event_handler: Option<&(dyn Fn(&CdpClient, &str, Option<&str>, &RawValue) + Send + 'static)>,
) {
    let null_raw;
    let raw_ref: &RawValue = match params {
        Some(r) => r,
        None => {
            null_raw = RawValue::from_string("null".to_string()).unwrap();
            null_raw.as_ref()
        }
    };
    if let Some(handler) = event_handler {
        handler(client, method.as_ref(), session_id.as_deref(), raw_ref);
    }
    if has_broadcast {
        let params_val = serde_json::from_str::<Value>(raw_ref.get()).unwrap_or(Value::Null);
        let _ = client.events.send(CdpEvent {
            method: method.into_owned(),
            params: params_val,
            session_id: session_id.map(Cow::into_owned),
        });
    }
}

fn dispatch_cdp_message_slice(
    payload: &[u8],
    client: &CdpClient,
    event_filter: Option<fn(&str) -> bool>,
    event_handler: Option<&(dyn Fn(&CdpClient, &str, Option<&str>, &RawValue) + Send + 'static)>,
) {
    if let Some(id) = peek_leading_reply_id(payload) {
        deliver_reply_slice(payload, client, id);
        return;
    }

    let has_broadcast = client.events.receiver_count() > 0;
    let want_events = event_handler.is_some() || has_broadcast;

    if let Some(method) = peek_leading_event_method(payload) {
        if !want_events || event_filter.is_some_and(|f| !f(method)) {
            return;
        }
    }

    let seed = CdpIncomingSeed {
        want_events,
        event_filter,
    };
    let mut de = serde_json::Deserializer::from_slice(payload);
    let Ok(msg) = seed.deserialize(&mut de) else {
        return;
    };
    match msg {
        CdpIncoming::Reply { id } => {
            deliver_reply_slice(payload, client, id);
        }
        CdpIncoming::Event {
            method,
            params,
            session_id,
        } => {
            dispatch_cdp_event(client, method, params, session_id, has_broadcast, event_handler);
        }
        CdpIncoming::Ignored => {}
    }
}

fn dispatch_cdp_message(
    payload: &mut Vec<u8>,
    client: &CdpClient,
    event_filter: Option<fn(&str) -> bool>,
    event_handler: Option<&(dyn Fn(&CdpClient, &str, Option<&str>, &RawValue) + Send + 'static)>,
) {
    // Fast path 1: standard JSON-RPC reply `{"id":<u64>,...}` — skip reader-side JSON parsing
    // completely so the caller parses directly into its target type in one pass.
    if let Some(id) = peek_leading_reply_id(payload) {
        deliver_reply_bytes(payload, client, id);
        return;
    }

    let has_broadcast = client.events.receiver_count() > 0;
    let want_events = event_handler.is_some() || has_broadcast;

    // Fast path 2: unhandled noisy event `{"method":"...",...}` — drop in O(1) without scanning body.
    if let Some(method) = peek_leading_event_method(payload) {
        if !want_events || event_filter.is_some_and(|f| !f(method)) {
            return;
        }
    }

    let seed = CdpIncomingSeed {
        want_events,
        event_filter,
    };
    let mut de = serde_json::Deserializer::from_slice(payload);
    let Ok(msg) = seed.deserialize(&mut de) else {
        return;
    };
    match msg {
        CdpIncoming::Reply { id } => {
            deliver_reply_bytes(payload, client, id);
        }
        CdpIncoming::Event {
            method,
            params,
            session_id,
        } => {
            if method == "Network.dataReceived" {
                return;
            }
            dispatch_cdp_event(client, method, params, session_id, has_broadcast, event_handler);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peek_leading_reply_id_parses_standard_and_skips_nonstandard() {
        assert_eq!(peek_leading_reply_id(br#"{"id":42,"result":{}}"#), Some(42));
        assert_eq!(peek_leading_reply_id(b" \n { \"id\" : 9001 } "), Some(9001));
        assert_eq!(peek_leading_reply_id(br#"{"result":{},"id":42}"#), None);
        assert_eq!(peek_leading_reply_id(br#"{"method":"Page.loadEventFired"}"#), None);
        assert_eq!(peek_leading_reply_id(br#"{"id":"42"}"#), None);
    }

    #[test]
    fn peek_leading_event_method_parses_ascii_and_falls_back_on_escapes() {
        assert_eq!(
            peek_leading_event_method(br#"{"method":"Network.dataReceived","params":{}}"#),
            Some("Network.dataReceived")
        );
        assert_eq!(
            peek_leading_event_method(b" { \"method\" : \"DOM.setChildNodes\" }"),
            Some("DOM.setChildNodes")
        );
        assert_eq!(
            peek_leading_event_method(br#"{"method":"DOM.\u0041","params":{}}"#),
            None
        );
        assert_eq!(peek_leading_event_method(br#"{"id":1,"result":{}}"#), None);
    }

    #[test]
    fn decode_cdp_reply_handles_result_and_error() {
        #[derive(Deserialize, PartialEq, Debug)]
        struct Res {
            ok: bool,
        }
        let ok: Res = decode_cdp_reply(br#"{"id":1,"result":{"ok":true}}"#, "Test").unwrap();
        assert_eq!(ok, Res { ok: true });

        let err = decode_cdp_reply::<Res>(
            br#"{"id":1,"error":{"code":-32000,"message":"boom"}}"#,
            "Test",
        )
        .unwrap_err();
        assert_eq!(err, "boom");

        let none: Option<Res> = decode_cdp_reply_opt(br#"{"id":1}"#, "Test").unwrap();
        assert_eq!(none, None);
    }
}
