//! WebTransport sessions and the context's network controls, against a UDP socket that counts what a session sends.
//! A session that is refused must not send a packet; the same client without the control does.
use std::io::{Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc, Arc,
};
use std::time::Duration;

use pyro_net::*;
use tokio::sync::oneshot;

/// Counts the datagrams that reach a loopback UDP port.
struct UdpSink {
    port: u16,
    packets: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl UdpSink {
    fn new() -> Self {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let port = socket.local_addr().unwrap().port();
        let (packets, stop) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let (count, stopped) = (packets.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            let mut buf = [0u8; 2048];
            while !stopped.load(Ordering::Acquire) {
                if socket.recv_from(&mut buf).is_ok() {
                    count.fetch_add(1, Ordering::AcqRel);
                }
            }
        });
        UdpSink { port, packets, stop, thread: Some(thread) }
    }
    fn packets(&self) -> usize {
        self.packets.load(Ordering::Acquire)
    }
}
impl Drop for UdpSink {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.thread.take().unwrap().join().unwrap();
    }
}

/// Counts the TCP connections a fetch makes.
struct TcpSink {
    url: Url,
    connections: Arc<AtomicUsize>,
}
impl TcpSink {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let count = connections.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                count.fetch_add(1, Ordering::AcqRel);
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            }
        });
        TcpSink { url: Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap(), connections }
    }
}

/// An interceptor that blocks everything, as CDP `Fetch.failRequest(BlockedByClient)` does.
struct Block;
impl Interceptor for Block {
    fn paused(&self, _req: PausedRequest, reply: oneshot::Sender<InterceptDecision>) {
        let _ = reply.send(InterceptDecision::Fail("BlockedByClient".into()));
    }
}

fn session(client: &NetClient, port: u16) -> (WebTransportHandle, mpsc::Receiver<WtEvent>) {
    let (tx, rx) = mpsc::channel();
    let request = WebTransportRequest {
        url: Url::parse(&format!("https://127.0.0.1:{port}/")).unwrap(),
        origin: "https://page.test".into(),
        protocols: Vec::new(),
        headers: Vec::new(),
        certificate_hashes: Vec::new(),
        pin_certificates: false,
        anticipated_bidi: None,
        anticipated_uni: None,
        defaults: Default::default(),
    };
    (client.webtransport(request, Box::new(move |event| drop(tx.send(event)))), rx)
}

fn fetch_outcome(client: &NetClient, url: &Url) -> Result<u16, NetError> {
    let (tx, rx) = mpsc::channel();
    client.fetch(Request::get(url.clone(), Destination::Fetch), Box::new(move |event| drop(tx.send(event))));
    let mut status = None;
    loop {
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            ResponseEvent::Response(head) => status = Some(head.status.as_u16()),
            ResponseEvent::Data(_) | ResponseEvent::Redirect { .. } | ResponseEvent::EarlyHints { .. } => {}
            ResponseEvent::Finished { .. } => return Ok(status.unwrap()),
            ResponseEvent::Failed(error) => return Err(error),
        }
    }
}

#[test]
fn a_session_sends_packets_unless_the_context_refuses_it() {
    // Control: with no interceptor a session sends its Initial packet to the port (and fails later, nobody answers).
    let (udp, tcp) = (UdpSink::new(), TcpSink::new());
    let client = NetClient::new(Default::default()).unwrap();
    let (_handle, _events) = session(&client, udp.port);
    let mut waited = 0;
    while udp.packets() == 0 && waited < 200 {
        std::thread::sleep(Duration::from_millis(50));
        waited += 1;
    }
    assert!(udp.packets() >= 1, "the control session sent no packet");
    assert_eq!(fetch_outcome(&client, &tcp.url).unwrap(), 200);
    assert_eq!(tcp.connections.load(Ordering::Acquire), 1);
}

#[test]
fn a_session_nobody_answers_fails_when_the_handshake_times_out() {
    // The port takes the Initial packets and never answers: the session fails in seconds, not after the idle timeout.
    let udp = UdpSink::new();
    let client = NetClient::new(Default::default()).unwrap();
    let (_handle, events) = session(&client, udp.port);
    match events.recv_timeout(Duration::from_secs(9)).unwrap() {
        WtEvent::Failed(message) => assert!(message.contains("TIMED_OUT"), "{message}"),
        other => panic!("expected a failed session, got {other:?}"),
    }
    assert!(udp.packets() >= 1);
}

#[test]
fn interception_refuses_sessions_and_fetches_alike() {
    let (udp, tcp) = (UdpSink::new(), TcpSink::new());
    let client = NetClient::new(Default::default()).unwrap();
    client.set_interceptor(Some(Arc::new(Block)));
    // fetch is blocked by the interceptor: no connection reaches the server.
    assert!(fetch_outcome(&client, &tcp.url).is_err());
    assert_eq!(tcp.connections.load(Ordering::Acquire), 0);
    // A WebTransport session to the same host fails at once, before it has a socket: no packet leaves.
    let (_handle, events) = session(&client, udp.port);
    match events.recv_timeout(Duration::from_secs(10)).unwrap() {
        WtEvent::Failed(message) => assert!(message.contains("ERR_BLOCKED_BY_CLIENT"), "{message}"),
        other => panic!("expected a failed session, got {other:?}"),
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(udp.packets(), 0, "a refused session sent a packet");
    // Without the interceptor the same client reaches both again.
    client.set_interceptor(None);
    assert_eq!(fetch_outcome(&client, &tcp.url).unwrap(), 200);
    let (_handle, _events) = session(&client, udp.port);
    let mut waited = 0;
    while udp.packets() == 0 && waited < 200 {
        std::thread::sleep(Duration::from_millis(50));
        waited += 1;
    }
    assert!(udp.packets() >= 1);
}

#[test]
fn offline_refuses_sessions_before_any_packet() {
    let udp = UdpSink::new();
    let client = NetClient::new(Default::default()).unwrap();
    client.update_settings(|s| s.offline = true);
    let (_handle, events) = session(&client, udp.port);
    match events.recv_timeout(Duration::from_secs(10)).unwrap() {
        WtEvent::Failed(message) => assert!(message.contains("ERR_INTERNET_DISCONNECTED"), "{message}"),
        other => panic!("expected a failed session, got {other:?}"),
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(udp.packets(), 0);
}

/// Bad ports, multicast and the unspecified address are refused in the network layer, with no packet.
#[test]
fn refused_destinations_send_nothing() {
    let udp = UdpSink::new();
    let client = NetClient::new(Default::default()).unwrap();
    for (host, port) in [("127.0.0.1", 6000u16), ("224.0.0.251", udp.port), ("0.0.0.0", udp.port), ("[::]", udp.port)] {
        let (tx, rx) = mpsc::channel();
        let request = WebTransportRequest {
            url: Url::parse(&format!("https://{host}:{port}/")).unwrap(),
            origin: "https://page.test".into(),
            protocols: Vec::new(),
            headers: Vec::new(),
            certificate_hashes: Vec::new(),
            pin_certificates: false,
        anticipated_bidi: None,
        anticipated_uni: None,
            defaults: Default::default(),
        };
        let _handle = client.webtransport(request, Box::new(move |event| drop(tx.send(event))));
        assert!(matches!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), WtEvent::Failed(_)), "{host}:{port}");
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(udp.packets(), 0);
}


/// An HTTP/3 server for one WebTransport session (the certificate of `data/self-signed.der`, accepted by a client that
/// ignores certificate errors). It sends its SETTINGS, waits for the CONNECT request, tells the test it arrived, waits to
/// be released, and answers 200. The connection stays open until the test is over.
struct H3Server {
    port: u16,
    request_seen: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
}

fn varint(out: &mut Vec<u8>, v: u64) {
    match v {
        0..=0x3f => out.push(v as u8),
        0x40..=0x3fff => out.extend_from_slice(&((v as u16) | 0x4000).to_be_bytes()),
        0x4000..=0x3fff_ffff => out.extend_from_slice(&((v as u32) | 0x8000_0000).to_be_bytes()),
        _ => out.extend_from_slice(&(v | 0xc000_0000_0000_0000).to_be_bytes()),
    }
}

impl H3Server {
    fn start() -> Self {
        let (seen_tx, request_seen) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let (port_tx, port_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async move {
                let cert = rustls::pki_types::CertificateDer::from(include_bytes!("data/self-signed.der").to_vec());
                let key = rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
                    include_bytes!("data/self-signed.key.der").to_vec(),
                ));
                let provider = Arc::new(rustls::crypto::ring::default_provider());
                let mut tls = rustls::ServerConfig::builder_with_provider(provider)
                    .with_protocol_versions(&[&rustls::version::TLS13])
                    .unwrap()
                    .with_no_client_auth()
                    .with_single_cert(vec![cert], key)
                    .unwrap();
                tls.alpn_protocols = vec![b"h3".to_vec()];
                let quic = quinn::crypto::rustls::QuicServerConfig::try_from(tls).unwrap();
                let endpoint =
                    quinn::Endpoint::server(quinn::ServerConfig::with_crypto(Arc::new(quic)), "127.0.0.1:0".parse().unwrap()).unwrap();
                port_tx.send(endpoint.local_addr().unwrap().port()).unwrap();
                let conn = endpoint.accept().await.unwrap().await.unwrap();
                // Control stream: type 0, SETTINGS with ENABLE_CONNECT_PROTOCOL, H3_DATAGRAM and WT_MAX_SESSIONS (draft 07+).
                let mut settings = Vec::new();
                for (id, value) in [(0x08u64, 1u64), (0x33, 1), (0xc671_706a, 1)] {
                    varint(&mut settings, id);
                    varint(&mut settings, value);
                }
                let mut control = vec![0x00, 0x04];
                varint(&mut control, settings.len() as u64);
                control.extend_from_slice(&settings);
                let mut control_stream = conn.open_uni().await.unwrap();
                control_stream.write_all(&control).await.unwrap();
                // The client's request stream is its first bidirectional stream.
                let (mut send, mut recv) = conn.accept_bi().await.unwrap();
                let mut request = [0u8; 64];
                let _ = recv.read(&mut request).await;
                let _ = seen_tx.send(());
                let _ = tokio::task::spawn_blocking(move || released.recv()).await;
                // HEADERS: no dynamic table, indexed static entry 25 (:status 200).
                send.write_all(&[0x01, 0x03, 0x00, 0x00, 0xd9]).await.unwrap();
                conn.closed().await;
                drop(control_stream);
            });
        });
        H3Server { port: port_rx.recv_timeout(Duration::from_secs(10)).unwrap(), request_seen, release }
    }
}

/// Events of a session until `stop` says the last one arrived (or a timeout).
fn events_until(events: &mpsc::Receiver<WtEvent>, stop: impl Fn(&WtEvent) -> bool) -> Vec<WtEvent> {
    let mut seen = Vec::new();
    while let Ok(event) = events.recv_timeout(Duration::from_secs(10)) {
        let done = stop(&event);
        seen.push(event);
        if done {
            break;
        }
    }
    seen
}

#[test]
fn a_session_that_the_context_refuses_by_the_time_it_is_ready_never_reports_ready() {
    let server = H3Server::start();
    let client = NetClient::new(Default::default()).unwrap();
    client.set_ignore_certificate_errors(true);
    let (_handle, events) = session(&client, server.port);
    // The handshake is done and the CONNECT request is at the server; the response is held back.
    server.request_seen.recv_timeout(Duration::from_secs(10)).expect("the server saw the request");
    client.set_interceptor(Some(Arc::new(Block)));
    server.release.send(()).unwrap();
    let seen = events_until(&events, |e| matches!(e, WtEvent::Failed(_) | WtEvent::Ready { .. } | WtEvent::Closed { .. }));
    assert!(!seen.iter().any(|e| matches!(e, WtEvent::Ready { .. })), "ready was reported: {seen:?}");
    assert!(matches!(seen.last(), Some(WtEvent::Failed(message)) if message.contains("ERR_BLOCKED_BY_CLIENT")), "{seen:?}");
}

#[test]
fn a_session_the_context_starts_refusing_while_it_is_open_is_closed() {
    let server = H3Server::start();
    let client = NetClient::new(Default::default()).unwrap();
    client.set_ignore_certificate_errors(true);
    let (_handle, events) = session(&client, server.port);
    server.request_seen.recv_timeout(Duration::from_secs(10)).unwrap();
    server.release.send(()).unwrap();
    let seen = events_until(&events, |e| matches!(e, WtEvent::Ready { .. } | WtEvent::Failed(_)));
    assert!(matches!(seen.last(), Some(WtEvent::Ready { .. })), "the control session did not become ready: {seen:?}");
    client.update_settings(|s| s.offline = true);
    let seen = events_until(&events, |e| matches!(e, WtEvent::Closed { .. }));
    assert!(matches!(seen.last(), Some(WtEvent::Closed { clean: false, .. })), "{seen:?}");
}
