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
    start_with(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
}

/// As [`start`], answering with the bytes `response`.
fn start_with(response: &'static [u8]) -> (u16, mpsc::Receiver<Vec<u8>>) {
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
            let _ = stream.write_all(response);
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

#[test]
fn a_value_with_nul_cr_or_lf_is_never_written() {
    for bad in [&b"a\r\nInjected: 1"[..], b"a\nInjected: 1", b"a\rb", b"a\0b", b"\n"] {
        let (port, heads) = start();
        let mut req = request(port);
        // `HeaderValue::from_bytes` refuses these; the web API builds its values without it (Fetch allows the
        // other control bytes), so the client must not rely on the type alone.
        let value = unsafe { HeaderValue::from_maybe_shared_unchecked(Bytes::copy_from_slice(bad)) };
        req.headers.insert(HeaderName::from_static("x-test"), value);
        let err = run(req).expect_err("the request must fail");
        assert!(err.contains("ERR_FAILED"), "{err}");
        assert!(heads.recv_timeout(Duration::from_millis(300)).is_err(), "a request head was sent for {bad:?}");
    }
}

#[test]
fn other_control_bytes_in_a_value_still_go_out_as_they_are() {
    // Fetch's "header value" allows every byte but NUL, CR and LF (fetch/api/headers/header-values).
    let (port, heads) = start();
    let mut req = request(port);
    let value = unsafe { HeaderValue::from_maybe_shared_unchecked(Bytes::from_static(b"x\x01\x08\x7fx")) };
    req.headers.insert(HeaderName::from_static("x-test"), value);
    run(req).unwrap();
    let head = heads.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(head.windows(b"X-Test: x\x01\x08\x7fx\r\n".len()).any(|w| w == b"X-Test: x\x01\x08\x7fx\r\n"), "{head:?}");
}

/// The response side of the same rule: Fetch's "header value" allows every byte but NUL, CR and LF, so one control
/// byte is a header like any other, and a NUL is a network error (fetch/api/basic/header-value-null-byte,
/// fetch/h1-parsing/resources-with-0x00-in-header). A bare CR or LF cannot make a second header either.
#[test]
fn a_response_header_value_with_nul_fails_the_request_and_other_control_bytes_do_not() {
    let (port, _heads) = start_with(b"HTTP/1.1 200 OK\r\nX-Bad: a\0b\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    assert!(run(request(port)).is_err(), "a NUL in a response header is a network error");
    let (port, _heads) = start_with(b"HTTP/1.1 200 OK\r\nX-Ctl: a\x01\x08\x7fb\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let client = NetClient::new(NetConfig { shared_asset_cache: None, ..NetConfig::default() }).unwrap();
    let (tx, rx) = mpsc::channel();
    client.fetch(request(port), Box::new(move |ev| tx.send(ev).unwrap()));
    let head = loop {
        match rx.recv_timeout(Duration::from_secs(10)).expect("event") {
            ResponseEvent::Response(h) => break h,
            ResponseEvent::Failed(e) => panic!("{e}"),
            _ => {}
        }
    };
    assert_eq!(head.headers.get("x-ctl").map(|v| v.as_bytes()), Some(&b"a\x01\x08\x7fb"[..]));
}

/// A spelling that only folds to the name under Unicode rules (the Kelvin sign for `k`, the long s for `s`), with
/// the byte length of the name, is not the name in other ASCII letter case: the head keeps the Title-Case name.
#[test]
fn a_spelling_that_folds_only_under_unicode_rules_is_not_used() {
    let (port, heads) = start();
    let mut req = request(port);
    // `X-\u{212A}` is 5 bytes like `x-ktest`'s first five, and `X-\u{17F}s` is 5 bytes like `x-sss`.
    req.headers.insert(HeaderName::from_static("x-abc"), HeaderValue::from_static("t"));
    req.header_case.push((HeaderName::from_static("x-abc"), Bytes::from_static("X-\u{212A}".as_bytes())));
    req.headers.insert(HeaderName::from_static("x-sss"), HeaderValue::from_static("t"));
    req.header_case.push((HeaderName::from_static("x-sss"), Bytes::from_static("X-\u{17F}s".as_bytes())));
    run(req).unwrap();
    let head = heads.recv_timeout(Duration::from_secs(5)).unwrap();
    let lines = lines(&head);
    assert!(lines.contains(&"X-Abc: t".to_owned()) && lines.contains(&"X-Sss: t".to_owned()), "{lines:?}");
    assert!(head.iter().all(|b| b.is_ascii()), "{head:?}");
}

/// The lines hyper writes itself for a body are not doubled by a spelling of the same name: whether the request
/// has the header or not, the head has one `Content-Length`, and it is the body's length.
#[test]
fn a_spelled_content_length_is_not_written_twice() {
    for has_header in [false, true] {
        let (port, heads) = start();
        let mut req = request(port);
        req.method = http::Method::POST;
        req.body = Some(Bytes::from_static(b"payload"));
        if has_header {
            req.headers.insert(http::header::CONTENT_LENGTH, HeaderValue::from_static("7"));
        }
        req.header_case.push((http::header::CONTENT_LENGTH, Bytes::from_static(b"CONTENT-LENGTH")));
        run(req).unwrap();
        let lines = lines(&heads.recv_timeout(Duration::from_secs(5)).unwrap());
        let lengths: Vec<_> = lines.iter().filter(|l| l.to_ascii_lowercase().starts_with("content-length:")).collect();
        assert_eq!(lengths.len(), 1, "{lines:?}");
        assert!(lengths[0].ends_with(": 7"), "{lines:?}");
    }
}

fn websocket_request(port: u16, extra: http::HeaderMap) -> WebSocketRequest {
    let mut defaults = RequestDefaults::default();
    defaults.extra_headers = extra;
    WebSocketRequest {
        url: format!("ws://127.0.0.1:{port}/echo").parse().unwrap(),
        protocols: Vec::new(),
        origin: format!("http://127.0.0.1:{port}"),
        top_level_site: None,
        cross_site_ancestor: false,
        frame_id: Some("F".into()),
        csp: None,
        defaults,
    }
}

/// The WebSocket opening handshake: a header the page's context added opens as usual, and a value with CR, LF or
/// NUL stops it before one byte of the request is written (the server never sees a request).
#[test]
fn the_websocket_handshake_sends_extra_headers_and_refuses_a_value_with_a_line_break() {
    let server = crate::websocket::start_ws_server();
    let client = NetClient::new(Default::default()).unwrap();
    let mut extra = http::HeaderMap::new();
    extra.insert(HeaderName::from_static("x-spelled"), HeaderValue::from_static("v"));
    let (_, _handle, rx) = crate::websocket::open(&client, websocket_request(server.port, extra));
    assert!(matches!(crate::websocket::next(&rx), WsEvent::Open { .. }));
    assert_eq!(server.log.lock().unwrap().len(), 1);

    for bad in [&b"a\r\nInjected: 1"[..], b"a\nb", b"a\rb", b"a\0b"] {
        let mut extra = http::HeaderMap::new();
        extra.insert(
            HeaderName::from_static("x-bad"),
            unsafe { HeaderValue::from_maybe_shared_unchecked(Bytes::copy_from_slice(bad)) },
        );
        let (_, _handle, rx) = crate::websocket::open(&client, websocket_request(server.port, extra));
        loop {
            match crate::websocket::next(&rx) {
                WsEvent::Closed { failed, .. } => {
                    assert!(failed, "{bad:?}");
                    break;
                }
                WsEvent::Open { .. } => panic!("opened with {bad:?}"),
                _ => {}
            }
        }
    }
    assert_eq!(server.log.lock().unwrap().len(), 1, "no request reached the server");
}
