//! The bytes of an HTTP/1 request head: a header name goes out as its author spelled it (`Request::header_case`,
//! hyper's `HeaderCaseMap`), every other name Title-Case, and no value can end its line or add a header.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderName, HeaderValue};
use pyro_net::*;

/// Answers every request with an empty 200 and sends the request head it read (up to the blank line) to `heads`.
fn start() -> (u16, mpsc::Receiver<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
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
            let _ = tx.send(head);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    (port, rx)
}

fn request(port: u16) -> Request {
    let mut req = Request::get(Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap(), Destination::Script);
    req.top_level_site = Some("http://127.0.0.1".into());
    req.origin = Some(format!("http://127.0.0.1:{port}"));
    req
}

/// Runs `req` to its end: Ok on a response, the failure's text otherwise.
fn run(req: Request) -> Result<(), String> {
    let client = NetClient::new(NetConfig { shared_asset_cache: None, ..NetConfig::default() }).unwrap();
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

fn lines(head: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(head).split("\r\n").map(str::to_owned).collect()
}

#[test]
fn a_spelled_name_goes_out_as_written_and_the_rest_title_case() {
    let (port, heads) = start();
    let mut req = request(port);
    // Two values of one name (the first one spelled), a lowercase spelling, and a name with no spelling.
    req.headers.append(HeaderName::from_static("this-is-a-test"), HeaderValue::from_static("1, 2"));
    req.header_case.push((HeaderName::from_static("this-is-a-test"), Bytes::from_static(b"THIS-is-A-test")));
    req.headers.insert(HeaderName::from_static("x-test"), HeaderValue::from_static("t"));
    req.header_case.push((HeaderName::from_static("x-test"), Bytes::from_static(b"x-test")));
    req.headers.insert(HeaderName::from_static("x-plain"), HeaderValue::from_static("p"));
    run(req).unwrap();
    let lines = lines(&heads.recv_timeout(Duration::from_secs(5)).unwrap());
    assert!(lines.contains(&"THIS-is-A-test: 1, 2".to_owned()), "{lines:?}");
    assert!(lines.contains(&"x-test: t".to_owned()), "{lines:?}");
    assert!(lines.contains(&"X-Plain: p".to_owned()), "{lines:?}");
    // The client's own headers stay Title-Case.
    assert!(lines.iter().any(|l| l.starts_with("User-Agent: ")), "{lines:?}");
    assert!(lines.iter().any(|l| l.starts_with("Accept: ")), "{lines:?}");
}

#[test]
fn a_spelling_that_is_not_the_name_adds_nothing_to_the_head() {
    let (port, heads) = start();
    let mut req = request(port);
    req.headers.insert(HeaderName::from_static("x-test"), HeaderValue::from_static("t"));
    // Another name, a name with a line break and a colon, one with a space, an empty one: none is `x-test` in
    // other letter case, so none is written.
    for evil in [&b"X-Other"[..], b"X-Test\r\nInjected: 1\r\n\r\nGET /evil HTTP/1.1", b"X-Test: 1", b"X-Test ", b""] {
        req.header_case.push((HeaderName::from_static("x-test"), Bytes::copy_from_slice(evil)));
    }
    // A spelling of a name the request does not have is not used either.
    req.header_case.push((HeaderName::from_static("x-absent"), Bytes::from_static(b"X-ABSENT")));
    run(req).unwrap();
    let head = heads.recv_timeout(Duration::from_secs(5)).unwrap();
    let lines = lines(&head);
    assert!(lines.contains(&"X-Test: t".to_owned()), "{lines:?}");
    assert!(!String::from_utf8_lossy(&head).contains("Injected"), "{lines:?}");
    assert!(!String::from_utf8_lossy(&head).contains("X-ABSENT"), "{lines:?}");
    assert_eq!(lines.iter().filter(|l| l.starts_with("GET ")).count(), 1, "{lines:?}");
}
