//! WebTransport over HTTP/3 client sessions (W3C WebTransport, draft-ietf-webtrans-http3) on a context's I/O thread.
//!
//! A session is one task on the I/O thread's `LocalSet`, like a WebSocket: it resolves the host, opens a QUIC
//! connection with quinn (one UDP socket and one connection per session: nothing is pooled or shared between
//! sessions, contexts or partitions), makes the HTTP/3 control streams, waits for the server's SETTINGS, sends the
//! extended CONNECT and reads the response, and then serves the session: streams in both directions, datagrams
//! and the session's capsules. The owner (a page or a worker) sees [`WtEvent`]s through its sink, which posts them
//! to its event loop, and talks back through a [`WebTransportHandle`]. Nothing polls: with no session there is no
//! task, socket or timer, and an idle session costs the QUIC keep-alive only.
//!
//! The wire formats are in `h3wt.rs`. Receive streams are demand driven (the owner asks for the next bytes), so a
//! reader that stops reading is back-pressured by QUIC flow control. Send streams acknowledge each write once QUIC
//! accepted its bytes.
//!
//! Trust: the server's certificate is verified against the Mozilla roots like any https connection, unless the
//! context ignores certificate errors (the same switch as https and wss), or the page gave `serverCertificateHashes`:
//! then exactly the W3C WebTransport "custom certificate requirements" apply and nothing else does ([`HashVerifier`]).
//! A context with a proxy for the URL does not open sessions (QUIC cannot use an HTTP proxy), except where the
//! embedder maps hosts itself with `PYRO_HOST_RESOLVER_RULES` (Chrome's `--host-resolver-rules` syntax, `MAP`
//! rules only) while `PYRO_TEST_APIS=1` is also set, which is how the WPT runner reaches `web-platform.test`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use bytes::{Buf, Bytes};
use quinn::VarInt;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use url::Url;

use super::{Io, NetClient};
use crate::h3wt::{self, ControlEvent, ControlStream, FrameReader, Gauge, InFlight, PeerSettings, PeerStreams, SessionCapsules, SessionEvent, UnreadStreams};
use crate::request::RequestDefaults;

/// How long the QUIC and HTTP/3 setup may take before the session fails.
const SETUP_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the QUIC handshake may take before the session fails: nothing answering the first flight (a refused port on
/// a host that does not send ICMP errors back, a blackhole) is a failed connection, not a half-minute wait. Chrome gives
/// its QUIC handshake a similar bound.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a closing session waits for the peer to acknowledge its CLOSE capsule before it drops the connection.
const CLOSE_FLUSH: Duration = Duration::from_millis(1000);
/// Receive-stream reads are at most this large when the owner has no size in mind.
const DEFAULT_READ: usize = 64 * 1024;
/// Keys of streams the peer opened start here, above every key an owner allocates.
const INCOMING_KEYS: u64 = 1 << 40;
/// Sessions a context (one I/O thread) holds at once. Each has a UDP socket and a QUIC connection, so a page that
/// opens them in a loop would otherwise run the browser process out of file descriptors. A session counts until its
/// socket is closed ([`release`]), which for a connection that was closed is the end of QUIC's closing period (three
/// probe timeouts, longer when the peer asked for a long ack delay), not the moment the page called `close()`.
const MAX_SESSIONS: usize = 64;
/// Informational (1xx) HEADERS frames accepted before the final response.
const MAX_INFORMATIONAL: usize = 8;
/// Streams the peer may have open at once in each direction (QUIC's limit; [`MAX_UNREAD_STREAMS`] bounds the ones the page
/// has not used). quinn's own default is 100; 256 leaves the page room to hold a burst.
const MAX_PEER_STREAMS: u32 = 256;
/// Datagrams of one session that were posted to the owner and not yet handled; more are dropped.
const MAX_DATAGRAMS_IN_FLIGHT: usize = 256;
/// Streams the peer opened that the owner has not read from, written to or cancelled yet, whether or not it has taken
/// them from its queue (see `UnreadStreams`). A server that opens a stream and resets it gets its credit back at once, so
/// QUIC's own limit of concurrent streams does not bound how many stream objects a page that never reads them would
/// queue; past this limit new streams are refused (H3_REQUEST_REJECTED).
const MAX_UNREAD_STREAMS: usize = 256;
/// Streams (open, or waiting for stream credit) of one session.
const MAX_STREAMS: usize = 16 * 1024;

thread_local! {
    /// Sessions of this I/O thread that are set up or established (see [`MAX_SESSIONS`]).
    static LIVE_SESSIONS: Cell<usize> = const { Cell::new(0) };
}

/// Counts one session in [`LIVE_SESSIONS`] for as long as it lives.
struct LiveSession;

impl LiveSession {
    fn enter() -> Option<LiveSession> {
        LIVE_SESSIONS.with(|n| {
            if n.get() >= MAX_SESSIONS {
                return None;
            }
            n.set(n.get() + 1);
            Some(LiveSession)
        })
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        LIVE_SESSIONS.with(|n| n.set(n.get().saturating_sub(1)));
    }
}

/// What [`NetClient::webtransport`] opens.
#[derive(Clone, Debug)]
pub struct WebTransportRequest {
    /// An `https:` URL without a fragment (the owner validated it, natively).
    pub url: Url,
    /// Serialized origin of the client: the `origin` request header.
    pub origin: String,
    pub protocols: Vec<String>,
    /// The `headers` option, lowercased and validated, forbidden names removed.
    pub headers: Vec<(String, String)>,
    /// `serverCertificateHashes` (the SHA-256 values; hashes of unknown algorithms were dropped).
    pub certificate_hashes: Vec<[u8; 32]>,
    /// The page gave a non-empty `serverCertificateHashes`: only a certificate with one of the hashes is accepted,
    /// and with no usable hash none is.
    pub pin_certificates: bool,
    /// `anticipatedConcurrentIncomingBidirectionalStreams` / `...UnidirectionalStreams`: how many streams the server may
    /// have open at once (QUIC's initial stream limit, which cannot grow after the handshake); `None` is the default.
    pub anticipated_bidi: Option<u16>,
    pub anticipated_uni: Option<u16>,
    /// The owner's user agent.
    pub defaults: RequestDefaults,
}

/// A session's events, in order. `Closed` or `Failed` is always the last one (unless the handle was dropped first).
#[derive(Debug)]
pub enum WtEvent {
    /// The session is established.
    Ready { protocol: String, headers: Vec<(String, String)> },
    /// The session could not be established (or died before `Ready`): `source: "session"` for script.
    Failed(String),
    /// The peer opened a stream. `id` is a key for [`WebTransportHandle`] calls.
    Incoming { id: u64, bidi: bool },
    /// The stream the owner asked for under `id` exists.
    Opened { id: u64 },
    OpenFailed { id: u64 },
    /// Received bytes (the answer to a pull).
    Data { id: u64, bytes: Bytes },
    /// The peer finished its side of the stream.
    Fin { id: u64 },
    /// The peer reset its side of the stream (`code`: the WebTransport error code, `None` outside that range).
    RecvReset { id: u64, code: Option<u32> },
    /// `n` bytes written to the stream were accepted by QUIC.
    Sent { id: u64, n: usize },
    /// The owner's FIN was sent and acknowledged.
    Finished { id: u64 },
    /// The peer asked to stop receiving (STOP_SENDING).
    SendStopped { id: u64, code: Option<u32> },
    /// A datagram of the session. The guard is the datagram's place in the session's in-flight limit: it is given back
    /// when the event has been handled or discarded, so a peer that sends faster than the owner runs loses datagrams
    /// (RFC 9221 allows it) instead of growing a queue.
    Datagram(Bytes, InFlight),
    /// The server's WT_DRAIN_SESSION.
    Drain,
    /// The session ended. `clean`: by a CLOSE capsule or a FIN of the session stream (code and reason from the
    /// capsule, or 0 and ""); otherwise the connection was lost.
    Closed { clean: bool, code: u32, reason: String },
}

/// Consumer of a session's events; wrap it to post to the owner's loop.
pub type WtSink = Box<dyn FnMut(WtEvent) + Send>;

enum Command {
    OpenBidi(u64),
    OpenUni(u64),
    Write(u64, Bytes),
    Finish(u64),
    ResetSend(u64, u32),
    StopRecv(u64, u32),
    Pull(u64, usize),
    Priority(u64, i32),
    /// The owner took a peer-opened stream out of its incoming-streams queue.
    Accepted(u64),
    Close(u32, String),
}

/// Why a datagram was not sent.
#[derive(Debug, PartialEq, Eq)]
pub enum DatagramError {
    TooLarge,
    Closed,
}

/// Connection-level numbers for `getStats()` and `datagrams.maxDatagramSize`.
#[derive(Clone, Debug, Default)]
pub struct WtStats {
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub packets_sent: u64,
    pub packets_lost: u64,
    pub smoothed_rtt_ms: f64,
    pub min_rtt_ms: f64,
    pub datagrams_sent: u64,
    pub datagrams_received: u64,
    pub datagrams_dropped: u64,
    pub max_datagram_size: u64,
    /// ACK frames the peer has sent so far. QUIC does not report which stream bytes were acknowledged; this counter is
    /// what an owner uses to tell that the peer has since acknowledged data it wrote.
    pub acks_received: u64,
}

/// The owner's end of a session. Dropping it ends the session at once, without further events (after `close` the
/// session finishes its closing handshake first).
#[derive(Debug)]
pub struct WebTransportHandle {
    tx: mpsc::UnboundedSender<Command>,
    conn: Arc<Mutex<Option<quinn::Connection>>>,
}

impl WebTransportHandle {
    fn send(&self, c: Command) {
        let _ = self.tx.send(c);
    }
    pub fn open_bidirectional(&self, id: u64) {
        self.send(Command::OpenBidi(id));
    }
    pub fn open_unidirectional(&self, id: u64) {
        self.send(Command::OpenUni(id));
    }
    pub fn write(&self, id: u64, bytes: Bytes) {
        self.send(Command::Write(id, bytes));
    }
    pub fn finish(&self, id: u64) {
        self.send(Command::Finish(id));
    }
    /// RESET_STREAM with the WebTransport error code `code` (WebTransport codes map to HTTP/3 codes).
    pub fn reset_send(&self, id: u64, code: u32) {
        self.send(Command::ResetSend(id, code));
    }
    /// STOP_SENDING with `code`.
    pub fn stop_receive(&self, id: u64, code: u32) {
        self.send(Command::StopRecv(id, code));
    }
    /// Asks for the next bytes of a receive stream, at most `max`.
    pub fn pull(&self, id: u64, max: usize) {
        self.send(Command::Pull(id, max));
    }
    /// The owner handed the peer-opened stream `id` to script (it left the incoming-streams queue): the stream no longer
    /// counts against the limit of streams nobody has taken, whether or not it has since been reset by the peer.
    pub fn accepted(&self, id: u64) {
        self.send(Command::Accepted(id));
    }
    pub fn set_priority(&self, id: u64, order: i32) {
        self.send(Command::Priority(id, order));
    }
    /// Sends a datagram now, or says why not. It goes straight into the connection's datagram send buffer (1 MiB; the
    /// oldest datagrams are dropped when it is full, RFC 9221), not through the command queue: a page that sends
    /// datagrams in a loop cannot grow a queue on the I/O thread.
    pub fn send_datagram(&self, data: Bytes) -> Result<(), DatagramError> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or(DatagramError::Closed)?;
        // The room is for the quarter-stream-id prefix too: a datagram that fits is queued now.
        let room = conn.max_datagram_size().ok_or(DatagramError::TooLarge)?;
        if data.len() + DATAGRAM_PREFIX > room {
            return Err(DatagramError::TooLarge);
        }
        let mut out = Vec::with_capacity(data.len() + DATAGRAM_PREFIX);
        out.push(SESSION_QUARTER_ID);
        out.extend_from_slice(&data);
        conn.send_datagram(Bytes::from(out)).map_err(|e| match e {
            quinn::SendDatagramError::TooLarge => DatagramError::TooLarge,
            _ => DatagramError::Closed,
        })
    }
    pub fn close(&self, code: u32, reason: String) {
        self.send(Command::Close(code, reason));
    }
    /// The largest datagram payload that fits a packet now (`None`: datagrams are not available).
    pub fn max_datagram_size(&self) -> Option<usize> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        Some(conn.max_datagram_size()?.saturating_sub(DATAGRAM_PREFIX))
    }
    pub fn stats(&self) -> Option<WtStats> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        let s = conn.stats();
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        Some(WtStats {
            bytes_sent: s.udp_tx.bytes,
            bytes_received: s.udp_rx.bytes,
            packets_sent: s.path.sent_packets,
            packets_lost: s.path.lost_packets,
            smoothed_rtt_ms: ms(conn.rtt()),
            min_rtt_ms: ms(conn.min_rtt()),
            datagrams_sent: s.frame_tx.datagram,
            datagrams_received: s.frame_rx.datagram,
            datagrams_dropped: 0,
            max_datagram_size: conn.max_datagram_size().unwrap_or(0) as u64,
            acks_received: s.frame_rx.acks,
        })
    }
    /// The number of ACK frames received so far (cheaper than [`Self::stats`]).
    pub fn acks_received(&self) -> Option<u64> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        Some(conn.stats().frame_rx.acks)
    }
    /// RFC 8446 7.5 exported keying material of the session's TLS connection (`None` once the session has ended).
    pub fn export_keying_material(&self, label: &[u8], context: &[u8], length: usize) -> Option<Vec<u8>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        let mut out = vec![0u8; length];
        conn.export_keying_material(&mut out, label, context).ok()?;
        Some(out)
    }
}

/// The prefix of a datagram is the session's quarter stream id as a varint. The session stream is the client's first
/// bidirectional stream of its own connection (id 0), so the prefix is always the one byte 0.
const DATAGRAM_PREFIX: usize = 1;
/// That one byte: the session stream's id (0) divided by four.
const SESSION_QUARTER_ID: u8 = 0;

pub(crate) struct Start {
    req: WebTransportRequest,
    rx: mpsc::UnboundedReceiver<Command>,
    sink: WtSink,
    conn: Arc<Mutex<Option<quinn::Connection>>>,
}

impl NetClient {
    /// Opens a WebTransport session. Its events reach `sink` on the I/O thread; if that thread has stopped the
    /// sink gets `Failed` at once, on the caller's thread.
    pub fn webtransport(&self, req: WebTransportRequest, sink: WtSink) -> WebTransportHandle {
        let (tx, rx) = mpsc::unbounded_channel();
        let conn = Arc::new(Mutex::new(None));
        let start = Box::new(Start { req, rx, sink, conn: conn.clone() });
        if let Err(mpsc::error::SendError(super::Cmd::WebTransport(start))) =
            self.inner.tx.lock().unwrap_or_else(|e| e.into_inner()).send(super::Cmd::WebTransport(start))
        {
            let mut sink = start.sink;
            sink(WtEvent::Failed("the network thread has stopped".into()));
        }
        WebTransportHandle { tx, conn }
    }
}

/// The sink, shared by the session task and its stream tasks (one thread).
#[derive(Clone)]
struct Emit(Rc<RefCell<WtSink>>);

impl Emit {
    fn send(&self, event: WtEvent) {
        let mut sink = self.0.borrow_mut();
        (*sink)(event);
    }
}

type Slots = Rc<RefCell<HashMap<u64, Slot>>>;

/// The channels of a stream's two halves.
#[derive(Default)]
struct Slot {
    send: Option<mpsc::UnboundedSender<SendCmd>>,
    recv: Option<mpsc::UnboundedSender<RecvCmd>>,
}

enum SendCmd {
    Write(Bytes),
    Finish,
    Reset(u32),
    Priority(i32),
}

enum RecvCmd {
    Pull(usize),
    Stop(u32),
}

/// What the session task shares with the tasks of its streams.
struct Shared {
    emit: Emit,
    slots: Slots,
    session_id: Cell<Option<u64>>,
    next_incoming: Cell<u64>,
    /// Streams the owner asked for that QUIC has not opened yet.
    pending_opens: Cell<usize>,
    /// Datagrams posted to the owner that it has not handled yet ([`MAX_DATAGRAMS_IN_FLIGHT`]).
    datagrams: Gauge,
    /// Peer-opened streams the owner has not touched yet ([`MAX_UNREAD_STREAMS`]): a stream holds its place until the
    /// owner first uses it (reads, writes, resets or cancels it), also after the stream itself has ended, because the
    /// owner's object for it is still queued then.
    unread: RefCell<UnreadStreams>,
    /// Which of the peer's control and QPACK streams were accepted (RFC 9114 6.2.1: a second one is an error).
    peer_streams: RefCell<PeerStreams>,
    settings: RefCell<Option<tokio::sync::oneshot::Sender<PeerSettings>>>,
    /// Uni streams that are not ours to read (the peer's QPACK streams): kept so they are never reset.
    parked: RefCell<Vec<quinn::RecvStream>>,
    /// Our control and QPACK streams, open for the connection's life. Cleared when the session ends: they hold the
    /// connection, which holds the UDP socket.
    parked_send: RefCell<Vec<quinn::SendStream>>,
    /// The session's endpoint, which owns its UDP socket (see [`release`]).
    endpoint: RefCell<Option<quinn::Endpoint>>,
    /// The connection from the moment it exists, so a session that fails or is abandoned can close it (the accept
    /// tasks hold clones, which would otherwise keep it open until the idle timeout).
    conn: RefCell<Option<quinn::Connection>>,
}

impl Shared {
    /// Ends everything of the session: the connection, the stream tasks (their channels close), the parked streams.
    fn teardown(&self) {
        self.slots.borrow_mut().clear();
        self.unread.borrow_mut().clear();
        self.parked.borrow_mut().clear();
        self.parked_send.borrow_mut().clear();
        if let Some(conn) = self.conn.borrow_mut().take() {
            conn.close(VarInt::from_u32(0), b"");
        }
    }
}

impl Io {
    /// The session task (`Cmd::WebTransport`).
    pub(crate) async fn webtransport(self: Rc<Self>, start: Start) {
        let Start { req, mut rx, sink, conn: slot } = start;
        let emit = Emit(Rc::new(RefCell::new(sink)));
        let Some(live) = LiveSession::enter() else {
            emit.send(WtEvent::Failed("net::ERR_INSUFFICIENT_RESOURCES: too many WebTransport sessions".into()));
            return;
        };
        let shared = Rc::new(Shared {
            emit: emit.clone(),
            slots: Rc::default(),
            session_id: Cell::new(None),
            next_incoming: Cell::new(INCOMING_KEYS),
            pending_opens: Cell::new(0),
            datagrams: Gauge::new(MAX_DATAGRAMS_IN_FLIGHT),
            unread: RefCell::new(UnreadStreams::new(MAX_UNREAD_STREAMS)),
            peer_streams: RefCell::default(),
            settings: RefCell::new(None),
            parked: RefCell::default(),
            parked_send: RefCell::default(),
            endpoint: RefCell::default(),
            conn: RefCell::default(),
        });
        // Setup runs against the owner's commands only to notice that the owner is gone or closed the session.
        let setup = tokio::time::timeout(SETUP_TIMEOUT, self.setup(&req, &shared));
        let established = tokio::select! {
            r = setup => Some(match r {
                Ok(r) => r,
                Err(_) => Err("the session was not established in time".to_owned()),
            }),
            () = owner_left(&mut rx) => None,
        };
        let Some(established) = established else {
            shared.teardown();
            release(live, &shared);
            return;
        };
        let (conn, session, mut capsules, response) = match established {
            Ok(v) => v,
            Err(message) => {
                shared.teardown();
                emit.send(WtEvent::Failed(message));
                release(live, &shared);
                return;
            }
        };
        // The context may have gone offline or got an interceptor while the handshake was in flight: a session that
        // `serve` would close at once is never reported ready.
        if let Some(refusal) = self.shared.webtransport_refusal() {
            shared.teardown();
            emit.send(WtEvent::Failed(refusal.into()));
            release(live, &shared);
            return;
        }
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(conn.clone());
        emit.send(WtEvent::Ready { protocol: response.0, headers: response.1 });
        let outcome = serve(&conn, session, &shared, &self.shared, &mut rx, &mut capsules).await;
        match outcome {
            Outcome::Closed { clean, code, reason } => emit.send(WtEvent::Closed { clean, code, reason }),
            Outcome::OwnerLeft => {}
        }
        slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        // Every stream task ends (its channel closes), and nothing keeps the connection or the socket alive.
        shared.teardown();
        release(live, &shared);
    }

    /// QUIC, the HTTP/3 control streams and the CONNECT exchange. Returns the connection, the session stream's send half, the capsule events of its receive half, and
    /// the negotiated protocol and response headers.
    #[allow(clippy::type_complexity)]
    async fn setup(
        &self,
        req: &WebTransportRequest,
        shared: &Rc<Shared>,
    ) -> Result<(quinn::Connection, SessionStream, mpsc::UnboundedReceiver<CapsuleEvent>, (String, Vec<(String, String)>)), String>
    {
        let host = req.url.host_str().ok_or("the URL has no host")?.trim_matches(['[', ']']).to_owned();
        let port = req.url.port_or_known_default().unwrap_or(443);
        // The owner checks the port too; the network layer does not rely on that (Fetch "bad port", as WebSockets do).
        if super::websocket::is_bad_port(port) {
            return Err("net::ERR_UNSAFE_PORT".into());
        }
        // The context's network controls (offline emulation, and an interceptor, which cannot see a QUIC session and
        // would be a way round itself) apply to every session, at its start and while it lasts (see `serve`).
        if let Some(refusal) = self.shared.webtransport_refusal() {
            return Err(refusal.into());
        }
        // No WebTransport through an HTTP proxy: QUIC is UDP. The embedder's host rules say the host is reachable.
        let mapped = host_rules().and_then(|rules| rules.map(&host));
        if mapped.is_none() && self.shared.proxy.as_ref().is_some_and(|p| p.applies_to(&req.url)) {
            return Err("net::ERR_PROXY_CONNECTION_FAILED: WebTransport cannot use a proxy".into());
        }
        let target = mapped.unwrap_or_else(|| host.clone());
        let addr = resolve(&target, port).await.map_err(|e| format!("net::ERR_NAME_NOT_RESOLVED: {e}"))?;
        let tls = self.tls_for(req);
        let quic = quinn::crypto::rustls::QuicClientConfig::try_from(tls).map_err(|e| format!("TLS: {e}"))?;
        let mut config = quinn::ClientConfig::new(Arc::new(quic));
        config.transport_config(Arc::new(transport_config(req.anticipated_bidi, req.anticipated_uni)));
        let bind: SocketAddr = if addr.is_ipv4() { ([0, 0, 0, 0], 0).into() } else { ([0u16; 8], 0).into() };
        let endpoint = quinn::Endpoint::client(bind).map_err(|e| format!("net::ERR_FAILED: {e}"))?;
        *shared.endpoint.borrow_mut() = Some(endpoint.clone());
        // The certificate is checked for the host the URL names, whatever address the embedder mapped it to.
        let connecting = endpoint.connect_with(config, addr, &host).map_err(|e| format!("net::ERR_FAILED: {e}"))?;
        let conn = tokio::time::timeout(HANDSHAKE_TIMEOUT, connecting)
            .await
            .map_err(|_| "net::ERR_CONNECTION_TIMED_OUT: the QUIC handshake did not complete".to_owned())?
            .map_err(|e| format!("net::ERR_QUIC_PROTOCOL_ERROR: {e}"))?;

        *shared.conn.borrow_mut() = Some(conn.clone());
        // The streams the peer opens are accepted from here on; the control stream resolves `settings`.
        let (settings_tx, settings_rx) = tokio::sync::oneshot::channel();
        *shared.settings.borrow_mut() = Some(settings_tx);
        tokio::task::spawn_local(accept_uni(conn.clone(), shared.clone()));
        tokio::task::spawn_local(accept_bidi(conn.clone(), shared.clone()));

        // Our control stream and the (empty) QPACK streams.
        let mut control = conn.open_uni().await.map_err(|e| format!("net::ERR_QUIC_PROTOCOL_ERROR: {e}"))?;
        control.write_all(&h3wt::control_stream_start()).await.map_err(|e| format!("net::ERR_QUIC_PROTOCOL_ERROR: {e}"))?;
        for kind in [h3wt::STREAM_QPACK_ENCODER, h3wt::STREAM_QPACK_DECODER] {
            let mut s = conn.open_uni().await.map_err(|e| format!("net::ERR_QUIC_PROTOCOL_ERROR: {e}"))?;
            let mut first = Vec::new();
            h3wt::put_varint(&mut first, kind);
            s.write_all(&first).await.map_err(|e| format!("net::ERR_QUIC_PROTOCOL_ERROR: {e}"))?;
            // A dropped SendStream is finished, which RFC 9114 6.2.1 forbids for these streams.
            shared.parked_send.borrow_mut().push(s);
        }
        shared.parked_send.borrow_mut().push(control);

        // The CONNECT waits for the server's SETTINGS (draft-ietf-webtrans-http3 3.1).
        let peer = settings_rx.await.map_err(|_| "net::ERR_QUIC_PROTOCOL_ERROR: no HTTP/3 SETTINGS".to_owned())?;
        if !peer.webtransport() {
            return Err("net::ERR_METHOD_NOT_SUPPORTED: the server does not support WebTransport over HTTP/3".into());
        }

        let (mut send, mut recv) = conn.open_bi().await.map_err(|e| format!("net::ERR_QUIC_PROTOCOL_ERROR: {e}"))?;
        let session_id = VarInt::from(send.id()).into_inner();
        shared.session_id.set(Some(session_id));
        let authority = match req.url.port() {
            Some(p) => format!("{}:{p}", req.url.host_str().unwrap_or("")),
            None => req.url.host_str().unwrap_or("").to_owned(),
        };
        let mut path = req.url.path().to_owned();
        if let Some(q) = req.url.query() {
            path.push('?');
            path.push_str(q);
        }
        let mut extra: Vec<(String, String)> = Vec::new();
        extra.push(("origin".into(), req.origin.clone()));
        let settings_ua = self.shared.settings.lock().unwrap_or_else(|e| e.into_inner()).user_agent.clone();
        let ua = req
            .defaults
            .user_agent
            .as_ref()
            .and_then(|v| v.to_str().ok().map(str::to_owned))
            .or(settings_ua)
            .unwrap_or_else(|| self.shared.config.user_agent.clone());
        extra.push(("user-agent".into(), ua));
        if !req.protocols.is_empty() {
            let list: Vec<String> = req.protocols.iter().map(|p| h3wt::sf_string(p)).collect();
            extra.push(("wt-available-protocols".into(), list.join(", ")));
        }
        extra.extend(req.headers.iter().cloned());
        send.write_all(&h3wt::connect_request(&authority, &path, &extra))
            .await
            .map_err(|e| format!("net::ERR_QUIC_PROTOCOL_ERROR: {e}"))?;

        // The response: the first HEADERS frame (frames of unknown types are skipped).
        // Frames after the response are DATA (capsules, at most [`h3wt::MAX_CAPSULE`] each, so at most one frame of
        // [`h3wt::MAX_FRAME`] bytes is held) or skipped.
        let mut frames = FrameReader::default();
        let mut informational_seen = 0;
        let fields = loop {
            let chunk = recv
                .read_chunk(DEFAULT_READ, true)
                .await
                .map_err(|e| format!("net::ERR_QUIC_PROTOCOL_ERROR: {e}"))?
                .ok_or("net::ERR_EMPTY_RESPONSE: the session stream ended before a response")?;
            frames.push(&chunk.bytes);
            let mut found = None;
            while let Some((typ, payload)) = frames.next().map_err(|()| "net::ERR_QUIC_PROTOCOL_ERROR: frame too large".to_owned())? {
                if typ == h3wt::FRAME_HEADERS {
                    let fields = h3wt::decode_fields(&payload).map_err(|e| format!("net::ERR_QUIC_PROTOCOL_ERROR: {}", e.0))?;
                    let informational = fields.iter().any(|(n, v)| n == ":status" && v.starts_with('1'));
                    if !informational {
                        found = Some(fields);
                        break;
                    }
                    // Each 1xx HEADERS frame is decoded in full: a server cannot make the dialer read them for ever.
                    informational_seen += 1;
                    if informational_seen > MAX_INFORMATIONAL {
                        return Err("net::ERR_QUIC_PROTOCOL_ERROR: too many informational responses".into());
                    }
                } else if typ == h3wt::FRAME_DATA {
                    return Err("net::ERR_QUIC_PROTOCOL_ERROR: DATA before the response".into());
                }
            }
            if let Some(fields) = found {
                break fields;
            }
        };
        let status: u16 = fields
            .iter()
            .find(|(n, _)| n == ":status")
            .and_then(|(_, v)| v.parse().ok())
            .ok_or("net::ERR_QUIC_PROTOCOL_ERROR: no :status")?;
        // Redirects are not followed and every other status fails the session (Process a WebTransport fetch response).
        if !(200..300).contains(&status) {
            return Err(format!("net::ERR_INVALID_RESPONSE: the server answered {status}"));
        }
        let mut protocol = String::new();
        let mut headers = Vec::new();
        for (name, value) in fields {
            if name.starts_with(':') {
                continue;
            }
            match name.as_str() {
                // Negotiation only: a value that is one of the offered protocols selects it, anything else is ignored.
                "wt-protocol" => {
                    if let Some(p) = h3wt::parse_sf_string_item(&value).filter(|p| req.protocols.contains(p)) {
                        protocol = p;
                    }
                }
                "sec-webtransport-http3-draft" => {}
                // A forbidden response-header name (Fetch) never reaches script.
                "set-cookie" | "set-cookie2" => {}
                _ => headers.push((name, value)),
            }
        }

        // The rest of the session stream is capsules.
        let (capsule_tx, capsule_rx) = mpsc::unbounded_channel();
        tokio::task::spawn_local(read_capsules(recv, frames, capsule_tx));
        Ok((conn, SessionStream { send, session_id }, capsule_rx, (protocol, headers)))
    }

    /// The TLS configuration of a session: QUIC needs TLS 1.3 and ALPN `h3`.
    fn tls_for(&self, req: &WebTransportRequest) -> rustls::ClientConfig {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("rustls TLS 1.3");
        let mut config = if req.pin_certificates {
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(HashVerifier { hashes: req.certificate_hashes.clone(), provider }))
                .with_no_client_auth()
        } else if self.shared.ignore_certificate_errors.load(std::sync::atomic::Ordering::Relaxed) {
            builder.dangerous().with_custom_certificate_verifier(Arc::new(super::AnyCertificate(provider))).with_no_client_auth()
        } else {
            let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
            builder.with_root_certificates(roots).with_no_client_auth()
        };
        config.alpn_protocols = vec![b"h3".to_vec()];
        config.enable_early_data = false;
        config
    }
}

struct SessionStream {
    send: quinn::SendStream,
    session_id: u64,
}

fn transport_config(anticipated_bidi: Option<u16>, anticipated_uni: Option<u16>) -> quinn::TransportConfig {
    let mut t = quinn::TransportConfig::default();
    // The page's anticipated count raises the limit the server is given (never lowers it below the default).
    t.max_concurrent_bidi_streams(VarInt::from_u32(MAX_PEER_STREAMS.max(u32::from(anticipated_bidi.unwrap_or(0)))));
    t.max_concurrent_uni_streams(VarInt::from_u32(MAX_PEER_STREAMS.max(u32::from(anticipated_uni.unwrap_or(0)))));
    // What a peer may make this process buffer before the page reads it: the connection's receive window bounds the
    // sum over all streams (quinn's default is unlimited, and 1.25 MB per stream times 2048 streams). Both are credit
    // QUIC gives back as the owner reads, so a reader that keeps up is not slowed on a fast path.
    t.receive_window(VarInt::from_u32(2 << 20));
    t.stream_receive_window(VarInt::from_u32(512 << 10));
    t.datagram_receive_buffer_size(Some(1 << 20));
    t.datagram_send_buffer_size(1 << 20);
    t.max_idle_timeout(Some(quinn::IdleTimeout::try_from(Duration::from_secs(30)).expect("idle timeout")));
    t.keep_alive_interval(Some(Duration::from_secs(10)));
    t
}

impl super::Shared {
    /// Why a WebTransport session may not run in this context now: offline emulation, or an interceptor (CDP `Fetch`),
    /// which sees fetch, XHR and the like but not a QUIC session, so a page it confines would otherwise reach the hosts
    /// it blocks. The sessions fail closed instead; WebSockets are not affected by this (they ignore interception).
    pub(super) fn webtransport_refusal(&self) -> Option<&'static str> {
        if self.settings.lock().unwrap_or_else(|e| e.into_inner()).offline {
            return Some("net::ERR_INTERNET_DISCONNECTED");
        }
        if self.interceptor.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            return Some("net::ERR_BLOCKED_BY_CLIENT");
        }
        None
    }
}

/// Resolves when the owner dropped the session's handle, or asked to close before the session was established
/// (nothing is left to tell the peer then).
async fn owner_left(rx: &mut mpsc::UnboundedReceiver<Command>) {
    loop {
        match rx.recv().await {
            None | Some(Command::Close(..)) => return,
            Some(_) => {}
        }
    }
}

/// Addresses that are not a host: multicast (224.0.0.0/4, ff00::/8: `https://224.0.0.251:5353/` would send to every
/// mDNS listener), the unspecified address (0.0.0.0, `::`, which connects to this machine on some systems) and the
/// IPv4 broadcast address, also in their IPv4-mapped IPv6 form. Private, loopback and link-local ranges stay allowed:
/// that is the same policy as fetch and WebSocket, not a rule of this transport.
fn forbidden_destination(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    ip.is_multicast() || ip.is_unspecified() || matches!(ip, IpAddr::V4(v4) if v4.is_broadcast())
}

async fn resolve(host: &str, port: u16) -> std::io::Result<SocketAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        if forbidden_destination(ip) {
            return Err(std::io::Error::other("destination address not allowed"));
        }
        return Ok(SocketAddr::new(ip, port));
    }
    let mut all: Vec<SocketAddr> = tokio::net::lookup_host((host, port)).await?.filter(|a| !forbidden_destination(a.ip())).collect();
    // The first IPv4 address when there is one: the QUIC socket is bound for one family.
    all.sort_by_key(|a| !a.is_ipv4());
    all.into_iter().next().ok_or_else(|| std::io::Error::other("no address"))
}

/// Chrome's `--host-resolver-rules`, `MAP <host pattern> <host>` rules only (`PYRO_HOST_RESOLVER_RULES`, read once).
struct HostRules(Vec<(String, String)>);

impl HostRules {
    fn parse(text: &str) -> Self {
        let mut rules = Vec::new();
        for rule in text.split(',') {
            let mut parts = rule.split_whitespace();
            if parts.next().is_some_and(|k| k.eq_ignore_ascii_case("MAP")) {
                if let (Some(pattern), Some(target)) = (parts.next(), parts.next()) {
                    rules.push((pattern.to_ascii_lowercase(), target.to_owned()));
                }
            }
        }
        HostRules(rules)
    }

    fn map(&self, host: &str) -> Option<String> {
        let host = host.to_ascii_lowercase();
        self.0.iter().find_map(|(pattern, target)| {
            let hit = pattern == "*"
                || *pattern == host
                || pattern.strip_prefix("*.").is_some_and(|suffix| host.ends_with(&format!(".{suffix}")));
            // A target's port is not used: the URL's port is the port.
            hit.then(|| target.rsplit_once(':').filter(|(_, p)| p.parse::<u16>().is_ok() && !target.contains("::")).map_or(target.clone(), |(h, _)| h.to_owned()))
        })
    }
}

fn host_rules() -> Option<&'static HostRules> {
    static RULES: OnceLock<Option<HostRules>> = OnceLock::new();
    RULES
        .get_or_init(|| {
            // Only an embedder that turned the test APIs on (the WPT runner does) may redirect hosts and skip the proxy
            // check: a production process ignores the variable, as the USB test API is ignored without it.
            if !std::env::var("PYRO_TEST_APIS").is_ok_and(|v| v.trim() == "1") {
                return None;
            }
            std::env::var("PYRO_HOST_RESOLVER_RULES").ok().map(|t| HostRules::parse(&t)).filter(|r| !r.0.is_empty())
        })
        .as_ref()
}

enum CapsuleEvent {
    Close { code: u32, reason: String },
    Drain,
    /// The session stream ended without a CLOSE capsule.
    Fin,
    /// It was reset, or the connection broke, or the peer sent malformed frames.
    Broken,
}

/// Reads the session stream after the response: DATA frames carry capsules; other frames are ignored. `SessionCapsules`
/// reports at most one DRAIN and the CLOSE, so what this task sends the owner does not grow with what the peer sends.
async fn read_capsules(mut recv: quinn::RecvStream, frames: FrameReader, tx: mpsc::UnboundedSender<CapsuleEvent>) {
    let mut session = SessionCapsules::new(frames);
    loop {
        loop {
            match session.next() {
                Ok(Some(SessionEvent::Close { code, reason })) => {
                    let _ = tx.send(CapsuleEvent::Close { code, reason });
                    return;
                }
                Ok(Some(SessionEvent::Drain)) => {
                    let _ = tx.send(CapsuleEvent::Drain);
                }
                Ok(None) => break,
                Err(()) => {
                    let _ = tx.send(CapsuleEvent::Broken);
                    return;
                }
            }
        }
        match recv.read_chunk(DEFAULT_READ, true).await {
            Ok(Some(chunk)) => session.push(&chunk.bytes),
            Ok(None) => {
                // A FIN in the middle of a frame or capsule is malformed.
                let _ = tx.send(if session.pending() == 0 { CapsuleEvent::Fin } else { CapsuleEvent::Broken });
                return;
            }
            Err(_) => {
                let _ = tx.send(CapsuleEvent::Broken);
                return;
            }
        }
    }
}

enum Outcome {
    Closed { clean: bool, code: u32, reason: String },
    OwnerLeft,
}

/// The established session: commands, capsules, datagrams and the connection's end.
async fn serve(
    conn: &quinn::Connection,
    mut session: SessionStream,
    shared: &Rc<Shared>,
    net: &super::Shared,
    rx: &mut mpsc::UnboundedReceiver<Command>,
    capsules: &mut mpsc::UnboundedReceiver<CapsuleEvent>,
) -> Outcome {
    let quarter = session.session_id / 4;
    debug_assert_eq!(quarter, u64::from(SESSION_QUARTER_ID));
    loop {
        // The context went offline or got an interceptor since the last turn: the session ends as a lost connection.
        // The wait for the change is registered before the check, so a change in between is not missed.
        let changed = net.network_changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        if net.webtransport_refusal().is_some() {
            return Outcome::Closed { clean: false, code: 0, reason: String::new() };
        }
        // Biased: a CLOSE capsule that arrived with the end of the connection is read before the connection's end.
        tokio::select! {
            biased;
            () = changed.as_mut() => {}
            event = capsules.recv() => match event {
                Some(CapsuleEvent::Close { code, reason }) => return Outcome::Closed { clean: true, code, reason },
                Some(CapsuleEvent::Drain) => shared.emit.send(WtEvent::Drain),
                Some(CapsuleEvent::Fin) => return Outcome::Closed { clean: true, code: 0, reason: String::new() },
                Some(CapsuleEvent::Broken) | None => return Outcome::Closed { clean: false, code: 0, reason: String::new() },
            },
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { return Outcome::OwnerLeft };
                match cmd {
                    Command::Close(code, reason) => {
                        // Step 6 of close(): the reason sent is at most 1024 bytes, cut at a character boundary.
                        let mut end = reason.len().min(1024);
                        while !reason.is_char_boundary(end) {
                            end -= 1;
                        }
                        let frame = h3wt::close_capsule_frame(code, &reason[..end]);
                        let _ = session.send.write_all(&frame).await;
                        let _ = session.send.finish();
                        // The peer must have the capsule before the connection closes, which discards queued data.
                        let _ = tokio::time::timeout(CLOSE_FLUSH, session.send.stopped()).await;
                        return Outcome::Closed { clean: true, code, reason };
                    }
                    other => handle(conn, shared, other),
                }
            }
            datagram = conn.read_datagram() => match datagram {
                Ok(bytes) => {
                    if let Some((id, n)) = h3wt::get_varint(&bytes) {
                        if id == quarter {
                            // The owner's backlog is bounded: past the limit the datagram is dropped, unannounced, as RFC 9221 allows.
                            if let Some(place) = shared.datagrams.enter() {
                                shared.emit.send(WtEvent::Datagram(bytes.slice(n..), place));
                            }
                        }
                    }
                }
                Err(_) => return Outcome::Closed { clean: false, code: 0, reason: String::new() },
            },
            _ = conn.closed() => {
                // The capsule task may have read the CLOSE capsule just before the connection ended.
                tokio::task::yield_now().await;
                return match capsules.try_recv() {
                    Ok(CapsuleEvent::Close { code, reason }) => Outcome::Closed { clean: true, code, reason },
                    Ok(CapsuleEvent::Fin) => Outcome::Closed { clean: true, code: 0, reason: String::new() },
                    _ => Outcome::Closed { clean: false, code: 0, reason: String::new() },
                };
            }
        }
    }
}

/// One owner command other than `Close`.
fn handle(conn: &quinn::Connection, shared: &Rc<Shared>, cmd: Command) {
    match cmd {
        Command::OpenBidi(id) => spawn_open(conn, shared, id, true),
        Command::OpenUni(id) => spawn_open(conn, shared, id, false),
        Command::Write(id, bytes) => {
            touched(shared, id);
            if let Some(tx) = shared.slots.borrow().get(&id).and_then(|s| s.send.clone()) {
                let _ = tx.send(SendCmd::Write(bytes));
            }
        }
        Command::Finish(id) => {
            touched(shared, id);
            if let Some(tx) = shared.slots.borrow().get(&id).and_then(|s| s.send.clone()) {
                let _ = tx.send(SendCmd::Finish);
            }
        }
        Command::ResetSend(id, code) => {
            touched(shared, id);
            if let Some(tx) = shared.slots.borrow().get(&id).and_then(|s| s.send.clone()) {
                let _ = tx.send(SendCmd::Reset(code));
            }
        }
        Command::Priority(id, order) => {
            if let Some(tx) = shared.slots.borrow().get(&id).and_then(|s| s.send.clone()) {
                let _ = tx.send(SendCmd::Priority(order));
            }
        }
        Command::StopRecv(id, code) => {
            touched(shared, id);
            if let Some(tx) = shared.slots.borrow().get(&id).and_then(|s| s.recv.clone()) {
                let _ = tx.send(RecvCmd::Stop(code));
            }
        }
        Command::Pull(id, max) => {
            touched(shared, id);
            if let Some(tx) = shared.slots.borrow().get(&id).and_then(|s| s.recv.clone()) {
                let _ = tx.send(RecvCmd::Pull(max));
            }
        }
        Command::Accepted(id) => {
            // The stream's task has ended when its slot is gone (both halves finished or reset).
            let ended = !shared.slots.borrow().contains_key(&id);
            shared.unread.borrow_mut().accept(id, ended);
        }
        Command::Close(..) => {}
    }
}

/// Ends the session's claim on [`MAX_SESSIONS`] once its UDP socket is closed. The connection was closed by
/// `teardown`, but quinn keeps it (and the endpoint's socket) until the closing period is over: three probe timeouts,
/// which with a peer-chosen `max_ack_delay` can be most of a minute. Releasing at `close()` would let a page that
/// creates and closes sessions in a loop pile up sockets without bound; here the slot is freed after
/// `Endpoint::wait_idle` (no timeout: quinn ends it by itself) and the endpoint's driver task, which owns the socket,
/// has had a turn to finish after the last handle was dropped.
fn release(live: LiveSession, shared: &Shared) {
    let endpoint = shared.endpoint.borrow_mut().take();
    tokio::task::spawn_local(async move {
        if let Some(endpoint) = endpoint {
            endpoint.wait_idle().await;
            drop(endpoint);
            tokio::task::yield_now().await;
            tokio::task::yield_now().await;
        }
        drop(live);
    });
}

/// The owner has used stream `id`: it no longer counts as unread.
fn touched(shared: &Shared, id: u64) {
    shared.unread.borrow_mut().touch(id);
}

/// Starts [`open_stream`], unless the session already has [`MAX_STREAMS`] streams and opens in flight: a page cannot
/// make the I/O thread hold an unbounded number of tasks waiting for QUIC stream credit.
fn spawn_open(conn: &quinn::Connection, shared: &Rc<Shared>, id: u64, bidi: bool) {
    if shared.slots.borrow().len() + shared.pending_opens.get() >= MAX_STREAMS {
        shared.emit.send(WtEvent::OpenFailed { id });
        return;
    }
    shared.pending_opens.set(shared.pending_opens.get() + 1);
    let (conn, shared) = (conn.clone(), shared.clone());
    tokio::task::spawn_local(async move {
        open_stream(conn, shared.clone(), id, bidi).await;
        shared.pending_opens.set(shared.pending_opens.get() - 1);
    });
}

/// Opens a stream for the owner and starts its tasks.
async fn open_stream(conn: quinn::Connection, shared: Rc<Shared>, id: u64, bidi: bool) {
    let Some(session_id) = shared.session_id.get() else {
        shared.emit.send(WtEvent::OpenFailed { id });
        return;
    };
    let mut prefix = Vec::new();
    h3wt::put_varint(&mut prefix, if bidi { h3wt::WT_BIDI } else { h3wt::WT_UNI });
    h3wt::put_varint(&mut prefix, session_id);
    let opened = if bidi {
        conn.open_bi().await.map(|(s, r)| (s, Some(r)))
    } else {
        conn.open_uni().await.map(|s| (s, None))
    };
    let Ok((send, recv)) = opened else {
        shared.emit.send(WtEvent::OpenFailed { id });
        return;
    };
    let (stx, srx) = mpsc::unbounded_channel();
    let mut slot = Slot { send: Some(stx), recv: None };
    if let Some(recv) = recv {
        let (rtx, rrx) = mpsc::unbounded_channel();
        slot.recv = Some(rtx);
        tokio::task::spawn_local(recv_task(id, recv, Bytes::new(), rrx, shared.clone()));
    }
    shared.slots.borrow_mut().insert(id, slot);
    tokio::task::spawn_local(send_task(id, send, prefix, srx, shared.clone()));
    shared.emit.send(WtEvent::Opened { id });
}

/// Reads `first`, the stream type, from the start of a peer-opened stream: the value and the bytes read past it.
async fn read_type(recv: &mut quinn::RecvStream) -> Option<(u64, Vec<u8>)> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        if let Some((value, n)) = h3wt::get_varint(&buf) {
            buf.drain(..n);
            return Some((value, buf));
        }
        let chunk = recv.read_chunk(16, true).await.ok()??;
        buf.extend_from_slice(&chunk.bytes);
    }
}

async fn accept_uni(conn: quinn::Connection, shared: Rc<Shared>) {
    while let Ok(mut recv) = conn.accept_uni().await {
        let shared = shared.clone();
        tokio::task::spawn_local(async move {
            let Some((kind, rest)) = read_type(&mut recv).await else { return };
            // One control stream and one QPACK encoder and decoder stream per peer (RFC 9114 6.2.1, RFC 9204 4.2).
            if let Err(code) = shared.peer_streams.borrow_mut().register(kind) {
                close_connection(&shared, code);
                return;
            }
            match kind {
                h3wt::STREAM_CONTROL => control_stream(recv, rest, shared).await,
                h3wt::WT_UNI => {
                    let Some((session, rest)) = read_session_id(&mut recv, rest).await else { return };
                    if Some(session) != shared.session_id.get() {
                        let _ = recv.stop(VarInt::from_u32(0x108)); // H3_ID_ERROR
                        return;
                    }
                    let id = shared.next_incoming.get();
                    if !shared.unread.borrow_mut().admit(id) {
                        let _ = recv.stop(VarInt::from_u32(0x10b)); // H3_REQUEST_REJECTED
                        return;
                    }
                    shared.next_incoming.set(id + 1);
                    let (rtx, rrx) = mpsc::unbounded_channel();
                    shared.slots.borrow_mut().insert(id, Slot { send: None, recv: Some(rtx) });
                    shared.emit.send(WtEvent::Incoming { id, bidi: false });
                    recv_task(id, recv, Bytes::from(rest), rrx, shared).await;
                }
                h3wt::STREAM_QPACK_ENCODER | h3wt::STREAM_QPACK_DECODER => shared.parked.borrow_mut().push(recv),
                // Push streams and unknown types are abandoned (RFC 9114 6.2.3).
                _ => {
                    let _ = recv.stop(VarInt::from_u32(0x103)); // H3_STREAM_CREATION_ERROR
                }
            }
        });
    }
}

async fn read_session_id(recv: &mut quinn::RecvStream, mut buf: Vec<u8>) -> Option<(u64, Vec<u8>)> {
    loop {
        if let Some((value, n)) = h3wt::get_varint(&buf) {
            buf.drain(..n);
            return Some((value, buf));
        }
        let chunk = recv.read_chunk(16, true).await.ok()??;
        buf.extend_from_slice(&chunk.bytes);
    }
}

/// The server's control stream: its SETTINGS first and once, then whatever frames it sends (GOAWAY and the rest are
/// not acted on; the stream is read so QUIC flow control never stalls it). A violation of RFC 9114 6.2.1 / 7.2.4 closes
/// the connection, and a frame over [`h3wt::CONTROL_FRAME_MAX`] is refused at its header, never parsed.
async fn control_stream(mut recv: quinn::RecvStream, rest: Vec<u8>, shared: Rc<Shared>) {
    let mut control = ControlStream::new();
    control.push(&rest);
    loop {
        match control.next() {
            Ok(Some(ControlEvent::Settings(settings))) => {
                if let Some(tx) = shared.settings.borrow_mut().take() {
                    let _ = tx.send(settings);
                }
                continue;
            }
            Ok(Some(ControlEvent::Other)) => continue,
            Ok(None) => {}
            Err(code) => {
                // A session still waiting for SETTINGS fails now instead of at its timeout.
                shared.settings.borrow_mut().take();
                close_connection(&shared, code);
                return;
            }
        }
        match recv.read_chunk(4096, true).await {
            Ok(Some(chunk)) => control.push(&chunk.bytes),
            // The control stream must stay open as long as the connection does (RFC 9114 6.2.1). When the connection
            // is already closed this does nothing.
            _ => {
                close_connection(&shared, h3wt::H3_CLOSED_CRITICAL_STREAM);
                return;
            }
        }
    }
}

/// Closes the session's QUIC connection with an HTTP/3 error code.
fn close_connection(shared: &Shared, code: u32) {
    if let Some(conn) = shared.conn.borrow().as_ref() {
        conn.close(VarInt::from_u32(code), b"");
    }
}

async fn accept_bidi(conn: quinn::Connection, shared: Rc<Shared>) {
    while let Ok((send, mut recv)) = conn.accept_bi().await {
        let shared = shared.clone();
        tokio::task::spawn_local(async move {
            let mut send = send;
            let Some((kind, rest)) = read_type(&mut recv).await else { return };
            if kind != h3wt::WT_BIDI {
                // Not a WebTransport stream: a server cannot open request streams.
                let _ = recv.stop(VarInt::from_u32(0x105)); // H3_FRAME_UNEXPECTED
                let _ = send.reset(VarInt::from_u32(0x105));
                return;
            }
            let Some((session, rest)) = read_session_id(&mut recv, rest).await else { return };
            if Some(session) != shared.session_id.get() {
                let _ = recv.stop(VarInt::from_u32(0x108));
                let _ = send.reset(VarInt::from_u32(0x108));
                return;
            }
            let id = shared.next_incoming.get();
            if !shared.unread.borrow_mut().admit(id) {
                let _ = recv.stop(VarInt::from_u32(0x10b)); // H3_REQUEST_REJECTED
                let _ = send.reset(VarInt::from_u32(0x10b));
                return;
            }
            shared.next_incoming.set(id + 1);
            let (stx, srx) = mpsc::unbounded_channel();
            let (rtx, rrx) = mpsc::unbounded_channel();
            shared.slots.borrow_mut().insert(id, Slot { send: Some(stx), recv: Some(rtx) });
            shared.emit.send(WtEvent::Incoming { id, bidi: true });
            tokio::task::spawn_local(send_task(id, send, Vec::new(), srx, shared.clone()));
            recv_task(id, recv, Bytes::from(rest), rrx, shared).await;
        });
    }
}

fn drop_half(shared: &Shared, id: u64, recv_half: bool) {
    let mut slots = shared.slots.borrow_mut();
    if let Some(slot) = slots.get_mut(&id) {
        if recv_half {
            slot.recv = None;
        } else {
            slot.send = None;
        }
        if slot.send.is_none() && slot.recv.is_none() {
            slots.remove(&id);
            // A stream the page took but has not used gives its place back now that it is over.
            shared.unread.borrow_mut().ended(id);
        }
    }
}

/// The send half of a stream: writes in order, then FIN or RESET; STOP_SENDING from the peer is reported.
async fn send_task(
    id: u64,
    mut send: quinn::SendStream,
    prefix: Vec<u8>,
    mut rx: mpsc::UnboundedReceiver<SendCmd>,
    shared: Rc<Shared>,
) {
    let stopped_future = send.stopped();
    tokio::pin!(stopped_future);
    let mut watch_stop = true;
    let mut finishing = false;
    let report_stop = |code: VarInt| {
        shared.emit.send(WtEvent::SendStopped { id, code: h3wt::http_to_wt(code.into_inner()) });
    };
    if !prefix.is_empty() {
        if let Err(quinn::WriteError::Stopped(code)) = send.write_all(&prefix).await {
            report_stop(code);
        }
    }
    loop {
        tokio::select! {
            cmd = rx.recv() => {
                let Some(cmd) = cmd else {
                    // The session ended with the stream open.
                    let _ = send.reset(VarInt::from_u32(0));
                    break;
                };
                match cmd {
                    SendCmd::Write(bytes) => {
                        let n = bytes.len();
                        match send.write_all(&bytes).await {
                            Ok(()) => shared.emit.send(WtEvent::Sent { id, n }),
                            Err(quinn::WriteError::Stopped(code)) => {
                                watch_stop = false;
                                report_stop(code);
                            }
                            Err(_) => break,
                        }
                    }
                    SendCmd::Finish => {
                        let _ = send.finish();
                        finishing = true;
                    }
                    SendCmd::Reset(code) => {
                        let _ = send.reset(VarInt::try_from(h3wt::wt_to_http(code)).unwrap_or(VarInt::from_u32(0)));
                        break;
                    }
                    SendCmd::Priority(order) => {
                        let _ = send.set_priority(order);
                    }
                }
            }
            stopped = &mut stopped_future, if watch_stop => {
                watch_stop = false;
                match stopped {
                    Ok(Some(code)) => report_stop(code),
                    // Finished and acknowledged.
                    Ok(None) => {
                        if finishing {
                            shared.emit.send(WtEvent::Finished { id });
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        }
    }
    drop_half(&shared, id, false);
}

/// The receive half: reads when asked, reports a reset the moment it arrives.
async fn recv_task(id: u64, mut recv: quinn::RecvStream, mut left: Bytes, mut rx: mpsc::UnboundedReceiver<RecvCmd>, shared: Rc<Shared>) {
    let mut watch_reset = true;
    // The stream ended after the bytes read with the stream type, if the peer already finished it.
    'outer: loop {
        let cmd = tokio::select! {
            cmd = rx.recv() => cmd,
            reset = recv.received_reset(), if watch_reset => {
                match reset {
                    Ok(Some(code)) => {
                        shared.emit.send(WtEvent::RecvReset { id, code: h3wt::http_to_wt(code.into_inner()) });
                        break 'outer;
                    }
                    _ => {
                        watch_reset = false;
                        continue 'outer;
                    }
                }
            }
        };
        match cmd {
            None => {
                let _ = recv.stop(VarInt::from_u32(0));
                break;
            }
            Some(RecvCmd::Stop(code)) => {
                let _ = recv.stop(VarInt::try_from(h3wt::wt_to_http(code)).unwrap_or(VarInt::from_u32(0)));
                break;
            }
            Some(RecvCmd::Pull(max)) => {
                let max = if max == 0 { DEFAULT_READ } else { max };
                if left.has_remaining() {
                    let n = max.min(left.len());
                    shared.emit.send(WtEvent::Data { id, bytes: left.split_to(n) });
                    continue;
                }
                tokio::select! {
                    read = recv.read_chunk(max, true) => match read {
                        Ok(Some(chunk)) => shared.emit.send(WtEvent::Data { id, bytes: chunk.bytes }),
                        Ok(None) => {
                            shared.emit.send(WtEvent::Fin { id });
                            break 'outer;
                        }
                        Err(quinn::ReadError::Reset(code)) => {
                            shared.emit.send(WtEvent::RecvReset { id, code: h3wt::http_to_wt(code.into_inner()) });
                            break 'outer;
                        }
                        // The connection is gone: the session reports it.
                        Err(_) => break 'outer,
                    },
                    cmd = rx.recv() => match cmd {
                        Some(RecvCmd::Stop(code)) => {
                            let _ = recv.stop(VarInt::try_from(h3wt::wt_to_http(code)).unwrap_or(VarInt::from_u32(0)));
                            break 'outer;
                        }
                        None => {
                            let _ = recv.stop(VarInt::from_u32(0));
                            break 'outer;
                        }
                        // The owner has one pull in flight at a time.
                        Some(RecvCmd::Pull(_)) => {}
                    },
                }
            }
        }
    }
    drop_half(&shared, id, true);
}

/// `serverCertificateHashes`: the "custom certificate requirements" of W3C WebTransport, and nothing else. The
/// certificate is accepted when its SHA-256 is one of the page's hashes, it is valid now, its validity is at most
/// two weeks, and its key is ECDSA P-256. No chain, no host name, no revocation: the page vouched for this one
/// certificate. The handshake signature is verified with the certificate's key, so the peer must hold it.
#[derive(Debug)]
struct HashVerifier {
    hashes: Vec<[u8; 32]>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl rustls::client::danger::ServerCertVerifier for HashVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let digest: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
        if !self.hashes.contains(&digest) {
            return Err(rustls::Error::General("the certificate does not match serverCertificateHashes".into()));
        }
        check_custom_certificate(end_entity.as_ref(), now.as_secs())
            .map_err(|why| rustls::Error::General(format!("serverCertificateHashes: {why}")))?;
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.2 is not used by QUIC".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// One DER element: (tag, content, what follows).
fn der(buf: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *buf.first()?;
    let first = *buf.get(1)?;
    let (len, header) = if first < 0x80 {
        (usize::from(first), 2)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || buf.len() < 2 + n {
            return None;
        }
        (buf[2..2 + n].iter().fold(0usize, |a, b| (a << 8) | usize::from(*b)), 2 + n)
    };
    let end = header.checked_add(len)?;
    Some((tag, buf.get(header..end)?, buf.get(end..)?))
}

/// Seconds since the epoch of an ASN.1 UTCTime or GeneralizedTime in `Z` form.
fn asn1_time(tag: u8, text: &[u8]) -> Option<i64> {
    let digits = |s: &[u8]| -> Option<i64> {
        s.iter().try_fold(0i64, |a, b| b.is_ascii_digit().then(|| a * 10 + i64::from(b - b'0')))
    };
    let (year, rest) = match tag {
        0x17 if text.len() == 13 => {
            let yy = digits(&text[..2])?;
            (if yy >= 50 { 1900 + yy } else { 2000 + yy }, &text[2..])
        }
        0x18 if text.len() == 15 => (digits(&text[..4])?, &text[4..]),
        _ => return None,
    };
    if *rest.last()? != b'Z' {
        return None;
    }
    let (month, day, hour, minute, second) =
        (digits(&rest[0..2])?, digits(&rest[2..4])?, digits(&rest[4..6])?, digits(&rest[6..8])?, digits(&rest[8..10])?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    // Days from civil (Howard Hinnant).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

const TWO_WEEKS: i64 = 14 * 24 * 3600;
/// id-ecPublicKey with the prime256v1 parameter, the DER content of the SPKI's AlgorithmIdentifier.
const P256_ALGORITHM: [u8; 19] = [
    0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07,
];

/// The certificate checks of a custom-certificate session, on the DER of the end-entity certificate.
fn check_custom_certificate(cert: &[u8], now: u64) -> Result<(), &'static str> {
    let bad = "malformed certificate";
    let (_, certificate, _) = der(cert).ok_or(bad)?;
    let (_, tbs, _) = der(certificate).ok_or(bad)?;
    let mut rest = tbs;
    // [0] version (optional), serialNumber, signature, issuer, validity, subject, subjectPublicKeyInfo.
    let (tag, _, after) = der(rest).ok_or(bad)?;
    if tag == 0xa0 {
        rest = after;
    }
    for _ in 0..3 {
        rest = der(rest).ok_or(bad)?.2;
    }
    let (_, validity, rest) = der(rest).ok_or(bad)?;
    let (not_before_tag, not_before, after) = der(validity).ok_or(bad)?;
    let (not_after_tag, not_after, _) = der(after).ok_or(bad)?;
    let not_before = asn1_time(not_before_tag, not_before).ok_or(bad)?;
    let not_after = asn1_time(not_after_tag, not_after).ok_or(bad)?;
    let now = i64::try_from(now).map_err(|_| bad)?;
    if now < not_before || now > not_after {
        return Err("the certificate is not valid now");
    }
    if not_after - not_before > TWO_WEEKS {
        return Err("the certificate's validity is longer than two weeks");
    }
    let (_, _subject, rest) = der(rest).ok_or(bad)?;
    let (_, spki, _) = der(rest).ok_or(bad)?;
    let (_, algorithm, _) = der(spki).ok_or(bad)?;
    if algorithm != P256_ALGORITHM {
        return Err("the certificate's key is not ECDSA P-256");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        if content.len() < 0x80 {
            out.push(content.len() as u8);
        } else {
            out.extend_from_slice(&[0x82, (content.len() >> 8) as u8, content.len() as u8]);
        }
        out.extend_from_slice(content);
        out
    }

    /// A certificate skeleton with the fields `check_custom_certificate` reads.
    fn certificate(not_before: &str, not_after: &str, algorithm: &[u8]) -> Vec<u8> {
        let mut validity = tlv(0x17, not_before.as_bytes());
        validity.extend(tlv(0x17, not_after.as_bytes()));
        let mut tbs = tlv(0xa0, &tlv(0x02, &[2]));
        tbs.extend(tlv(0x02, &[1]));
        tbs.extend(tlv(0x30, &tlv(0x06, &[1])));
        tbs.extend(tlv(0x30, &[]));
        tbs.extend(tlv(0x30, &validity));
        tbs.extend(tlv(0x30, &[]));
        let mut spki = tlv(0x30, algorithm);
        spki.extend(tlv(0x03, &[0, 4]));
        tbs.extend(tlv(0x30, &spki));
        tlv(0x30, &tlv(0x30, &tbs))
    }

    #[test]
    fn asn1_times_are_unix_seconds() {
        assert_eq!(asn1_time(0x17, b"700101000000Z"), Some(0));
        assert_eq!(asn1_time(0x17, b"000101000000Z"), Some(946_684_800));
        assert_eq!(asn1_time(0x18, b"20240229120000Z"), Some(1_709_208_000));
        assert_eq!(asn1_time(0x17, b"7001010000Z"), None);
        assert_eq!(asn1_time(0x17, b"701301000000Z"), None);
    }

    #[test]
    fn custom_certificates_follow_the_webtransport_rules() {
        let now = 1_709_208_000 + 3 * 24 * 3600; // 2024-03-03
        let p256 = &P256_ALGORITHM[..];
        let ok = certificate("240229120000Z", "240314120000Z", p256);
        assert_eq!(check_custom_certificate(&ok, now), Ok(()));
        // Not yet valid, expired, valid for more than two weeks, and another key type.
        assert!(check_custom_certificate(&ok, 1_709_208_000 - 1).is_err());
        assert!(check_custom_certificate(&ok, 1_709_208_000 + 15 * 24 * 3600).is_err());
        let long = certificate("240229120000Z", "240315120001Z", p256);
        assert_eq!(check_custom_certificate(&long, now), Err("the certificate's validity is longer than two weeks"));
        let rsa = certificate("240229120000Z", "240314120000Z", &[0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00]);
        assert_eq!(check_custom_certificate(&rsa, now), Err("the certificate's key is not ECDSA P-256"));
        assert!(check_custom_certificate(&[0x30, 0x03, 1, 2, 3], now).is_err());
    }

    #[test]
    fn a_context_holds_a_bounded_number_of_sessions() {
        // Each test runs on a thread of its own, so the counter starts at zero.
        let held: Vec<LiveSession> = (0..MAX_SESSIONS).map(|_| LiveSession::enter().expect("room")).collect();
        assert!(LiveSession::enter().is_none());
        drop(held);
        assert!(LiveSession::enter().is_some());
    }

    /// An interceptor that never answers: only its presence matters here.
    struct Silent;
    impl super::super::Interceptor for Silent {
        fn paused(&self, _req: super::super::PausedRequest, _reply: tokio::sync::oneshot::Sender<super::super::InterceptDecision>) {}
    }

    #[test]
    fn offline_and_interception_refuse_sessions() {
        let client = NetClient::new(Default::default()).unwrap();
        let net = &client.inner.shared;
        assert_eq!(net.webtransport_refusal(), None);
        client.update_settings(|s| s.offline = true);
        assert_eq!(net.webtransport_refusal(), Some("net::ERR_INTERNET_DISCONNECTED"));
        client.update_settings(|s| s.offline = false);
        assert_eq!(net.webtransport_refusal(), None);
        // An interceptor cannot see a QUIC session: the context fails closed (the same as fetch, which it can block).
        client.set_interceptor(Some(Arc::new(Silent)));
        assert_eq!(net.webtransport_refusal(), Some("net::ERR_BLOCKED_BY_CLIENT"));
        client.set_interceptor(None);
        assert_eq!(net.webtransport_refusal(), None);
    }

    #[test]
    fn a_change_of_the_network_controls_wakes_the_open_sessions() {
        // `serve` registers its wait before it looks at the controls; a change after that must complete the wait.
        let client = NetClient::new(Default::default()).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async {
            for change in 0..2 {
                let changed = client.inner.shared.network_changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if change == 0 {
                    client.update_settings(|s| s.offline = true);
                } else {
                    client.set_interceptor(Some(Arc::new(Silent)));
                }
                // The upper bound is only a guard against a hang; the wake-up is already there.
                tokio::time::timeout(Duration::from_secs(30), changed).await.expect("the change woke the waiter");
            }
        });
    }

    #[test]
    fn multicast_broadcast_and_unspecified_are_not_destinations() {
        for bad in ["224.0.0.251", "239.255.255.250", "0.0.0.0", "255.255.255.255", "::", "ff02::fb", "::ffff:224.0.0.251", "::ffff:0.0.0.0"] {
            assert!(forbidden_destination(bad.parse().unwrap()), "{bad}");
        }
        // Private-network policy is not this transport's to decide.
        for ok in ["127.0.0.1", "10.0.0.1", "169.254.169.254", "192.168.1.1", "::1", "fe80::1", "93.184.216.34", "2606:4700::1111"] {
            assert!(!forbidden_destination(ok.parse().unwrap()), "{ok}");
        }
    }

    #[test]
    fn host_rules_map_names_not_ports() {
        let rules = HostRules::parse("MAP * 127.0.0.1");
        assert_eq!(rules.map("web-platform.test").as_deref(), Some("127.0.0.1"));
        let rules = HostRules::parse("MAP a.test 127.0.0.2:8443, map *.b.test ::1");
        assert_eq!(rules.map("A.test").as_deref(), Some("127.0.0.2"));
        assert_eq!(rules.map("x.b.test").as_deref(), Some("::1"));
        assert_eq!(rules.map("b.test"), None);
        assert_eq!(rules.map("other"), None);
        assert!(HostRules::parse("EXCLUDE x").0.is_empty());
    }
}
