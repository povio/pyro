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
            ResponseEvent::Data(_) | ResponseEvent::Redirect { .. } => {}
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
            defaults: Default::default(),
        };
        let _handle = client.webtransport(request, Box::new(move |event| drop(tx.send(event))));
        assert!(matches!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), WtEvent::Failed(_)), "{host}:{port}");
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(udp.packets(), 0);
}
