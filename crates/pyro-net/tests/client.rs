//! End-to-end tests against a local HTTP/1.1 server on an ephemeral port.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http::{header, HeaderValue, Method};
use pyro_net::*;

struct Server {
    port: u16,
    log: Arc<Mutex<Vec<String>>>,
    /// `/gated` responds only after `open_gate()`: completion under test control.
    gate: Arc<(Mutex<bool>, std::sync::Condvar)>,
}

impl Server {
    fn open_gate(&self) {
        *self.gate.0.lock().unwrap() = true;
        self.gate.1.notify_all();
    }
}

type Parsed = (String, String, Vec<(String, String)>, Vec<u8>);

fn read_request(stream: &mut TcpStream) -> Option<Parsed> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    if reader.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        reader.read_line(&mut h).ok()?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        let (k, v) = h.split_once(':')?;
        headers.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
    }
    let len = headers.iter().find(|(k, _)| k == "content-length").and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
    let mut body = vec![0; len];
    reader.read_exact(&mut body).ok()?;
    Some((method, path, headers, body))
}

fn respond(stream: &mut TcpStream, status: &str, headers: &[(&str, String)], body: &[u8]) {
    let mut out = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n", body.len());
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    let _ = stream.write_all(out.as_bytes());
    let _ = stream.write_all(body);
}

fn start_server() -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = Arc::new(Mutex::new(Vec::new()));
    let log2 = log.clone();
    let gate: Arc<(Mutex<bool>, std::sync::Condvar)> = Arc::default();
    let gate2 = gate.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let log = log2.clone();
            let gate = gate2.clone();
            std::thread::spawn(move || {
                while let Some((method, path, headers, body)) = read_request(&mut stream) {
                    let hv = |k: &str| headers.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
                    log.lock().unwrap().push(format!(
                        "{method} {path} cookie={} origin={}",
                        hv("cookie"),
                        hv("origin")
                    ));
                    match (method.as_str(), path.as_str()) {
                        // pyro: away to another origin and back to this one.
                        (_, "/away") => respond(
                            &mut stream,
                            "302 Found",
                            &[("Location", format!("http://localhost:{port}/back"))],
                            b"",
                        ),
                        (_, "/away-cookie") => respond(
                            &mut stream,
                            "302 Found",
                            &[("Location", format!("http://localhost:{port}/back-cookie"))],
                            b"",
                        ),
                        (_, "/back-cookie") => respond(
                            &mut stream,
                            "302 Found",
                            &[("Location", format!("http://127.0.0.1:{port}/cookie"))],
                            b"",
                        ),
                        // pyro: away and back to a response that sets a cookie.
                        (_, "/away-set") => respond(
                            &mut stream,
                            "302 Found",
                            &[("Location", format!("http://localhost:{port}/back-set"))],
                            b"",
                        ),
                        (_, "/back-set") => respond(
                            &mut stream,
                            "302 Found",
                            &[("Location", format!("http://127.0.0.1:{port}/set-tainted"))],
                            b"",
                        ),
                        (_, "/set-tainted") => {
                            respond(&mut stream, "200 OK", &[("Set-Cookie", "tainted=1; Path=/".into())], b"ok")
                        }
                        (_, "/back") => respond(
                            &mut stream,
                            "302 Found",
                            &[("Location", format!("http://127.0.0.1:{port}/plain"))],
                            b"",
                        ),
                        (_, "/auth-start") => respond(
                            &mut stream,
                            "302 Found",
                            &[("Location", format!("http://localhost:{port}/auth-end"))],
                            b"",
                        ),
                        ("OPTIONS", "/auth-end") => respond(
                            &mut stream,
                            "204 No Content",
                            &[
                                ("Access-Control-Allow-Origin", hv("origin")),
                                ("Access-Control-Allow-Headers", "authorization".into()),
                            ],
                            b"",
                        ),
                        (_, "/auth-end") => respond(
                            &mut stream,
                            "200 OK",
                            &[("Access-Control-Allow-Origin", hv("origin"))],
                            hv("authorization").as_bytes(),
                        ),

                        (_, "/reason") => respond(&mut stream, "200 UNICORNSWIN", &[], b"x"),
                        (_, "/plain") => respond(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "text/plain; charset=utf-8".into())],
                            b"hello",
                        ),
                        (_, "/orb-html") => respond(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "text/html".into())],
                            b"<!DOCTYPE html><title>secret</title>",
                        ),
                        (_, "/orb-html-cached") => respond(
                            &mut stream,
                            "200 OK",
                            &[
                                ("Content-Type", "text/html".into()),
                                ("Cache-Control", "public, max-age=3600".into()),
                                ("Access-Control-Allow-Origin", "*".into()),
                            ],
                            b"<!DOCTYPE html><title>secret</title>",
                        ),
                        // Texts JavaScriptCore's parser takes exponential time and memory on (a syntax error
                        // under nested `[` or `(a=[`): ORB must decide them without parsing.
                        (_, "/orb-hostile-brackets") => {
                            respond(&mut stream, "200 OK", &[("Content-Type", "text/plain".into())], "[".repeat(60_000).as_bytes())
                        }
                        (_, "/orb-hostile-arrows") => respond(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "application/octet-stream".into())],
                            "(a=[".repeat(5_000).as_bytes(),
                        ),
                        (_, "/orb-hostile-nested") => respond(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "text/plain".into())],
                            format!("{}1{}=>0", "(a=".repeat(60_000), ")".repeat(60_000)).as_bytes(),
                        ),
                        (_, "/orb-404-json") => respond(
                            &mut stream,
                            "404 Not Found",
                            &[("Content-Type", "application/json".into())],
                            b"{\"error\": {\"code\": 404}}",
                        ),
                        // A media resource: its start sniffs as audio; a range into it is a 206 that does
                        // not start at byte 0 and is not media by its own bytes.
                        (_, "/orb-media") => {
                            if hv("range").strip_prefix("bytes=").is_some_and(|r| !r.starts_with("0-")) {
                                respond(&mut stream, "206 Partial Content", &[("Content-Range", "bytes 6-11/12".into())], b"middle")
                            } else {
                                respond(&mut stream, "200 OK", &[], b"ID3\x04\0\0middle")
                            }
                        }
                        (_, "/orb-js") => respond(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "text/javascript".into())],
                            b"window.ok = true;",
                        ),
                        (_, "/orb-nosniff") => respond(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "text/plain".into()), ("X-Content-Type-Options", "nosniff".into())],
                            b"secret",
                        ),
                        (_, "/gzip") => {
                            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                            e.write_all(&b"zipped ".repeat(1000)).unwrap();
                            let z = e.finish().unwrap();
                            respond(&mut stream, "200 OK", &[("Content-Encoding", "gzip".into())], &z);
                        }
                        (_, "/redirect") => respond(&mut stream, "302 Found", &[("Location", "/plain".into())], b""),
                        (_, "/loop") => respond(&mut stream, "302 Found", &[("Location", "/loop".into())], b""),
                        ("POST", "/see-other") => {
                            respond(&mut stream, "303 See Other", &[("Location", "/echo".into())], b"")
                        }
                        (_, "/echo") => {
                            let b = format!("{method} {}", String::from_utf8_lossy(&body));
                            respond(&mut stream, "200 OK", &[], b.as_bytes())
                        }
                        (_, "/set-cookie") => respond(
                            &mut stream,
                            "200 OK",
                            &[("Set-Cookie", "sid=abc; Path=/; HttpOnly".into()), ("Set-Cookie", "theme=dark".into())],
                            b"ok",
                        ),
                        (_, "/cookie") => respond(&mut stream, "200 OK", &[], hv("cookie").as_bytes()),
                        // Clear-Site-Data: a response that also sets a cookie, a redirect that carries the header
                        // (only the final response counts) and a redirect to the clearing response.
                        (_, "/csd") => respond(
                            &mut stream,
                            "200 OK",
                            &[("Set-Cookie", "sid=1; Path=/".into()), ("Clear-Site-Data", "\"cookies\", \"storage\"".into())],
                            b"ok",
                        ),
                        (_, "/csd-bare") => {
                            respond(&mut stream, "200 OK", &[("Clear-Site-Data", "\"cookies\", \"storage\"".into())], b"ok")
                        }
                        (_, "/csd-redirect") => respond(
                            &mut stream,
                            "302 Found",
                            &[("Location", "/plain".into()), ("Clear-Site-Data", "\"cookies\", \"storage\"".into())],
                            b"",
                        ),
                        (_, "/to-csd") => respond(&mut stream, "302 Found", &[("Location", "/csd".into())], b""),
                        (_, "/no-referrer-redirect") => respond(
                            &mut stream,
                            "302 Found",
                            &[("Location", "/headers".into()), ("Referrer-Policy", "unknown, no-referrer".into())],
                            b"",
                        ),
                        (_, "/back-redirect") => respond(
                            &mut stream,
                            "302 Found",
                            &[("Location", format!("http://127.0.0.1:{port}/headers"))],
                            b"",
                        ),
                        (_, "/cross-redirect") => respond(
                            &mut stream,
                            "302 Found",
                            &[("Location", format!("http://localhost:{port}/headers"))],
                            b"",
                        ),
                        (_, "/headers") => {
                            let all: String = headers.iter().map(|(k, v)| format!("{k}: {v}\n")).collect();
                            respond(&mut stream, "200 OK", &[], all.as_bytes())
                        }
                        ("OPTIONS", "/api") => respond(
                            &mut stream,
                            "204 No Content",
                            &[
                                ("Access-Control-Allow-Origin", hv("origin")),
                                ("Access-Control-Allow-Credentials", "true".into()),
                                ("Access-Control-Allow-Methods", "GET, PUT".into()),
                                ("Access-Control-Allow-Headers", "content-type, x-token".into()),
                                ("Access-Control-Max-Age", "60".into()),
                            ],
                            b"",
                        ),
                        (_, "/api") => respond(
                            &mut stream,
                            "200 OK",
                            &[
                                ("Access-Control-Allow-Origin", hv("origin")),
                                ("Access-Control-Allow-Credentials", "true".into()),
                            ],
                            format!("{method} {}", hv("x-token")).as_bytes(),
                        ),
                        (_, "/no-cors-headers") => respond(&mut stream, "200 OK", &[], b"secret"),
                        (_, "/gated") => {
                            let (open, cv) = &*gate;
                            let mut open = open.lock().unwrap();
                            while !*open {
                                open = cv.wait(open).unwrap();
                            }
                            drop(open);
                            respond(&mut stream, "200 OK", &[], b"released");
                        }
                        // A `text/plain` body whose first bytes are sent at once and whose rest waits for
                        // `open_gate()` (a trickled response): ORB must not hold a no-cors fetch()'s head.
                        (_, "/orb-trickle") => {
                            let body = b"words, just words and nothing else";
                            let head = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(head.as_bytes());
                            let _ = stream.write_all(&body[..5]);
                            let _ = stream.flush();
                            let (open, cv) = &*gate;
                            let mut open = open.lock().unwrap();
                            while !*open {
                                open = cv.wait(open).unwrap();
                            }
                            drop(open);
                            let _ = stream.write_all(&body[5..]);
                        }
                        (_, "/slow") => {
                            std::thread::sleep(Duration::from_secs(5));
                            respond(&mut stream, "200 OK", &[], b"late");
                        }
                        _ => respond(&mut stream, "404 Not Found", &[], b"nope"),
                    }
                }
            });
        }
    });
    Server { port, log, gate }
}

#[test]
fn blob_requests_serve_the_object_whole_or_by_single_range() {
    let c = NetClient::new(NetConfig::default()).unwrap();
    let blob = BlobBody { bytes: Bytes::from_static(b"A simple Hello, World! example"), mime: "text/plain".into() };
    let request = |range: Option<&str>, method: Method| {
        let mut r = Request::get(Url::parse("blob:http://a.test/9f0d").unwrap(), Destination::Xhr);
        r.method = method;
        r.blob = Some(blob.clone());
        if let Some(range) = range {
            r.headers.insert(header::RANGE, HeaderValue::from_str(range).unwrap());
        }
        r
    };
    let (kinds, head, body, error) = collect(&c, request(None, Method::GET));
    assert_eq!(kinds, ["response 200", "finished"]);
    assert!(error.is_none());
    let head = head.unwrap();
    assert_eq!(head.headers[header::CONTENT_TYPE], "text/plain");
    assert_eq!(head.headers[header::CONTENT_LENGTH], "30");
    assert!(!head.headers.contains_key(header::CONTENT_RANGE));
    assert_eq!(head.kind, ResponseKind::Basic);
    assert_eq!(body, b"A simple Hello, World! example");

    for (range, content_range, expected) in [
        ("bytes=9-21", "bytes 9-21/30", "Hello, World!"),
        ("bytes \t =\t 23-", "bytes 23-29/30", "example"),
        ("bytes=-\t 7", "bytes 23-29/30", "example"),
        ("bytes=4-100000000000", "bytes 4-29/30", "mple Hello, World! example"),
    ] {
        let (kinds, head, body, _) = collect(&c, request(Some(range), Method::GET));
        assert_eq!(kinds, ["response 206", "finished"], "{range}");
        let head = head.unwrap();
        assert_eq!(head.status_text, "Partial Content");
        assert_eq!(head.headers[header::CONTENT_RANGE], content_range, "{range}");
        assert_eq!(head.headers[header::CONTENT_LENGTH], expected.len().to_string(), "{range}");
        assert_eq!(body, expected.as_bytes(), "{range}");
    }
    for range in ["", "bytes", "byte=0-", "bytes=0-5,15-", "bytes=-", "bytes=10-5", "bytes=30-", "bytes=-0"] {
        let (kinds, head, _, error) = collect(&c, request(Some(range), Method::GET));
        assert_eq!(kinds, ["failed"], "{range}");
        assert!(head.is_none() && matches!(error, Some(NetError::Other(_))), "{range}");
    }
    // Only GET; a URL the caller could not resolve is a revoked one.
    let (kinds, ..) = collect(&c, request(None, Method::POST));
    assert_eq!(kinds, ["failed"]);
    let mut revoked = request(None, Method::GET);
    revoked.blob = None;
    let (kinds, _, _, error) = collect(&c, revoked);
    assert_eq!(kinds, ["failed"]);
    assert!(matches!(error, Some(NetError::Other(m)) if m.contains("revoked")));
    // An untyped blob still carries its (empty) Content-Type.
    let mut untyped = request(None, Method::GET);
    untyped.blob = Some(BlobBody { bytes: Bytes::from_static(b"x"), mime: String::new() });
    let (_, head, _, _) = collect(&c, untyped);
    assert_eq!(head.unwrap().headers[header::CONTENT_TYPE], "");
}

#[test]
fn head_of_a_data_url_has_headers_and_no_body() {
    let c = NetClient::new(NetConfig::default()).unwrap();
    let mut r = Request::get(Url::parse("data:text/plain,hi%20there").unwrap(), Destination::Xhr);
    r.method = Method::HEAD;
    let (kinds, head, body, _) = collect(&c, r);
    assert_eq!(kinds, ["response 200", "finished"]);
    assert_eq!(head.unwrap().headers[header::CONTENT_TYPE], "text/plain");
    assert!(body.is_empty());
}

fn url(s: &Server, path: &str) -> Url {
    Url::parse(&format!("http://127.0.0.1:{}{}", s.port, path)).unwrap()
}

pub(crate) fn collect(
    client: &NetClient,
    req: Request,
) -> (Vec<String>, Option<ResponseHead>, Vec<u8>, Option<NetError>) {
    let (tx, rx) = mpsc::channel();
    client.fetch(req, Box::new(move |ev| tx.send(ev).unwrap()));
    let mut kinds = Vec::new();
    let mut head = None;
    let mut body = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_secs(10)).expect("event") {
            ResponseEvent::EarlyHints { .. } => {}
            ResponseEvent::Redirect { to, .. } => kinds.push(format!("redirect {}", to.path())),
            ResponseEvent::Response(h) => {
                kinds.push(format!("response {}", h.status.as_u16()));
                head = Some(h);
            }
            ResponseEvent::Data(d) => body.extend_from_slice(&d),
            ResponseEvent::Finished { .. } => {
                kinds.push("finished".into());
                return (kinds, head, body, None);
            }
            ResponseEvent::Failed(e) => {
                kinds.push("failed".into());
                return (kinds, head, body, Some(e));
            }
        }
    }
}

#[test]
fn plain_gzip_redirect_and_errors() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let (k, h, b, _) = collect(&c, Request::get(url(&s, "/plain"), Destination::Fetch));
    assert_eq!(k, ["response 200", "finished"]);
    let h = h.unwrap();
    assert_eq!((h.mime.as_str(), h.charset.as_deref()), ("text/plain", Some("utf-8")));
    assert_eq!(b, b"hello");

    let (_, _, b, _) = collect(&c, Request::get(url(&s, "/gzip"), Destination::Fetch));
    assert_eq!(b, b"zipped ".repeat(1000));

    let (k, h, b, _) = collect(&c, Request::get(url(&s, "/redirect"), Destination::Document));
    assert_eq!(k, ["redirect /plain", "response 200", "finished"]);
    assert!(h.unwrap().redirected);
    assert_eq!(b, b"hello");

    let (_, _, _, e) = collect(&c, Request::get(url(&s, "/loop"), Destination::Fetch));
    assert_eq!(e, Some(NetError::TooManyRedirects));

    let mut post = Request::get(url(&s, "/see-other"), Destination::Fetch);
    post.method = Method::POST;
    post.body = Some(Bytes::from_static(b"payload"));
    let (_, _, b, _) = collect(&c, post);
    assert_eq!(b, b"GET ", "303 switches to GET without body");

    let (_, _, _, e) = collect(&c, Request::get(Url::parse("http://127.0.0.1:1/").unwrap(), Destination::Fetch));
    assert_eq!(e, Some(NetError::ConnectionRefused));

    let (k, _, b, _) = collect(&c, Request::get(Url::parse("data:text/plain,hi%20there").unwrap(), Destination::Fetch));
    assert_eq!(k, ["response 200", "finished"]);
    assert_eq!(b, b"hi there");
}

#[test]
fn cookies_roundtrip() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    collect(&c, Request::get(url(&s, "/set-cookie"), Destination::Document));
    let (_, _, b, _) = collect(&c, Request::get(url(&s, "/cookie"), Destination::Document));
    assert_eq!(String::from_utf8(b).unwrap(), "sid=abc; theme=dark");
    let doc_cookie = c.cookies().lock().unwrap().document_cookie(&url(&s, "/"), pyro_net::cookies::now_secs());
    assert_eq!(doc_cookie, "theme=dark", "HttpOnly hidden from script");
    let mut omit = Request::get(url(&s, "/cookie"), Destination::Fetch);
    omit.credentials = Credentials::Omit;
    let (_, _, b, _) = collect(&c, omit);
    assert!(b.is_empty());
}

#[test]
fn cors_preflight_and_rejection() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let origin = "http://localhost:5173".to_string();
    let mut req = Request::get(url(&s, "/api"), Destination::Fetch);
    req.method = Method::PUT;
    req.origin = Some(origin.clone());
    req.credentials = Credentials::Include;
    req.headers.insert("x-token", "t1".parse().unwrap());
    let (k, h, b, e) = collect(&c, req.clone());
    assert_eq!(e, None, "{k:?}");
    assert_eq!(h.unwrap().kind, ResponseKind::Cors);
    assert_eq!(b, b"PUT t1");
    // Second request uses the preflight cache (max-age 60).
    collect(&c, req.clone());
    let log = s.log.lock().unwrap().clone();
    assert_eq!(log.iter().filter(|l| l.starts_with("OPTIONS /api")).count(), 1, "{log:?}");
    assert!(log.iter().any(|l| l.starts_with("PUT /api") && l.contains("origin=http://localhost:5173")));

    // Disallowed method fails the preflight.
    let mut del = req.clone();
    del.method = Method::DELETE;
    let (_, _, _, e) = collect(&c, del);
    assert!(matches!(e, Some(NetError::Cors(_))), "{e:?}");

    // Missing ACAO fails the response check and exposes nothing.
    let mut nocors = Request::get(url(&s, "/no-cors-headers"), Destination::Fetch);
    nocors.origin = Some(origin);
    let (k, _, b, e) = collect(&c, nocors);
    assert!(matches!(e, Some(NetError::Cors(_))));
    assert_eq!(k, ["failed"]);
    assert!(b.is_empty());
}

#[test]
fn cancel_and_observer() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let events = c.subscribe();
    let (tx, rx) = mpsc::channel();
    let id = c.fetch(Request::get(url(&s, "/slow"), Destination::Xhr), Box::new(move |ev| tx.send(ev).unwrap()));
    std::thread::sleep(Duration::from_millis(100));
    c.cancel(id);
    match rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        ResponseEvent::Failed(NetError::Aborted) => {}
        other => panic!("unexpected {other:?}"),
    }
    let mut kinds = Vec::new();
    while let Ok(ev) = events.try_recv() {
        kinds.push(match ev {
            NetEvent::RequestWillBeSent { request, .. } => format!("will {}", request.url.path()),
            NetEvent::LoadingFailed { canceled, .. } => format!("failed canceled={canceled}"),
            other => format!("{other:?}"),
        });
    }
    assert_eq!(kinds, ["will /slow", "failed canceled=true"]);

    // Interceptor fulfills without touching the network.
    struct Fulfill;
    impl Interceptor for Fulfill {
        fn paused(&self, _req: PausedRequest, reply: tokio::sync::oneshot::Sender<InterceptDecision>) {
            let _ = reply.send(InterceptDecision::Fulfill {
                status: 201,
                headers: Default::default(),
                body: Bytes::from_static(b"mock"),
            });
        }
    }
    c.set_interceptor(Some(Arc::new(Fulfill)));
    let (k, _, b, _) = collect(&c, Request::get(url(&s, "/plain"), Destination::Fetch));
    assert_eq!(k, ["response 201", "finished"]);
    assert_eq!(b, b"mock");
}

#[test]
fn drop_fails_in_flight_requests() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let events = c.subscribe();
    let (tx, rx) = mpsc::channel();
    c.fetch(Request::get(url(&s, "/slow"), Destination::Fetch), Box::new(move |ev| tx.send(ev).unwrap()));
    std::thread::sleep(Duration::from_millis(100));
    drop(c);
    match rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        ResponseEvent::Failed(NetError::Aborted) => {}
        other => panic!("unexpected {other:?}"),
    }
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err(), "exactly one terminal event");
    let mut failures = 0;
    loop {
        match events.try_recv() {
            Ok(NetEvent::LoadingFailed {
                error: NetError::Aborted,
                canceled: true,
                destination: Destination::Fetch,
                ..
            }) => failures += 1,
            Ok(NetEvent::RequestWillBeSent { .. }) => {}
            Err(SubscriptionError::Closed) => break,
            other => panic!("unexpected shutdown observation {other:?}"),
        }
    }
    assert_eq!(failures, 1);
}

/// Polls until the client's I/O loop has stopped (its observers are closed).
fn wait_until_stopped(events: &NetSubscription) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match events.try_recv() {
            Err(SubscriptionError::Closed) => return,
            Err(SubscriptionError::Empty) => {
                assert!(std::time::Instant::now() < deadline, "the I/O loop is still running");
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => {}
        }
    }
}

#[test]
fn last_handle_dropped_by_a_sink_stops_the_client_from_its_own_thread() {
    // A sink that owns a handle, as any `Send` owner may: once every other
    // handle is gone, the client is dropped where pyro-net drops the sink.
    struct Holder {
        client: Option<NetClient>,
        dropped_on: mpsc::Sender<std::thread::ThreadId>,
    }
    impl Drop for Holder {
        fn drop(&mut self) {
            // A panic in the client's drop unwinds past the send.
            self.client.take();
            let _ = self.dropped_on.send(std::thread::current().id());
        }
    }
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let events = c.subscribe();
    let (dropped_on, dropped) = mpsc::channel();
    let holder = Holder { client: Some(c.clone()), dropped_on };
    c.fetch(
        Request::get(url(&s, "/gated"), Destination::Fetch),
        Box::new(move |_| {
            let _ = &holder;
        }),
    );
    drop(c);
    s.open_gate();
    let thread = dropped.recv_timeout(Duration::from_secs(5)).expect("the I/O thread dropped the client");
    assert_ne!(thread, std::thread::current().id(), "the sink's handle was the last one");
    wait_until_stopped(&events);
}

#[test]
fn canceller_cancels_and_does_not_keep_the_client_alive() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let events = c.subscribe();
    let canceller = c.canceller();
    let (tx, rx) = mpsc::channel();
    let id = c.fetch(Request::get(url(&s, "/gated"), Destination::Fetch), Box::new(move |ev| tx.send(ev).unwrap()));
    canceller.cancel(id);
    match rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        ResponseEvent::Failed(NetError::Aborted) => {}
        other => panic!("unexpected {other:?}"),
    }
    // A sink that owns a canceller: dropping the client still ends its
    // requests at once, and the canceller then does nothing.
    let (tx, rx) = mpsc::channel();
    let owned = canceller.clone();
    c.fetch(
        Request::get(url(&s, "/gated"), Destination::Fetch),
        Box::new(move |ev| {
            let _ = &owned;
            tx.send(ev).unwrap()
        }),
    );
    drop(c);
    match rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        ResponseEvent::Failed(NetError::Aborted) => {}
        other => panic!("unexpected {other:?}"),
    }
    wait_until_stopped(&events);
    canceller.cancel(id);
    s.open_gate();
}

#[test]
fn regression_opaque_origin_requires_cors() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let mut r = Request::get(url(&s, "/no-cors-headers"), Destination::Fetch);
    r.origin = Some("null".into());
    let (_, h, b, e) = collect(&c, r);
    assert!(matches!(e, Some(NetError::Cors(_))), "opaque origin exposed head={h:?} body={b:?} err={e:?}");
}
#[test]
fn regression_same_origin_mode_blocks_cross_origin() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let mut r = Request::get(url(&s, "/no-cors-headers"), Destination::Fetch);
    r.origin = Some("http://localhost:1".into());
    r.mode = RequestMode::SameOrigin;
    let (_, h, b, e) = collect(&c, r);
    assert!(e.is_some(), "same-origin request exposed head={h:?} body={b:?}");
}
#[test]
fn regression_nocors_sameorigin_credentials() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    c.cookies().lock().unwrap().set_from_header(
        &url(&s, "/"),
        "sid=secret; Path=/",
        pyro_net::cookies::Access::Http,
        pyro_net::cookies::now_secs(),
    );
    let mut r = Request::get(url(&s, "/cookie"), Destination::Fetch);
    r.origin = Some("http://127.0.0.1:1".into());
    r.mode = RequestMode::NoCors;
    let (_, _, b, e) = collect(&c, r);
    assert_eq!(e, None);
    assert!(b.is_empty(), "cross-origin SameOrigin credentials sent {}", String::from_utf8_lossy(&b));
}
/// Opaque Response Blocking: a no-cors cross-origin response a page would consume as a script,
/// image or `fetch()` result fails when it is HTML or `nosniff` text, with no response head and
/// no body delivered; a script and a same-origin response go through, whatever their type.
#[test]
fn opaque_response_blocking() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let cross = |path: &str, destination: Destination| {
        let mut r = Request::get(url(&s, path), destination);
        r.origin = Some("http://localhost:1".into());
        r.mode = RequestMode::NoCors;
        collect(&c, r)
    };
    for destination in [Destination::Script, Destination::Image] {
        let (kinds, head, body, e) = cross("/orb-html", destination);
        assert_eq!(e, Some(NetError::Blocked(pyro_net::orb::BLOCKED.into())), "{destination:?} {kinds:?}");
        assert!(head.is_none() && body.is_empty(), "{destination:?}: a blocked response delivers nothing: {kinds:?}");
    }
    let (_, _, _, e) = cross("/orb-nosniff", Destination::Script);
    assert_eq!(e, Some(NetError::Blocked(pyro_net::orb::BLOCKED.into())));
    // A blocked `no-cors` fetch() is not an error (Chrome resolves it): an opaque response with an
    // empty body, so no bytes of the blocked response exist for a service worker to hand on. That
    // is the HTML, a 404 JSON (wptserve's, for a missing file) and `nosniff` text.
    for path in ["/orb-html", "/orb-404-json", "/orb-nosniff"] {
        let (_, head, body, e) = cross(path, Destination::Fetch);
        assert_eq!(e, None, "{path}");
        assert_eq!(head.expect("a response").kind, ResponseKind::Opaque, "{path}");
        assert!(body.is_empty(), "{path}: a blocked fetch keeps no body");
    }
    // ... and reports no size: Resource Timing takes `Finished`'s lengths, and the other site's
    // `Timing-Allow-Origin` would show a blocked response's size (Chrome reports 0, 0, 0).
    for path in ["/orb-html", "/orb-404-json", "/orb-nosniff"] {
        let mut r = Request::get(url(&s, path), Destination::Fetch);
        r.origin = Some("http://localhost:1".into());
        r.mode = RequestMode::NoCors;
        let (tx, rx) = mpsc::channel();
        c.fetch(r, Box::new(move |ev| tx.send(ev).unwrap()));
        loop {
            match rx.recv_timeout(Duration::from_secs(10)).expect("event") {
                ResponseEvent::Finished { encoded_len, decoded_len } => {
                    assert_eq!((encoded_len, decoded_len), (0, 0), "{path}: a blocked fetch reports no size");
                    break;
                }
                ResponseEvent::Failed(e) => panic!("{path}: {e:?}"),
                _ => {}
            }
        }
    }
    // A fetch the check allows keeps its (opaque) bytes for the service worker that relays them.
    let (_, _, body, e) = cross("/orb-js", Destination::Fetch);
    assert_eq!((e, body), (None, b"window.ok = true;".to_vec()));
    // An element's request for an error page: blocked.
    let (_, _, _, e) = cross("/orb-404-json", Destination::Script);
    assert_eq!(e, Some(NetError::Blocked(pyro_net::orb::BLOCKED.into())));
    // JavaScript, and a type that is not protected (`text/plain` that is no markup or JSON).
    let (_, head, body, e) = cross("/orb-js", Destination::Script);
    assert_eq!(e, None);
    assert_eq!(head.expect("a response").kind, ResponseKind::Opaque);
    assert_eq!(body, b"window.ok = true;");
    let (_, _, body, e) = cross("/plain", Destination::Fetch);
    assert_eq!((e, body), (None, b"hello".to_vec()));
    // An opaque origin ("null": a sandboxed document, a `data:` page) is the same origin as
    // nothing, not even the server it came from: its no-cors responses are opaque and checked.
    let opaque_origin = |path: &str| {
        let mut r = Request::get(url(&s, path), Destination::Script);
        r.origin = Some("null".into());
        r.mode = RequestMode::NoCors;
        collect(&c, r)
    };
    let (_, _, _, e) = opaque_origin("/orb-html");
    assert_eq!(e, Some(NetError::Blocked(pyro_net::orb::BLOCKED.into())));
    let (_, head, body, e) = opaque_origin("/orb-js");
    assert_eq!(e, None);
    assert_eq!(head.expect("a response").kind, ResponseKind::Opaque);
    assert_eq!(body, b"window.ok = true;");
    // A request with no initiator at all is the browser's own: nothing to protect.
    let mut own = Request::get(url(&s, "/orb-html"), Destination::Script);
    own.mode = RequestMode::NoCors;
    let (_, _, body, e) = collect(&c, own);
    assert_eq!(e, None);
    assert!(!body.is_empty());
    // Same-origin and CORS responses are not opaque: nothing to block.
    let mut same = Request::get(url(&s, "/orb-html"), Destination::Script);
    same.origin = Some(url(&s, "/").origin().ascii_serialization());
    same.mode = RequestMode::NoCors;
    let (_, _, body, e) = collect(&c, same);
    assert_eq!(e, None);
    assert!(!body.is_empty());
    // The stored copy of an allowed response is judged again for a request that blocks it: the
    // page's CORS fetch of a document stores it (`max-age`; the cache is partitioned by the page's
    // site and origin), and its no-cors `<script>` of the same URL is then served from the cache.
    let from_page = |destination: Destination, mode: RequestMode| {
        let mut r = Request::get(url(&s, "/orb-html-cached"), destination);
        r.top_level_site = Some("http://localhost".into());
        r.origin = Some("http://localhost:1".into());
        r.mode = mode;
        r
    };
    let (_, head, body, e) = collect(&c, from_page(Destination::Fetch, RequestMode::Cors));
    assert_eq!(e, None);
    assert_eq!(head.expect("a response").kind, ResponseKind::Cors);
    assert!(!body.is_empty());
    let (_, head, _, e) = collect(&c, from_page(Destination::Script, RequestMode::NoCors));
    assert_eq!(e, Some(NetError::Blocked(pyro_net::orb::BLOCKED.into())));
    assert!(head.is_none());
    let hits = s.log.lock().unwrap().iter().filter(|l| l.contains("/orb-html-cached")).count();
    assert_eq!(hits, 1, "the script request was answered from the cache, not the network");
}
/// The record of URLs that sniffed as media belongs to one client (one browser context): a
/// media element's range request into a URL is let through as "subsequent" only where that same
/// client saw the URL's start sniff as media. Another client's range request for the URL is an
/// initial one, and a 206 that does not start at byte 0 is blocked.
#[test]
fn opaque_response_blocking_media_record_is_per_client() {
    let s = start_server();
    let media = |c: &NetClient, range: Option<&str>| {
        let mut r = Request::get(url(&s, "/orb-media"), Destination::Video);
        r.origin = Some("http://localhost:1".into());
        r.mode = RequestMode::NoCors;
        if let Some(range) = range {
            r.headers.insert(header::RANGE, HeaderValue::from_str(range).unwrap());
        }
        collect(c, r)
    };
    let a = NetClient::new(NetConfig::default()).unwrap();
    let b = NetClient::new(NetConfig::default()).unwrap();
    // Before A saw the start, its own range request is an initial one too.
    let (_, _, _, e) = media(&a, Some("bytes=6-"));
    assert_eq!(e, Some(NetError::Blocked(pyro_net::orb::BLOCKED.into())));
    let (_, head, body, e) = media(&a, None);
    assert_eq!(e, None);
    assert_eq!(head.expect("a response").status.as_u16(), 200);
    assert_eq!(body, b"ID3\x04\0\0middle");
    let (_, head, body, e) = media(&a, Some("bytes=6-"));
    assert_eq!(e, None, "A's range request into the media it started");
    assert_eq!(head.expect("a response").status.as_u16(), 206);
    assert_eq!(body, b"middle");
    // B never saw the start: what A played does not vouch for B's request.
    let (_, head, body, e) = media(&b, Some("bytes=6-"));
    assert_eq!(e, Some(NetError::Blocked(pyro_net::orb::BLOCKED.into())));
    assert!(head.is_none() && body.is_empty());
    // And still so with A gone and a new client made.
    drop(a);
    let c = NetClient::new(NetConfig::default()).unwrap();
    let (_, _, _, e) = media(&c, Some("bytes=6-"));
    assert_eq!(e, Some(NetError::Blocked(pyro_net::orb::BLOCKED.into())));
}
/// A no-cors `fetch()` of a trickled `text/plain` body gets its (opaque) response before the body
/// ends, as in Chrome (it resolved after 10 ms where holding the head for a whole-body check took
/// the whole trickle): asserted by ordering, the server releases the rest only after the head
/// arrived. A `<script>` of the same response waits for its sniff window, as it must.
#[test]
fn opaque_fetch_head_is_not_held_for_the_body() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let (tx, rx) = mpsc::channel();
    let mut r = Request::get(url(&s, "/orb-trickle"), Destination::Fetch);
    r.origin = Some("http://localhost:1".into());
    r.mode = RequestMode::NoCors;
    c.fetch(r, Box::new(move |ev| tx.send(ev).unwrap()));
    match rx.recv_timeout(Duration::from_secs(10)).expect("the head, before the body ends") {
        ResponseEvent::Response(head) => assert_eq!(head.kind, ResponseKind::Opaque),
        other => panic!("unexpected {other:?}"),
    }
    // The body's rest has not been sent yet: nothing else can have arrived.
    assert!(rx.try_recv().is_err());
    s.open_gate();
    let mut body = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_secs(10)).expect("event") {
            ResponseEvent::Data(d) => body.extend_from_slice(&d),
            ResponseEvent::Finished { .. } => break,
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(body, b"words, just words and nothing else");
}

/// A cross-origin `text/plain` body that stalls a JavaScript parser (the 180 KB `(a=(a=...=>0` and
/// the `[` and `(a=[` runs) is decided at once and neither wedges the network thread nor the
/// decisions after it: an ordinary script and an unrelated request on the same client still
/// complete (completion is asserted, not time). ORB has no JavaScript parser to stall: it
/// answers from the first bytes and a bounded JSON check.
#[test]
fn opaque_response_blocking_survives_parser_stalling_bodies() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let cross = |path: &str, destination: Destination| {
        let mut r = Request::get(url(&s, path), destination);
        r.origin = Some("http://localhost:1".into());
        r.mode = RequestMode::NoCors;
        collect(&c, r)
    };
    for path in ["/orb-hostile-brackets", "/orb-hostile-arrows", "/orb-hostile-nested"] {
        // Not HTML, XML or JSON: decided as a body that is no protected type (allowed, as in Chrome).
        let (_, head, body, e) = cross(path, Destination::Script);
        assert_eq!(e, None, "{path}");
        assert_eq!(head.expect("a response").kind, ResponseKind::Opaque, "{path}");
        assert!(!body.is_empty(), "{path}");
        let (_, _, body, e) = cross("/orb-js", Destination::Script);
        assert_eq!((e, body), (None, b"window.ok = true;".to_vec()), "an ordinary script after {path}");
        let (_, _, body, e) = collect(&c, Request::get(url(&s, "/plain"), Destination::Fetch));
        assert_eq!((e, body), (None, b"hello".to_vec()), "an unrelated request after {path}");
    }
}
#[test]
fn regression_authorization_stripped_on_cross_origin_redirect() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let mut r = Request::get(url(&s, "/auth-start"), Destination::Fetch);
    r.origin = Some(url(&s, "/").origin().ascii_serialization());
    r.headers.insert("authorization", "Bearer secret".parse().unwrap());
    let (_, _, b, e) = collect(&c, r);
    assert_eq!(e, None);
    assert!(b.is_empty(), "redirect leaked {}", String::from_utf8_lossy(&b));
}
/// Fetch "response tainting": a no-cors request that went to another origin is opaque from
/// then on, even when its redirect chain ends back at its own origin (so Subresource Integrity
/// refuses it, and a canvas is tainted by it). The final hop's origin alone decided.
#[test]
fn a_no_cors_redirect_chain_through_another_origin_is_opaque() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let mut r = Request::get(url(&s, "/away"), Destination::Image);
    r.origin = Some(url(&s, "/").origin().ascii_serialization());
    let (kinds, head, _, e) = collect(&c, r);
    assert_eq!(e, None, "{kinds:?}");
    let head = head.expect("a response");
    assert_eq!(head.url.host_str(), Some("127.0.0.1"), "back at its own origin");
    assert_eq!(head.kind, ResponseKind::Opaque, "{kinds:?}");
    // Without the detour it is basic.
    let mut r = Request::get(url(&s, "/plain"), Destination::Image);
    r.origin = Some(url(&s, "/").origin().ascii_serialization());
    assert_eq!(collect(&c, r).1.expect("a response").kind, ResponseKind::Basic);
}
/// Fetch: credentials mode "same-origin" includes credentials only while the response tainting
/// is "basic". A no-cors request whose chain went to another origin and back sends no cookie on
/// its last, same-origin hop (as Chrome); the hop's origin alone decided.
#[test]
fn same_origin_credentials_follow_the_response_tainting() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    collect(&c, Request::get(url(&s, "/set-cookie"), Destination::Document));
    let origin = url(&s, "/").origin().ascii_serialization();
    let mut direct = Request::get(url(&s, "/cookie"), Destination::Image);
    direct.origin = Some(origin.clone());
    direct.credentials = Credentials::SameOrigin;
    assert_eq!(String::from_utf8(collect(&c, direct).2).unwrap(), "sid=abc; theme=dark");
    let mut detour = Request::get(url(&s, "/away-cookie"), Destination::Image);
    detour.origin = Some(origin);
    detour.credentials = Credentials::SameOrigin;
    let (kinds, head, body, e) = collect(&c, detour);
    assert_eq!(e, None, "{kinds:?}");
    assert_eq!(head.expect("a response").url.host_str(), Some("127.0.0.1"));
    assert_eq!(String::from_utf8(body).unwrap(), "", "no cookie once the tainting is opaque");
}
/// The cookies a hop stores follow the same decision as the cookies it sends: a no-cors request
/// whose chain went to another origin stores no `Set-Cookie` of its last, same-origin hop (its
/// response tainting is opaque); the same response fetched directly does. The store checked the
/// hop's origin alone (security review cycles 2-3, 2a).
#[test]
fn a_tainted_hop_stores_no_cookie() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let origin = url(&s, "/").origin().ascii_serialization();
    let request = |path: &str| {
        let mut r = Request::get(url(&s, path), Destination::Image);
        r.origin = Some(origin.clone());
        r.credentials = Credentials::SameOrigin;
        r
    };
    let (kinds, _, _, e) = collect(&c, request("/away-set"));
    assert_eq!(e, None, "{kinds:?}");
    let jar = |c: &NetClient| String::from_utf8(collect(c, Request::get(url(&s, "/cookie"), Destination::Document)).2).unwrap();
    assert_eq!(jar(&c), "", "a tainted hop's Set-Cookie is not stored");
    collect(&c, request("/set-tainted"));
    assert_eq!(jar(&c), "tainted=1", "the same response fetched directly stores it");
}
#[test]
fn regression_data_body_cap() {
    let c = NetClient::new(NetConfig::default()).unwrap();
    let mut r = Request::get(Url::parse("data:,123456789").unwrap(), Destination::Fetch);
    r.max_body = Some(1);
    let (_, _, b, e) = collect(&c, r);
    assert_eq!(e, Some(NetError::TooLarge), "delivered {} bytes beyond max_body", b.len());
}
#[test]
fn regression_secure_cookie_overlay() {
    use pyro_net::cookies::{Access, CookieJar, SiteContext};
    let mut jar = CookieJar::new();
    let https = Url::parse("https://example.com/").unwrap();
    let http = Url::parse("http://example.com/").unwrap();
    assert!(jar.set_from_header(&https, "sid=trusted; Secure; Path=/", Access::Http, 1.0));
    assert!(
        !jar.set_from_header(&http, "sid=attacker; Path=/", Access::Http, 1.0),
        "insecure response replaced Secure cookie; now {:?}",
        jar.header_for(&https, SiteContext::SameSite, 1.0)
    );
}
#[test]
fn regression_cookie_domain_bucket_cap() {
    use pyro_net::cookies::{Access, CookieJar, SiteContext};
    let mut jar = CookieJar::new();
    for i in 0..10000 {
        let u = Url::parse(&format!("https://h{i}.example.com/")).unwrap();
        assert!(jar.set_from_header(&u, "x=1; Max-Age=1", Access::Http, 1.0));
        jar.header_for(&u, SiteContext::SameSite, 3.0);
    }
    assert!(jar.is_empty());
}
#[test]
fn regression_public_suffix_cookie_isolation() {
    use pyro_net::cookies::{Access, CookieJar, SiteContext};
    let mut jar = CookieJar::new();
    let evil = Url::parse("https://evil.co.uk/").unwrap();
    let bank = Url::parse("https://bank.co.uk/").unwrap();
    let accepted = jar.set_from_header(&evil, "sid=attacker; Domain=co.uk; Path=/; SameSite=Strict", Access::Http, 1.0);
    let h = jar.header_for(&bank, SiteContext::SameSite, 1.0);
    assert!(!accepted, "public suffix cookie accepted and sent to bank: {h:?}");
}

#[test]
fn observer_starts_data_and_early_failure_requests() {
    for (url, offline, same_origin, expected) in [
        ("data:text/plain,hello", false, false, vec!["start", "response", "data", "finished"]),
        ("http://127.0.0.1:1/", true, false, vec!["start", "failed"]),
        ("https://example.test/", false, false, vec!["start", "failed"]),
        ("http://127.0.0.1:1/", false, true, vec!["start", "failed"]),
    ] {
        let client = NetClient::new(NetConfig::default()).unwrap();
        client.update_settings(|s| s.offline = offline);
        let events = client.subscribe();
        let mut request = Request::get(Url::parse(url).unwrap(), Destination::Fetch);
        if same_origin {
            request.mode = RequestMode::SameOrigin;
            request.origin = Some("http://elsewhere.test".into());
        }
        collect(&client, request);
        let mut observed = Vec::new();
        while let Ok(event) = events.try_recv() {
            observed.push(match event {
                NetEvent::RequestWillBeSent { .. } => "start",
                NetEvent::ResponseReceived { .. } => "response",
                NetEvent::DataReceived { .. } => "data",
                NetEvent::LoadingFinished { .. } => "finished",
                NetEvent::LoadingFailed { .. } => "failed",
                NetEvent::WebSocket { .. } => "websocket",
            });
        }
        assert_eq!(observed, expected, "{url} offline={offline} same_origin={same_origin}");
    }
}

#[test]
fn page_extra_headers_are_per_request_and_take_precedence() {
    let s = start_server();
    let client = NetClient::new(NetConfig::default()).unwrap();
    client.update_settings(|st| {
        st.extra_headers.insert("x-context", "context".parse().unwrap());
        st.extra_headers.insert("x-shared", "context".parse().unwrap());
    });
    let send = |page: &[(&'static str, &'static str)]| {
        let mut req = Request::get(url(&s, "/headers"), Destination::Script);
        req.headers.insert("x-shared", "explicit".parse().unwrap());
        req.headers.insert("x-explicit", "explicit".parse().unwrap());
        req.headers.insert("user-agent", "explicit-agent".parse().unwrap());
        for (k, v) in page {
            req.defaults.extra_headers.insert(*k, v.parse().unwrap());
        }
        let (_, _, body, err) = collect(&client, req);
        assert!(err.is_none());
        let text = String::from_utf8(body).unwrap();
        let lines: Vec<String> = text.lines().map(str::to_owned).collect();
        lines
    };
    let page = send(&[("x-page", "page"), ("x-shared", "page"), ("user-agent", "page-agent")]);
    for expected in
        ["x-page: page", "x-shared: page", "x-context: context", "x-explicit: explicit", "user-agent: page-agent"]
    {
        assert!(page.iter().any(|l| l == expected), "missing {expected:?} in {page:?}");
    }
    assert_eq!(page.iter().filter(|l| l.starts_with("x-shared:")).count(), 1, "replaced, not appended: {page:?}");
    // Another request on the same client without page defaults: no page header leaks;
    // the context value still replaces the explicit one, as before this change.
    let other = send(&[]);
    assert!(!other.iter().any(|l| l.starts_with("x-page:")), "{other:?}");
    for expected in ["x-shared: context", "x-context: context", "user-agent: explicit-agent"] {
        assert!(other.iter().any(|l| l == expected), "missing {expected:?} in {other:?}");
    }
}

#[test]
fn loader_activity_counts_synchronously_and_each_terminal_once() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let start = |path: &str, loader: Option<&str>| {
        let mut req = Request::get(url(&s, path), Destination::Script);
        req.loader_id = loader.map(str::to_owned);
        let (tx, rx) = mpsc::channel();
        let id = c.fetch(
            req,
            Box::new(move |ev| {
                let _ = tx.send(ev);
            }),
        );
        (id, rx)
    };
    let settle = |loader: &str, want: usize| {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while c.activity(loader).map(|a| a.inflight) != Some(want) {
            assert!(std::time::Instant::now() < deadline, "{loader}: {:?}", c.activity(loader));
            std::thread::sleep(Duration::from_millis(1));
        }
        c.activity(loader).unwrap()
    };
    // Counted on the caller's thread, before the I/O thread sees the request.
    let slow: Vec<_> = (0..3).map(|_| start("/slow", Some("L1"))).collect();
    let a = c.activity("L1").unwrap();
    assert_eq!((a.inflight, a.idle_since, a.almost_idle_since), (3, None, None));
    // Cancel is a terminal: exactly one decrement each, and the thresholds are stamped.
    c.cancel(slow[0].0);
    let a = settle("L1", 2);
    assert!(a.almost_idle_since.is_some() && a.idle_since.is_none());
    c.cancel(slow[1].0);
    c.cancel(slow[2].0);
    let a = settle("L1", 0);
    assert!(a.idle_since.is_some() && a.almost_idle_since.is_some());
    // A new request clears idle_since; held server-side until the gate opens, so the
    // assertion cannot race its completion. Finished is then a terminal too.
    let (_, rx) = start("/gated", Some("L1"));
    let a = c.activity("L1").unwrap();
    assert_eq!((a.inflight, a.idle_since), (1, None));
    s.open_gate();
    while !matches!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), ResponseEvent::Finished { .. }) {}
    let a = settle("L1", 0);
    assert!(a.idle_since.is_some(), "the finished request stamped idle again");
    // Requests without a loader are not counted.
    let (_, rx) = start("/plain", None);
    while !matches!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), ResponseEvent::Finished { .. }) {}
    assert!(c.activity("").is_none());
    // Forgetting a loader detaches its in-flight requests from any later entry.
    let (old, _rx_old) = start("/slow", Some("L2"));
    c.forget_activity("L2");
    assert!(c.activity("L2").is_none());
    let (new, _rx_new) = start("/slow", Some("L2"));
    c.cancel(old);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(c.activity("L2").unwrap().inflight, 1, "the forgotten request does not decrement the new entry");
    c.cancel(new);
    settle("L2", 0);
}

#[test]
fn event_stream_activity_is_separate_and_cancellation_clears_both_counts() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (stop, stopped) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        read_request(&mut stream).unwrap();
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n:\n\n\r\n").unwrap();
        stream.flush().unwrap();
        let _ = stopped.recv_timeout(Duration::from_secs(5));
    });
    let client = NetClient::new(NetConfig::default()).unwrap();
    let mut req = Request::get(Url::parse(&format!("http://127.0.0.1:{port}/events")).unwrap(), Destination::Fetch);
    req.loader_id = Some("sse".into());
    let (tx, rx) = mpsc::channel();
    let id = client.fetch(
        req,
        Box::new(move |event| {
            let _ = tx.send(event);
        }),
    );
    loop {
        if matches!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), ResponseEvent::Response(_)) {
            break;
        }
    }
    let active = client.activity("sse").unwrap();
    assert_eq!((active.inflight, active.event_streams), (1, 1));
    assert!(active.idle_since.is_none());
    // In flight, but not one of the finite requests a reading counts.
    assert!(client.in_flight(id));
    assert_eq!(client.inflight_after("sse", 0), 0);
    client.cancel(id);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while client.activity("sse").unwrap().inflight != 0 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(client.activity("sse").unwrap().event_streams, 0);
    let _ = stop.send(());
    server.join().unwrap();
}

/// A mark splits a loader's requests in flight into those started before it
/// and those started after, whichever end first, and `in_flight` follows one
/// request until its terminal event was handed over.
#[test]
fn requests_in_flight_are_told_apart_by_when_they_started() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let start = |path: &str, loader: Option<&str>| {
        let mut req = Request::get(url(&s, path), Destination::Fetch);
        req.loader_id = loader.map(str::to_owned);
        let (tx, rx) = mpsc::channel();
        let id = c.fetch(
            req,
            Box::new(move |ev| {
                let _ = tx.send(ev);
            }),
        );
        (id, rx)
    };
    let ended = |id: RequestId| {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while c.in_flight(id) {
            assert!(std::time::Instant::now() < deadline, "{id:?} is still in flight");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    assert_eq!(c.request_mark(), 0);
    let (earlier, _earlier_events) = start("/slow", Some("L"));
    let mark = c.request_mark();
    assert_eq!((c.inflight_after("L", 0), c.inflight_after("L", mark)), (1, 0));
    let (later, later_events) = start("/gated", Some("L"));
    let (other, _other_events) = start("/slow", Some("M"));
    assert_eq!((c.inflight_after("L", 0), c.inflight_after("L", mark)), (2, 1));
    assert_eq!(c.inflight_after("M", mark), 1, "a loader's requests are its own");
    assert!(c.in_flight(earlier) && c.in_flight(later) && c.in_flight(other));
    // The earlier request ends: as many in flight as at the mark, yet the
    // one started after it still counts.
    c.cancel(earlier);
    ended(earlier);
    assert_eq!((c.inflight_after("L", 0), c.inflight_after("L", mark)), (1, 1));
    // Not in flight any more once its last event was delivered.
    s.open_gate();
    while !matches!(later_events.recv_timeout(Duration::from_secs(5)).unwrap(), ResponseEvent::Finished { .. }) {}
    ended(later);
    assert_eq!(c.inflight_after("L", mark), 0);
    // Requests without a loader are not tracked, and a forgotten loader's
    // are in flight for no one.
    let (plain, _plain_events) = start("/slow", None);
    assert!(!c.in_flight(plain));
    c.forget_activity("M");
    assert!(!c.in_flight(other));
    assert_eq!(c.inflight_after("M", 0), 0);
    c.cancel(other);
    c.cancel(plain);
}

/// HTTPS server with a self-signed certificate for `127.0.0.1` (checked in
/// under tests/data, valid until 2126), answering every request with "secure".
pub(crate) fn start_tls_server() -> u16 {
    start_tls_server_with(include_bytes!("data/self-signed.der"), include_bytes!("data/self-signed.key.der"))
}

/// [`start_tls_server`] with the certificate and the PKCS#8 key given, both DER.
fn start_tls_server_with(cert: &[u8], key: &[u8]) -> u16 {
    let response: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecure";
    start_tls_server_answering(cert, key, response, true)
}

/// A TLS server (the certificate and PKCS#8 key given, both DER) that answers every request with `response` and
/// closes the connection, with TLS's close_notify first or, as Python's ssl module does, without it.
fn start_tls_server_answering(cert: &[u8], key: &[u8], response: &'static [u8], close_notify: bool) -> u16 {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let cert = CertificateDer::from(cert.to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.to_vec()));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    // Through a resolver: `with_single_cert` reads the certificate to compare it with the key, and so refuses
    // one webpki cannot parse (X.509 version 1).
    let key = provider.key_provider.load_private_key(key).unwrap();
    let certified = rustls::sign::CertifiedKey::new(vec![cert], key);
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(certified)));
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let config = config.clone();
            std::thread::spawn(move || {
                let conn = rustls::ServerConnection::new(config).unwrap();
                let mut tls = rustls::StreamOwned::new(conn, stream);
                let mut reader = BufReader::new(&mut tls);
                let mut line = String::new();
                // A client rejecting the certificate aborts the handshake here.
                while reader.read_line(&mut line).is_ok_and(|n| n > 0) && line != "\r\n" {
                    line.clear();
                }
                if line == "\r\n" {
                    let _ = tls.write_all(response);
                    if close_notify {
                        tls.conn.send_close_notify();
                    }
                    let _ = tls.flush();
                    let _ = tls.sock.shutdown(std::net::Shutdown::Both);
                }
            });
        }
    });
    port
}

#[test]
fn self_signed_certificate_fails_unless_errors_are_ignored() {
    let port = start_tls_server();
    let url = Url::parse(&format!("https://127.0.0.1:{port}/")).unwrap();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let (_, _, _, e) = collect(&c, Request::get(url.clone(), Destination::Fetch));
    let e = e.expect("untrusted certificate fails");
    assert_eq!(e.error_text(), "net::ERR_CERT_AUTHORITY_INVALID", "{e}");

    c.set_ignore_certificate_errors(true);
    let (k, _, b, e) = collect(&c, Request::get(url.clone(), Destination::Fetch));
    assert_eq!((k, b, e), (vec!["response 200".to_owned(), "finished".to_owned()], b"secure".to_vec(), None));

    c.set_ignore_certificate_errors(false);
    let (_, _, _, e) = collect(&c, Request::get(url, Destination::Fetch));
    assert_eq!(e.map(|e| e.error_text().to_owned()).as_deref(), Some("net::ERR_CERT_AUTHORITY_INVALID"));
}

/// A reason phrase that is not the standard one is the response's status text (XHR and fetch statusText), as in
/// Chromium; a standard one, or none, gives the standard text.
#[test]
fn status_text_is_the_servers_reason_phrase() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let (_, head, _, e) = collect(&c, Request::get(url(&s, "/reason"), Destination::Fetch));
    assert_eq!(e, None);
    assert_eq!(head.unwrap().status_text, "UNICORNSWIN");
    let (_, head, _, _) = collect(&c, Request::get(url(&s, "/plain"), Destination::Fetch));
    assert_eq!(head.unwrap().status_text, "OK");
}

/// A body delimited by the connection's close (no Content-Length, not chunked) ends at the TCP close even when the
/// server sent no TLS close_notify, as in Chromium: wptserve's https responses end that way (Python's ssl module
/// closes without it). A body whose length was announced still fails when the connection ends before it.
#[test]
fn close_delimited_https_body_ends_without_close_notify() {
    let cert = include_bytes!("data/self-signed.der");
    let key = include_bytes!("data/self-signed.key.der");
    let c = NetClient::new(NetConfig::default()).unwrap();
    c.set_ignore_certificate_errors(true);

    let response: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\nclose-delimited body";
    let port = start_tls_server_answering(cert, key, response, false);
    let url = Url::parse(&format!("https://127.0.0.1:{port}/")).unwrap();
    let (k, _, b, e) = collect(&c, Request::get(url, Destination::Fetch));
    assert_eq!(
        (k, b, e),
        (vec!["response 200".to_owned(), "finished".to_owned()], b"close-delimited body".to_vec(), None)
    );

    let response: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\ntruncated";
    let port = start_tls_server_answering(cert, key, response, false);
    let url = Url::parse(&format!("https://127.0.0.1:{port}/")).unwrap();
    let (_, _, _, e) = collect(&c, Request::get(url, Destination::Fetch));
    assert!(e.is_some(), "a body shorter than its Content-Length fails");

    let response: &[u8] = b"HTTP/1.0 200 NANANA\nCONTENT-LENGTH:  0\n";
    let port = start_tls_server_answering(cert, key, response, false);
    let url = Url::parse(&format!("https://127.0.0.1:{port}/")).unwrap();
    let (k, head, b, e) = collect(&c, Request::get(url, Destination::Fetch));
    assert_eq!((k, b, e), (vec!["response 200".to_owned(), "finished".to_owned()], Vec::new(), None));
    assert_eq!(head.unwrap().headers.get("content-length").unwrap(), "0");
}

/// `openssl req -x509` of LibreSSL (macOS's /usr/bin/openssl) writes an X.509 version 1 certificate, which webpki
/// does not parse. With certificate errors ignored it loads all the same, as in Chromium.
#[test]
fn a_version_1_certificate_loads_when_errors_are_ignored() {
    let port =
        start_tls_server_with(include_bytes!("data/self-signed-v1.der"), include_bytes!("data/self-signed-v1.key.der"));
    let url = Url::parse(&format!("https://127.0.0.1:{port}/")).unwrap();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let (_, _, _, e) = collect(&c, Request::get(url.clone(), Destination::Fetch));
    assert!(e.is_some(), "a certificate no one vouches for fails");

    c.set_ignore_certificate_errors(true);
    let (k, _, b, e) = collect(&c, Request::get(url, Destination::Fetch));
    assert_eq!((k, b, e), (vec!["response 200".to_owned(), "finished".to_owned()], b"secure".to_vec(), None));
}

/// A plain-HTTP server that answers the first request of every connection with `response` as it stands.
fn start_raw_server(response: &'static [u8]) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                }
                let _ = stream.write_all(response);
            });
        }
    });
    port
}

/// Fetch "header value" forbids only NUL, LF and CR in a response's header value, and Chromium takes every other
/// byte (WPT fetch/api/headers/header-values, xhr/getallresponseheaders): the vendored httparse accepts C0 controls
/// and DEL in a response value. NUL, CR and LF must still fail the response, as must a control byte in a header name.
#[test]
fn response_header_values_keep_control_bytes_but_not_nul_cr_lf() {
    let c = NetClient::new(NetConfig::default()).unwrap();
    let get = |response: &'static [u8]| {
        let port = start_raw_server(response);
        let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
        collect(&c, Request::get(url, Destination::Fetch))
    };

    let (k, head, body, e) = get(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nX-A: \x0b\x0c\r\nX-B: a\x01b\x1fc\x7fd\r\nX-C: \x01\r\n\r\nok");
    assert_eq!((k, e, body), (vec!["response 200".to_owned(), "finished".to_owned()], None, b"ok".to_vec()));
    let head = head.unwrap();
    // Only HTTP whitespace is trimmed, so a leading or trailing control byte survives.
    assert_eq!(head.headers.get("x-a").unwrap().as_bytes(), b"\x0b\x0c");
    assert_eq!(head.headers.get("x-b").unwrap().as_bytes(), b"a\x01b\x1fc\x7fd");
    assert_eq!(head.headers.get("x-c").unwrap().as_bytes(), b"\x01");

    // NUL, a bare CR and a CR or LF in the name are still network errors.
    for response in [
        &b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nX-A: a\0b\r\n\r\n"[..],
        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nX-A: \0\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nX-A: a\rb\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nX\x01A: a\r\n\r\n",
    ] {
        let (_, _, _, e) = get(Box::leak(response.to_vec().into_boxed_slice()));
        assert!(e.is_some(), "{:?} must fail", String::from_utf8_lossy(response));
    }
}

/// hyper's default stops a response head at 100 headers; Chromium has no such limit and WPT
/// fetch/api/headers/header-values reads 254 echoed headers.
#[test]
fn a_response_may_carry_more_than_a_hundred_headers() {
    let mut head = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n".to_vec();
    for i in 0..300 {
        head.extend_from_slice(format!("X-H{i}: v{i}\r\n").as_bytes());
    }
    head.extend_from_slice(b"\r\n");
    let port = start_raw_server(Box::leak(head.into_boxed_slice()));
    let c = NetClient::new(NetConfig::default()).unwrap();
    let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let (k, head, _, e) = collect(&c, Request::get(url, Destination::Fetch));
    assert_eq!((k, e), (vec!["response 200".to_owned(), "finished".to_owned()], None));
    let head = head.unwrap();
    assert_eq!(head.headers.get("x-h299").unwrap().as_bytes(), b"v299");
    assert_eq!(head.headers.len(), 301);
}

fn header_lines(c: &NetClient, req: Request) -> Vec<String> {
    let (_, _, b, e) = collect(c, req);
    assert_eq!(e, None);
    String::from_utf8(b).unwrap().lines().map(str::to_owned).collect()
}

fn has(lines: &[String], line: &str) -> bool {
    lines.iter().any(|l| l == line)
}

/// Referer follows the request's policy (Chrome's default
/// strict-origin-when-cross-origin), a redirect's Referrer-Policy header
/// changes the next hop's, and Fetch Metadata goes to trustworthy URLs.
#[test]
fn referrer_policy_and_fetch_metadata() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let page = format!("http://127.0.0.1:{}/page?q=1#frag", s.port);
    let fetch = |path: &str, policy: ReferrerPolicy| {
        let mut req = Request::get(url(&s, path), Destination::Fetch);
        req.origin = Some(format!("http://127.0.0.1:{}", s.port));
        req.referrer = Some(Url::parse(&page).unwrap());
        req.referrer_policy = policy;
        req
    };
    let lines = header_lines(&c, fetch("/headers", ReferrerPolicy::default()));
    assert!(has(&lines, &format!("referer: http://127.0.0.1:{}/page?q=1", s.port)), "{lines:?}");
    assert!(has(&lines, "sec-fetch-site: same-origin"), "{lines:?}");
    assert!(has(&lines, "sec-fetch-mode: cors"), "{lines:?}");
    assert!(has(&lines, "sec-fetch-dest: empty"), "{lines:?}");
    assert!(!lines.iter().any(|l| l.starts_with("sec-fetch-user")), "{lines:?}");

    let lines = header_lines(&c, fetch("/headers", ReferrerPolicy::Origin));
    assert!(has(&lines, &format!("referer: http://127.0.0.1:{}/", s.port)), "{lines:?}");
    let lines = header_lines(&c, fetch("/headers", ReferrerPolicy::NoReferrer));
    assert!(!lines.iter().any(|l| l.starts_with("referer")), "{lines:?}");

    let lines = header_lines(&c, fetch("/no-referrer-redirect", ReferrerPolicy::UnsafeUrl));
    assert!(!lines.iter().any(|l| l.starts_with("referer")), "redirect policy applies: {lines:?}");

    // A cross-origin hop: the referrer is cut to its origin and the site
    // relation keeps the most cross-site value of the chain.
    let mut cross = fetch("/cross-redirect", ReferrerPolicy::default());
    cross.mode = RequestMode::NoCors;
    let lines = header_lines(&c, cross);
    assert!(has(&lines, &format!("referer: http://127.0.0.1:{}/", s.port)), "{lines:?}");
    assert!(has(&lines, "sec-fetch-site: cross-site"), "{lines:?}");

    // A cross-origin hop that redirects back to the referrer's origin: the
    // last hop starts from what the cross-origin one was sent (Fetch sets
    // the request's referrer to the computed value), not from the page URL.
    let back = |policy: ReferrerPolicy| {
        let mut req = fetch("/headers", policy);
        req.url = Url::parse(&format!("http://localhost:{}/back-redirect", s.port)).unwrap();
        req.mode = RequestMode::NoCors;
        header_lines(&c, req)
    };
    let lines = back(ReferrerPolicy::OriginWhenCrossOrigin);
    assert!(has(&lines, &format!("referer: http://127.0.0.1:{}/", s.port)), "{lines:?}");
    let lines = back(ReferrerPolicy::SameOrigin);
    assert!(!lines.iter().any(|l| l.starts_with("referer")), "{lines:?}");
    let lines = back(ReferrerPolicy::UnsafeUrl);
    assert!(has(&lines, &format!("referer: http://127.0.0.1:{}/page?q=1", s.port)), "{lines:?}");

    // A browser-initiated navigation: none, navigate, document, ?1.
    let lines = header_lines(&c, Request::get(url(&s, "/headers"), Destination::Document));
    for want in ["sec-fetch-site: none", "sec-fetch-mode: navigate", "sec-fetch-dest: document", "sec-fetch-user: ?1"] {
        assert!(has(&lines, want), "{want}: {lines:?}");
    }
    // A navigation a document started: relative to its referrer.
    let mut nav = Request::get(url(&s, "/headers"), Destination::Iframe);
    nav.referrer = Some(Url::parse(&page).unwrap());
    let lines = header_lines(&c, nav);
    assert!(has(&lines, "sec-fetch-site: same-origin") && has(&lines, "sec-fetch-dest: iframe"), "{lines:?}");
    assert!(!lines.iter().any(|l| l.starts_with("sec-fetch-user")), "{lines:?}");
}

/// Storage Access API: `Sec-Fetch-Storage-Access: none` goes with a credentialed cross-site request, not with a
/// same-site one, an uncredentialed one, or a top-level navigation.
#[test]
fn sec_fetch_storage_access_marks_credentialed_cross_site_requests() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let origin = format!("http://127.0.0.1:{}", s.port);
    let lines_for = |host: &str, destination: Destination, credentials: Credentials| {
        let mut req = Request::get(Url::parse(&format!("http://{host}:{}/headers", s.port)).unwrap(), destination);
        req.origin = Some(origin.clone());
        req.referrer = Some(Url::parse(&format!("{origin}/page")).unwrap());
        req.mode = RequestMode::NoCors;
        req.credentials = credentials;
        header_lines(&c, req)
    };
    let sent = |lines: &[String]| has(lines, "sec-fetch-storage-access: none");
    assert!(sent(&lines_for("localhost", Destination::Fetch, Credentials::Include)));
    assert!(!sent(&lines_for("localhost", Destination::Iframe, Credentials::SameOrigin)), "same-origin credentials stay home");
    assert!(!sent(&lines_for("localhost", Destination::Fetch, Credentials::Omit)));
    assert!(!sent(&lines_for("127.0.0.1", Destination::Fetch, Credentials::Include)));
    assert!(!sent(&lines_for("localhost", Destination::Document, Credentials::Include)));
}

/// The I/O thread wakes an observer once per turn: a response answered in
/// one go (its head, body and end) is one wake, not one per event, and a
/// request whose response is pending still announces itself before the
/// thread parks.
#[test]
fn observer_wakes_once_per_io_thread_turn() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    // The consumer drains inside the wake, like the browser loop's task.
    let drained: Arc<Mutex<Vec<String>>> = Arc::default();
    let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let slot: Arc<Mutex<Option<NetSubscription>>> = Arc::default();
    let (d, w, sl) = (drained.clone(), wakes.clone(), slot.clone());
    let sub = c.subscribe_with(
        SubscriptionLimits::default(),
        Some(Arc::new(move || {
            w.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(sub) = sl.lock().unwrap().as_ref() {
                while let Ok(ev) = sub.try_recv() {
                    d.lock().unwrap().push(match ev {
                        NetEvent::RequestWillBeSent { .. } => "request".into(),
                        NetEvent::ResponseReceived { .. } => "response".into(),
                        NetEvent::DataReceived { .. } => "data".into(),
                        NetEvent::LoadingFinished { .. } => "finished".into(),
                        other => format!("{other:?}"),
                    });
                }
            }
        })),
    );
    *slot.lock().unwrap() = Some(sub);
    let count = || wakes.load(std::sync::atomic::Ordering::SeqCst);
    let wait_for = |n: usize| {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while count() < n {
            assert!(std::time::Instant::now() < deadline, "no wake {n} (got {})", count());
            std::thread::sleep(Duration::from_millis(2));
        }
    };

    // Answered on the I/O thread in one task poll: four events, one wake.
    let (k, _, body, _) = collect(&c, Request::get(Url::parse("data:text/plain,hi").unwrap(), Destination::Fetch));
    assert_eq!((k.as_slice(), body.as_slice()), (&["response 200".to_string(), "finished".into()][..], &b"hi"[..]));
    wait_for(1);
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(count(), 1, "one wake for the whole data: response");
    assert_eq!(drained.lock().unwrap().as_slice(), ["request", "response", "data", "finished"]);
    drained.lock().unwrap().clear();

    // Held by the server: the request's announcement goes out when the
    // thread parks for the response, not when the request ends.
    let (tx, rx) = mpsc::channel();
    c.fetch(Request::get(url(&s, "/gated"), Destination::Fetch), Box::new(move |ev| tx.send(ev).unwrap()));
    wait_for(2);
    assert_eq!(drained.lock().unwrap().as_slice(), ["request"], "announced before the gate opens");
    drained.lock().unwrap().clear();
    s.open_gate();
    while !matches!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), ResponseEvent::Finished { .. }) {}
    wait_for(3);
    std::thread::sleep(Duration::from_millis(20));
    // Head and body may arrive in one read or two: at most two wakes for
    // the three events, never one each.
    assert!(count() <= 4, "{} wakes for the response's three events", count() - 2);
    assert_eq!(drained.lock().unwrap().as_slice(), ["response", "data", "finished"]);
}

/// Review (perf/network C6): `localhost` (any case, with the root dot)
/// connects whether the server listens only on `::1` or only on
/// `127.0.0.1`, and many parallel connects to an unresolvable name all fail
/// as a name-resolution error.
#[test]
fn review_localhost_reaches_either_loopback_family() {
    fn serve_once(listener: TcpListener) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            for stream in listener.incoming().take(3) {
                let mut stream = stream.unwrap();
                if read_request(&mut stream).is_some() {
                    respond(&mut stream, "200 OK", &[("connection", "close".into())], b"ok");
                }
            }
        })
    }
    for bind in ["[::1]:0", "127.0.0.1:0"] {
        let Ok(listener) = TcpListener::bind(bind) else {
            eprintln!("skip {bind}: cannot bind");
            continue;
        };
        let port = listener.local_addr().unwrap().port();
        let server = serve_once(listener);
        let c = NetClient::new(NetConfig::default()).unwrap();
        for host in ["localhost", "LOCALHOST", "localhost."] {
            let u = Url::parse(&format!("http://{host}:{port}/")).unwrap();
            let start = std::time::Instant::now();
            let (k, _, body, err) = collect(&c, Request::get(u, Destination::Fetch));
            assert_eq!(
                (k.as_slice(), body.as_slice(), err.is_none()),
                (&["response 200".to_string(), "finished".into()][..], &b"ok"[..], true),
                "{bind} {host}: {err:?}"
            );
            assert!(start.elapsed() < Duration::from_secs(2), "{bind} {host}: {:?}", start.elapsed());
        }
        server.join().unwrap();
    }
}

#[test]
fn review_parallel_lookups_of_a_missing_host_all_fail_as_name_not_resolved() {
    let c = NetClient::new(NetConfig::default()).unwrap();
    let rxs: Vec<_> = (0..6)
        .map(|i| {
            let (tx, rx) = mpsc::channel();
            let u = Url::parse(&format!("http://pyro-review-nxdomain.invalid/{i}")).unwrap();
            c.fetch(Request::get(u, Destination::Fetch), Box::new(move |ev| tx.send(ev).unwrap()));
            rx
        })
        .collect();
    for rx in rxs {
        loop {
            match rx.recv_timeout(Duration::from_secs(30)).expect("event") {
                ResponseEvent::Failed(e) => {
                    let text = format!("{e:?} {e}");
                    assert!(matches!(e, NetError::NameNotResolved), "{text}");
                    break;
                }
                ResponseEvent::Finished { .. } => panic!("resolved a .invalid host"),
                _ => {}
            }
        }
    }
}

/// Review (perf/network C2): an observer that drains whenever it is woken
/// (as the CDP inbox does) must keep up with a large fast response. With the
/// I/O thread's wakes deferred until it parks, a body that keeps the socket
/// readable never lets it park: the queue reaches its cap and the
/// subscription overflows (CDP then closes the connection with 1008).
#[test]
fn review_observer_keeps_up_with_a_large_fast_body() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    const SIZE: usize = 48 << 20;
    std::thread::spawn(move || {
        for stream in listener.incoming().take(1) {
            let mut stream = stream.unwrap();
            if read_request(&mut stream).is_some() {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {SIZE}\r\nContent-Type: application/octet-stream\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes());
                let chunk = vec![b'x'; 1 << 16];
                for _ in 0..SIZE / chunk.len() {
                    if stream.write_all(&chunk).is_err() {
                        return;
                    }
                }
            }
        }
    });
    let c = NetClient::new(NetConfig::default()).unwrap();
    let slot: Arc<Mutex<Option<NetSubscription>>> = Arc::default();
    let failure: Arc<Mutex<Option<String>>> = Arc::default();
    let (sl, f) = (slot.clone(), failure.clone());
    let sub = c.subscribe_with(
        SubscriptionLimits::default(),
        Some(Arc::new(move || {
            if let Some(sub) = sl.lock().unwrap().as_ref() {
                loop {
                    match sub.try_recv() {
                        Ok(_) => {}
                        Err(SubscriptionError::Empty) => break,
                        Err(e) => {
                            *f.lock().unwrap() = Some(format!("{e:?}"));
                            break;
                        }
                    }
                }
            }
        })),
    );
    *slot.lock().unwrap() = Some(sub);
    let u = Url::parse(&format!("http://127.0.0.1:{port}/big")).unwrap();
    let (k, _, body, err) = collect(&c, Request::get(u, Destination::Fetch));
    assert!(err.is_none() && body.len() == SIZE, "{k:?} {err:?}");
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(failure.lock().unwrap().take(), None, "the observer was overrun");
}

/// An interceptor that opts into pausing on the caller's thread and parks
/// every reply (or answers inside `paused` with `at_once`).
#[derive(Default)]
struct OnCaller {
    parked: Mutex<Vec<tokio::sync::oneshot::Sender<InterceptDecision>>>,
    paused_on: Mutex<Vec<std::thread::ThreadId>>,
    at_once: bool,
}

impl Interceptor for OnCaller {
    fn paused(&self, _req: PausedRequest, reply: tokio::sync::oneshot::Sender<InterceptDecision>) {
        self.paused_on.lock().unwrap().push(std::thread::current().id());
        if self.at_once {
            let _ = reply.send(mock_decision());
        } else {
            self.parked.lock().unwrap().push(reply);
        }
    }
    fn pauses_on_caller(&self) -> bool {
        true
    }
}

fn mock_decision() -> InterceptDecision {
    InterceptDecision::Fulfill { status: 201, headers: Default::default(), body: Bytes::from_static(b"mock") }
}

/// Starts `/plain` and returns its id and its events, each with the thread
/// the sink ran on.
fn start_tagged(c: &NetClient, s: &Server) -> (RequestId, mpsc::Receiver<(std::thread::ThreadId, ResponseEvent)>) {
    let (tx, rx) = mpsc::channel();
    let req = Request::get(url(s, "/plain"), Destination::Fetch);
    let id = c.fetch(req, Box::new(move |ev| tx.send((std::thread::current().id(), ev)).unwrap()));
    (id, rx)
}

fn kinds_of(events: &NetSubscription) -> Vec<&'static str> {
    let mut kinds = Vec::new();
    while let Ok(ev) = events.try_recv() {
        kinds.push(match ev {
            NetEvent::RequestWillBeSent { .. } => "will",
            NetEvent::ResponseReceived { .. } => "response",
            NetEvent::DataReceived { .. } => "data",
            NetEvent::LoadingFinished { .. } => "finished",
            NetEvent::LoadingFailed { canceled: true, .. } => "canceled",
            NetEvent::LoadingFailed { .. } => "failed",
            _ => "other",
        });
    }
    kinds
}

#[test]
fn a_request_paused_on_its_callers_thread_is_answered_where_the_decision_is_made() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let events = c.subscribe();
    let interceptor = Arc::new(OnCaller::default());
    c.set_interceptor(Some(interceptor.clone()));
    let me = std::thread::current().id();
    let reply = || interceptor.parked.lock().unwrap().pop().expect("paused inside fetch");

    // Fulfill: paused inside `fetch`, the sink runs inside the reply.
    let (_, rx) = start_tagged(&c, &s);
    assert_eq!(*interceptor.paused_on.lock().unwrap(), [me]);
    assert_eq!(kinds_of(&events), ["will"]);
    assert!(rx.try_recv().is_err());
    reply().send(mock_decision()).ok().unwrap();
    let got: Vec<_> = rx.try_iter().collect();
    assert!(got.iter().all(|(thread, _)| *thread == me), "{got:?}");
    assert!(matches!(&got[0].1, ResponseEvent::Response(h) if h.status.as_u16() == 201), "{got:?}");
    assert!(matches!(&got[1].1, ResponseEvent::Data(d) if &d[..] == b"mock"), "{got:?}");
    assert!(matches!(&got[2].1, ResponseEvent::Finished { encoded_len: 4, .. }), "{got:?}");
    assert_eq!(kinds_of(&events), ["response", "data", "finished"]);

    // Continue: the I/O thread fetches it, and announces it once.
    let (_, rx) = start_tagged(&c, &s);
    reply().send(InterceptDecision::Continue { url: None, method: None, headers: None, body: None }).ok().unwrap();
    let mut body = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            (thread, ResponseEvent::Response(h)) => assert!(thread != me && h.status.as_u16() == 200),
            (_, ResponseEvent::Data(d)) => body.extend_from_slice(&d),
            (_, ResponseEvent::Finished { .. }) => break,
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(body, b"hello");
    assert_eq!(kinds_of(&events), ["will", "response", "data", "finished"]);
    assert_eq!(s.log.lock().unwrap().iter().filter(|line| line.contains("/plain")).count(), 1);

    // A dropped reply and a failure end the request there too.
    let (_, rx) = start_tagged(&c, &s);
    drop(reply());
    assert!(matches!(rx.try_recv(), Ok((thread, ResponseEvent::Failed(NetError::Other(_)))) if thread == me));
    let (_, rx) = start_tagged(&c, &s);
    reply().send(InterceptDecision::Fail("Failed".into())).ok().unwrap();
    assert!(matches!(rx.try_recv(), Ok((thread, ResponseEvent::Failed(NetError::Blocked(_)))) if thread == me));
    assert_eq!(kinds_of(&events), ["will", "failed", "will", "failed"]);

    // Cancel while paused: one terminal event, the reply is closed first.
    let (id, rx) = start_tagged(&c, &s);
    let parked = reply();
    c.cancel(id);
    assert!(parked.is_closed());
    assert!(matches!(rx.try_recv(), Ok((_, ResponseEvent::Failed(NetError::Aborted)))));
    c.cancel(id);
    assert!(parked.send(mock_decision()).is_err());
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    assert_eq!(kinds_of(&events), ["will", "canceled"]);

    // The last client going away aborts what is still paused.
    let (_, rx) = start_tagged(&c, &s);
    let parked = reply();
    drop(c);
    assert!(parked.is_closed());
    assert!(matches!(rx.try_recv(), Ok((_, ResponseEvent::Failed(NetError::Aborted)))));
}

#[test]
fn a_decision_made_inside_paused_never_calls_the_sink_inside_fetch() {
    let s = start_server();
    let c = NetClient::new(NetConfig::default()).unwrap();
    let interceptor = Arc::new(OnCaller { at_once: true, ..Default::default() });
    c.set_interceptor(Some(interceptor.clone()));
    let me = std::thread::current().id();
    let (_, rx) = start_tagged(&c, &s);
    assert_eq!(*interceptor.paused_on.lock().unwrap(), [me]);
    let (thread, first) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(thread != me && matches!(&first, ResponseEvent::Response(h) if h.status.as_u16() == 201), "{first:?}");
    // Requests that never reach the request stage start on the I/O thread.
    let mut skipped = Request::get(url(&s, "/plain"), Destination::Fetch);
    skipped.skip_interception = true;
    let (k, _, b, _) = collect(&c, skipped);
    assert_eq!((k, b), (vec!["response 200".to_owned(), "finished".to_owned()], b"hello".to_vec()));
    assert_eq!(interceptor.paused_on.lock().unwrap().len(), 1);
}

/// Clear-Site-Data (`"cookies"`, `"storage"`) takes effect on a real navigation's response (also for the cookie
/// that very response sets) and on nothing else: a speculation prefetch, a cross-site subresource and a redirect
/// hop leave the cookies and call no storage sink.
mod clear_site_data {
    use super::*;

    fn client_with_sink(s: &Server) -> (NetClient, Arc<Mutex<Vec<String>>>) {
        let c = NetClient::new(NetConfig::default()).unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        c.set_clear_storage_sink(Some(Arc::new(move |origin: &str| seen.lock().unwrap().push(origin.to_owned()))));
        c.cookies().lock().unwrap().set_from_header(&url(s, "/"), "a=1; Path=/", pyro_net::cookies::Access::Http, pyro_net::cookies::now_secs());
        (c, calls)
    }

    fn jar(c: &NetClient, s: &Server) -> String {
        c.cookies().lock().unwrap().header_for(&url(s, "/"), pyro_net::cookies::SiteContext::SameSite, pyro_net::cookies::now_secs()).unwrap_or_default()
    }

    #[test]
    fn a_navigation_clears_cookies_including_its_own_and_calls_the_storage_sink() {
        let s = start_server();
        let (c, calls) = client_with_sink(&s);
        let (_, _, _, e) = collect(&c, Request::get(url(&s, "/csd"), Destination::Document));
        assert_eq!(e, None);
        assert_eq!(jar(&c, &s), "", "the cookie of the same response goes too");
        assert_eq!(*calls.lock().unwrap(), [format!("http://127.0.0.1:{}", s.port)]);
    }

    #[test]
    fn only_the_final_hop_of_a_redirect_counts() {
        let s = start_server();
        let (c, calls) = client_with_sink(&s);
        collect(&c, Request::get(url(&s, "/csd-redirect"), Destination::Document));
        assert_eq!(jar(&c, &s), "a=1");
        assert!(calls.lock().unwrap().is_empty());
        collect(&c, Request::get(url(&s, "/to-csd"), Destination::Document));
        assert_eq!(jar(&c, &s), "");
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_speculation_prefetch_clears_nothing() {
        let s = start_server();
        for cross_site in [true, false] {
            let (c, calls) = client_with_sink(&s);
            let mut r = Request::get(url(&s, "/csd-bare"), Destination::Document);
            r.headers.insert("sec-purpose", "prefetch".parse().unwrap());
            r.cross_site_prefetch = cross_site;
            let (_, _, _, e) = collect(&c, r);
            assert_eq!(e, None);
            assert_eq!(jar(&c, &s), "a=1", "cross_site_prefetch={cross_site}");
            assert!(calls.lock().unwrap().is_empty(), "cross_site_prefetch={cross_site}");
        }
    }

    #[test]
    fn a_cross_site_subresource_clears_no_unpartitioned_data() {
        let s = start_server();
        let (c, calls) = client_with_sink(&s);
        let mut r = Request::get(url(&s, "/csd-bare"), Destination::Fetch);
        r.mode = RequestMode::NoCors;
        r.credentials = Credentials::Include;
        r.origin = Some("http://other.test".into());
        r.top_level_site = Some("http://other.test".into());
        let (_, _, _, e) = collect(&c, r);
        assert_eq!(e, None);
        assert_eq!(jar(&c, &s), "a=1");
        assert!(calls.lock().unwrap().is_empty());
    }

    #[test]
    fn a_same_site_initiator_and_a_cross_site_ancestor_under_the_same_top_level_site_are_first_party() {
        // Chrome clears (response origin, top-level site): the initiator's origin and the ancestor bit do not matter.
        let s = start_server();
        for (origin, ancestor) in [("http://localhost:1", false), ("http://other.test", true)] {
            let (c, calls) = client_with_sink(&s);
            let mut r = Request::get(url(&s, "/csd-bare"), Destination::Fetch);
            r.mode = RequestMode::NoCors;
            r.credentials = Credentials::Include;
            r.origin = Some(origin.into());
            r.top_level_site = pyro_net::cookies::partition_key(&url(&s, "/"));
            r.cross_site_ancestor = ancestor;
            let (_, _, _, e) = collect(&c, r);
            assert_eq!(e, None);
            assert_eq!(jar(&c, &s), "", "{origin} {ancestor}");
            assert_eq!(calls.lock().unwrap().len(), 1, "{origin} {ancestor}");
        }
    }

    #[test]
    fn a_credentialless_request_does_not_reach_the_contexts_storage() {
        let s = start_server();
        let (c, calls) = client_with_sink(&s);
        let mut r = Request::get(url(&s, "/csd-bare"), Destination::Document);
        r.defaults.ephemeral_cookies = Some(pyro_net::cookies::EphemeralCookies::default());
        let (_, _, _, e) = collect(&c, r);
        assert_eq!(e, None);
        assert_eq!(jar(&c, &s), "a=1", "the persistent jar is not the request's");
        assert!(calls.lock().unwrap().is_empty());
    }
}
