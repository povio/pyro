//! Device Bound Session Credentials against a local HTTPS server (no external services): who may make
//! a session refresh, and in whose context the refresh runs.
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use pyro_net::*;

use crate::client::collect;

/// A key that signs nothing meaningful: the server below does not verify proofs.
struct FakeKey;

impl SessionKey for FakeKey {
    fn alg(&self) -> &'static str {
        "ES256"
    }
    fn jwk(&self) -> Vec<(&'static str, String)> {
        vec![("crv", "P-256".into()), ("kty", "EC".into()), ("x", "AA".into()), ("y", "AA".into())]
    }
    fn sign(&self, _data: &[u8]) -> Option<Vec<u8>> {
        Some(vec![0; 64])
    }
}

struct FakeKeys;

impl KeyFactory for FakeKeys {
    fn generate(&self, alg: &str) -> Option<Arc<dyn SessionKey>> {
        (alg == "ES256").then(|| Arc::new(FakeKey) as Arc<dyn SessionKey>)
    }
}

/// `(method, path, Cookie header)` of every request the server saw.
type Seen = Arc<Mutex<Vec<(String, String, String)>>>;

/// HTTPS server on 127.0.0.1: `/login` offers a session (`/start`), `/start` gives it (a bound cookie
/// `bound`, SameSite=None, and an unbound Lax cookie `lax`), `/refresh` answers 200 only to a request that
/// carries `lax` (a cross-site context leaves it off) and 401 otherwise, `/inside` echoes nothing.
fn start(initiators: &'static str) -> (u16, Seen) {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let cert = CertificateDer::from(include_bytes!("data/self-signed.der").to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(include_bytes!("data/self-signed.key.der").to_vec()));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen: Seen = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let (config, log) = (config.clone(), log.clone());
            std::thread::spawn(move || {
                let conn = rustls::ServerConnection::new(config).unwrap();
                let mut tls = rustls::StreamOwned::new(conn, stream);
                let mut reader = BufReader::new(&mut tls);
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).map_or(true, |n| n == 0) {
                    return;
                }
                let mut cookie = String::new();
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 0) && line != "\r\n" {
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("cookie:") {
                        cookie = v.trim().to_owned();
                    }
                    line.clear();
                }
                let mut parts = request_line.split_whitespace();
                let (method, path) = (parts.next().unwrap_or("").to_owned(), parts.next().unwrap_or("").to_owned());
                log.lock().unwrap().push((method, path.clone(), cookie.clone()));
                let (status, headers, body) = match path.as_str() {
                    "/login" => (200, vec!["Secure-Session-Registration: (ES256);path=\"/start\"".to_owned()], String::new()),
                    "/start" => (
                        200,
                        vec![
                            "Content-Type: application/json".into(),
                            "Set-Cookie: bound=1; Path=/; Secure; SameSite=None".into(),
                            "Set-Cookie: lax=1; Path=/; Secure".into(),
                        ],
                        format!(
                            "{{\"session_identifier\":\"s1\",\"refresh_url\":\"/refresh\",\"scope\":{{\"include_site\":true}},\
                             \"credentials\":[{{\"type\":\"cookie\",\"name\":\"bound\",\"attributes\":\"Path=/; Secure; SameSite=None\"}}],\
                             \"allowed_refresh_initiators\":{initiators}}}"
                        ),
                    ),
                    "/refresh" if cookie.contains("lax=1") => {
                        (200, vec!["Set-Cookie: bound=2; Path=/; Secure; SameSite=None".into()], String::new())
                    }
                    "/refresh" => (401, vec![], String::new()),
                    _ => (200, vec![], "inside".to_owned()),
                };
                let mut out = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
                for h in headers {
                    out.push_str(&h);
                    out.push_str("\r\n");
                }
                out.push_str("\r\n");
                out.push_str(&body);
                let _ = tls.write_all(out.as_bytes());
                tls.conn.send_close_notify();
                let _ = tls.flush();
                let _ = tls.sock.shutdown(std::net::Shutdown::Both);
            });
        }
    });
    (port, seen)
}

fn client() -> NetClient {
    let c = NetClient::new(NetConfig { shared_asset_cache: None, ..NetConfig::default() }).unwrap();
    c.set_ignore_certificate_errors(true);
    c.set_dbsc_keys(Some(Arc::new(FakeKeys)));
    c
}

fn url(port: u16, path: &str) -> Url {
    Url::parse(&format!("https://127.0.0.1:{port}{path}")).unwrap()
}

/// Registers the session and drops its bound cookie, as an expired one.
fn registered(c: &NetClient, port: u16) {
    let (kinds, _, _, e) = collect(c, Request::get(url(port, "/login"), Destination::Fetch));
    assert!(e.is_none(), "{e:?} {kinds:?}");
    expire(c);
    // The registration ran before the answer was handed on: its cookies are in.
    assert!(c.cookies().lock().unwrap().all().iter().any(|k| k.name == "lax"));
}

fn expire(c: &NetClient) {
    c.cookies().lock().unwrap().delete("bound", None, None);
}

fn count(seen: &Seen, method: &str, path: &str) -> usize {
    seen.lock().unwrap().iter().filter(|(m, p, _)| m == method && p == path).count()
}

fn last_cookie(seen: &Seen, path: &str) -> String {
    seen.lock().unwrap().iter().rev().find(|(_, p, _)| p == path).map(|(_, _, c)| c.clone()).unwrap_or_default()
}

#[test]
fn a_page_cannot_make_a_refresh_by_loading_a_frame_or_following_a_link() {
    let (port, seen) = start("[]");
    let c = client();
    registered(&c, port);
    assert_eq!(count(&seen, "POST", "/start"), 1);

    // evil.test frames an in-scope page, a navigation its document started: no refresh, no wait.
    let mut frame = Request::get(url(port, "/inside"), Destination::Iframe);
    frame.initiator_origin = Some("https://localhost:1".into());
    let started = std::time::Instant::now();
    let (_, _, _, e) = collect(&c, frame);
    assert!(e.is_none());
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    // A frame's load that names no initiator is not the browser's.
    let (_, _, _, e) = collect(&c, Request::get(url(port, "/inside"), Destination::Iframe));
    assert!(e.is_none());
    // A top-level navigation a page started (a link, window.open).
    let mut link = Request::get(url(port, "/inside"), Destination::Document);
    link.initiator_origin = Some("https://localhost:1".into());
    let (_, _, _, e) = collect(&c, link);
    assert!(e.is_none());
    assert_eq!(count(&seen, "POST", "/refresh"), 0, "{:?}", seen.lock().unwrap());
    assert!(!last_cookie(&seen, "/inside").contains("bound="));

    // A navigation nobody started (typed, automated) is the browser's, and is held for the refresh.
    let (_, _, _, e) = collect(&c, Request::get(url(port, "/inside"), Destination::Document));
    assert!(e.is_none());
    assert_eq!(count(&seen, "POST", "/refresh"), 1);
    assert!(last_cookie(&seen, "/inside").contains("bound=2"), "{}", last_cookie(&seen, "/inside"));
}

#[test]
fn a_refresh_a_cross_site_request_waits_for_is_first_party_and_keeps_the_session() {
    let (port, seen) = start("[\"*\"]");
    let c = client();
    registered(&c, port);

    // A cross-site request (another origin, another site) of an initiator the session allows.
    let cross = |url: Url| {
        let mut r = Request::get(url, Destination::Fetch);
        r.mode = RequestMode::NoCors;
        r.credentials = Credentials::Include;
        r.origin = Some("https://localhost:1".into());
        r.top_level_site = Some("https://localhost".into());
        r
    };
    for round in 1..=2 {
        let (_, _, _, e) = collect(&c, cross(url(port, "/inside")));
        assert!(e.is_none());
        // The refresh carried the Lax cookie a cross-site context would have left off: it was accepted,
        // the session is alive for the next round, and the held request went out with the new cookie.
        assert_eq!(count(&seen, "POST", "/refresh"), round, "{:?}", seen.lock().unwrap());
        assert!(last_cookie(&seen, "/refresh").contains("lax=1"));
        assert!(last_cookie(&seen, "/inside").contains("bound=2"), "{}", last_cookie(&seen, "/inside"));
        expire(&c);
    }
}
