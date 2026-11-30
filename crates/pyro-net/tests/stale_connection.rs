//! A request that fails on a connection the pool reused is sent again once, only when no byte of an answer to it
//! came (Chrome's HttpNetworkTransaction::ShouldResendRequest; fetch/api/headers/header-values-normalize through a
//! proxy that ends keep-alive connections). Every assertion counts what the test server saw: requests and
//! connections, never a duration.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http::Method;
use pyro_net::*;

/// What the server does with the request on a path, after it read it.
fn answer(path: &str, stream: &mut TcpStream) -> bool {
    match path {
        // A complete answer; the connection stays open for the next request.
        "/ok" => {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            true
        }
        // A complete answer, then the connection closes (without `Connection: close`).
        "/close-after" => {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
            false
        }
        // Half a status line, then the connection closes.
        "/half-status" => {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nCont");
            false
        }
        // A head without its blank line, then the connection closes.
        "/half-head" => {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nX-A: 1\r\n");
            false
        }
        // The request read, the connection closed without a byte.
        _ => false,
    }
}

struct Server {
    port: u16,
    /// Connections accepted.
    connections: Arc<AtomicUsize>,
    /// `METHOD path` of every request the server read.
    seen: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start() -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let (count, log) = (connections.clone(), seen.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                count.fetch_add(1, Ordering::SeqCst);
                let log = log.clone();
                std::thread::spawn(move || loop {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    while !head.ends_with(b"\r\n\r\n") {
                        if stream.read(&mut byte).unwrap_or(0) == 0 {
                            return;
                        }
                        head.push(byte[0]);
                    }
                    let text = String::from_utf8_lossy(&head).into_owned();
                    let mut first = text.split_whitespace();
                    let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or("").to_owned());
                    let length = text
                        .to_ascii_lowercase()
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                        .unwrap_or(0);
                    let mut body = vec![0u8; length];
                    let _ = stream.read_exact(&mut body);
                    log.lock().unwrap().push(format!("{method} {path}"));
                    if !answer(&path, &mut stream) {
                        // Dropping the stream closes it, with whatever the client wrote next unread.
                        return;
                    }
                });
            }
        });
        Server { port, connections, seen }
    }

    fn requests(&self, line: &str) -> usize {
        self.seen.lock().unwrap().iter().filter(|l| *l == line).count()
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

fn request(port: u16, method: Method, path: &str) -> Request {
    let mut req = Request::get(Url::parse(&format!("http://127.0.0.1:{port}{path}")).unwrap(), Destination::Fetch);
    req.top_level_site = Some("http://127.0.0.1".into());
    req.origin = Some(format!("http://127.0.0.1:{port}"));
    if method == Method::POST {
        req.method = Method::POST;
        req.body = Some(Bytes::from_static(b"payload"));
    }
    req
}

fn run(client: &NetClient, req: Request) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    client.fetch(req, Box::new(move |ev| tx.send(ev).unwrap()));
    loop {
        match rx.recv_timeout(Duration::from_secs(10)).expect("event") {
            ResponseEvent::Finished { .. } => return Ok(()),
            ResponseEvent::Failed(e) => return Err(e.to_string()),
            _ => {}
        }
    }
}

fn client() -> NetClient {
    NetClient::new(NetConfig { shared_asset_cache: None, ..NetConfig::default() }).unwrap()
}

/// A connection the pool will reuse: one request answered on it, the server keeping it open.
fn reused(server: &Server) -> NetClient {
    let c = client();
    run(&c, request(server.port, Method::GET, "/ok")).unwrap();
    assert_eq!((server.connections(), server.requests("GET /ok")), (1, 1));
    c
}

#[test]
fn half_a_status_line_on_a_reused_connection_is_not_sent_again() {
    let server = Server::start();
    let c = reused(&server);
    assert!(run(&c, request(server.port, Method::POST, "/half-status")).is_err());
    assert_eq!(server.requests("POST /half-status"), 1);
    assert_eq!(server.connections(), 1);
}

#[test]
fn a_head_without_its_blank_line_on_a_reused_connection_is_not_sent_again() {
    let server = Server::start();
    let c = reused(&server);
    assert!(run(&c, request(server.port, Method::POST, "/half-head")).is_err());
    assert_eq!(server.requests("POST /half-head"), 1);
    assert_eq!(server.connections(), 1);
}

#[test]
fn a_reused_connection_that_closes_without_a_byte_gets_the_request_once_more() {
    let server = Server::start();
    let c = reused(&server);
    // The second connection closes without a byte as well: no third attempt.
    assert!(run(&c, request(server.port, Method::POST, "/drop")).is_err());
    assert_eq!(server.requests("POST /drop"), 2);
    assert_eq!(server.connections(), 2);
}

#[test]
fn the_same_failure_on_a_fresh_connection_is_not_sent_again() {
    let server = Server::start();
    assert!(run(&client(), request(server.port, Method::POST, "/drop")).is_err());
    assert_eq!(server.requests("POST /drop"), 1);
    assert_eq!(server.connections(), 1);
}

#[test]
fn a_server_that_closes_each_keep_alive_connection_after_its_answer_fails_no_request() {
    let server = Server::start();
    let c = client();
    // Requests back to back: each is written to the connection the last one used, or finds it closed.
    for (i, method) in [Method::GET, Method::POST, Method::GET, Method::POST, Method::POST, Method::GET].into_iter().enumerate() {
        run(&c, request(server.port, method.clone(), "/close-after")).unwrap_or_else(|e| panic!("{method} #{i}: {e}"));
    }
    // One request per connection: the one written to a dying connection was never read, the resend went to a
    // new one.
    assert_eq!(server.seen.lock().unwrap().len(), 6);
    assert_eq!(server.connections(), 6);
}
