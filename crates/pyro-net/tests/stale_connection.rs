//! A server that closes an idle keep-alive connection right after a response, without having said so, while the
//! client already writes its next request to it: Chrome sends that request again on a new connection, once
//! (fetch/api/headers/header-values-normalize through a proxy that ends such connections).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use bytes::Bytes;
use http::Method;
use pyro_net::*;

/// Answers one request per connection (keep-alive as far as the client can tell: no `Connection: close`), then waits
/// `linger` and closes. The count is the number of requests it read, which is what it has seen of the client.
fn start(linger: Duration) -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let count = count.clone();
            std::thread::spawn(move || {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if stream.read(&mut byte).unwrap_or(0) == 0 {
                        return;
                    }
                    head.push(byte[0]);
                }
                // A body, if the request has one (`Content-Length: n`), is read before answering.
                let text = String::from_utf8_lossy(&head).to_ascii_lowercase();
                let length = text
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                let mut body = vec![0u8; length];
                let _ = stream.read_exact(&mut body);
                count.fetch_add(1, Ordering::SeqCst);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                std::thread::sleep(linger);
                // Dropping the stream with the client's next request unread resets the connection.
            });
        }
    });
    (port, seen)
}

fn request(port: u16, method: Method) -> Request {
    let mut req = Request::get(Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap(), Destination::Fetch);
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

#[test]
fn a_request_on_a_connection_the_server_just_closed_is_sent_again_once() {
    for method in [Method::GET, Method::POST] {
        let (port, seen) = start(Duration::from_millis(30));
        let client = NetClient::new(NetConfig { shared_asset_cache: None, ..NetConfig::default() }).unwrap();
        // Back to back: the next request is written while the server is still lingering on the last connection.
        for i in 0..12 {
            run(&client, request(port, method.clone())).unwrap_or_else(|e| panic!("{method} #{i}: {e}"));
        }
        // The server read each request exactly once: the one written to the dying connection was never read, and
        // the second send went to a new connection.
        assert_eq!(seen.load(Ordering::SeqCst), 12, "{method}");
    }
}

#[test]
fn a_connection_that_never_answers_is_not_asked_twice() {
    // A server that reads the request and closes without a byte: the first request of a fresh connection is not
    // sent again (the pool opened the connection for it, so it is not a reused one).
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                if stream.read(&mut byte).unwrap_or(0) == 0 {
                    break;
                }
                head.push(byte[0]);
            }
            count.fetch_add(1, Ordering::SeqCst);
        }
    });
    let client = NetClient::new(NetConfig { shared_asset_cache: None, ..NetConfig::default() }).unwrap();
    assert!(run(&client, request(port, Method::POST)).is_err());
    assert_eq!(seen.load(Ordering::SeqCst), 1);
}
