//! TLS sessions belong to one browser context (one `NetClient`): they are resumed by later connections of the same
//! context, and by nobody else. A local TLS server counts, per accepted connection, whether the handshake resumed a
//! session (`ServerConnection::handshake_kind`), for TLS 1.2 session IDs, TLS 1.2 tickets and TLS 1.3 tickets.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use pyro_net::*;
use rustls::HandshakeKind;

use crate::client::collect;

#[derive(Clone, Copy, Debug)]
enum Flavor {
    /// TLS 1.2, the server keeps sessions by ID.
    Tls12Ids,
    /// TLS 1.2, the server hands out RFC 5077 tickets.
    Tls12Tickets,
    /// TLS 1.3 tickets.
    Tls13,
}

const FLAVORS: [Flavor; 3] = [Flavor::Tls12Ids, Flavor::Tls12Tickets, Flavor::Tls13];

/// A TLS server answering every request and closing the connection (so every request is a new handshake);
/// `resumed` holds, in order of arrival, whether each connection's handshake resumed a session.
struct ResumptionServer {
    port: u16,
    resumed: Arc<Mutex<Vec<bool>>>,
}

impl ResumptionServer {
    fn start(flavor: Flavor) -> ResumptionServer {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
        let cert = CertificateDer::from(include_bytes!("data/self-signed.der").to_vec());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(include_bytes!("data/self-signed.key.der").to_vec()));
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let key = provider.key_provider.load_private_key(key).unwrap();
        let certified = rustls::sign::CertifiedKey::new(vec![cert], key);
        let versions: &[&'static rustls::SupportedProtocolVersion] = match flavor {
            Flavor::Tls13 => &[&rustls::version::TLS13],
            _ => &[&rustls::version::TLS12],
        };
        let mut config = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(versions)
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(certified)));
        if let Flavor::Tls12Tickets = flavor {
            config.ticketer = rustls::crypto::ring::Ticketer::new().unwrap();
        }
        let config = Arc::new(config);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let resumed = Arc::new(Mutex::new(Vec::new()));
        let seen = resumed.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let (config, seen) = (config.clone(), seen.clone());
                // One connection at a time: the client waits for each response, and the order of `resumed` is
                // the order of the requests.
                let conn = rustls::ServerConnection::new(config).unwrap();
                let mut tls = rustls::StreamOwned::new(conn, stream);
                let mut reader = BufReader::new(&mut tls);
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 0) && line != "\r\n" {
                    line.clear();
                }
                if line != "\r\n" {
                    continue;
                }
                let kind = tls.conn.handshake_kind();
                seen.lock().unwrap().push(kind == Some(HandshakeKind::Resumed));
                let _ = tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi");
                tls.conn.send_close_notify();
                let _ = tls.flush();
                let _ = tls.sock.shutdown(std::net::Shutdown::Both);
            }
        });
        ResumptionServer { port, resumed }
    }

    fn url(&self) -> url::Url {
        url::Url::parse(&format!("https://127.0.0.1:{}/", self.port)).unwrap()
    }

    fn resumed(&self) -> Vec<bool> {
        self.resumed.lock().unwrap().clone()
    }
}

/// A context's network client, as the browser makes one per context (the certificate is the test server's own).
fn context() -> NetClient {
    let c = NetClient::new(NetConfig::default()).unwrap();
    c.set_ignore_certificate_errors(true);
    c
}

fn get(c: &NetClient, server: &ResumptionServer) {
    let (kinds, _, body, e) = collect(c, Request::get(server.url(), Destination::Fetch));
    assert_eq!((kinds, body, e), (vec!["response 200".to_owned(), "finished".to_owned()], b"hi".to_vec(), None));
}

#[test]
fn a_context_resumes_its_own_sessions() {
    for flavor in FLAVORS {
        let server = ResumptionServer::start(flavor);
        let a = context();
        get(&a, &server);
        get(&a, &server);
        assert_eq!(server.resumed(), [false, true], "{flavor:?}");
    }
}

#[test]
fn two_contexts_share_no_sessions() {
    for flavor in FLAVORS {
        let server = ResumptionServer::start(flavor);
        let (a, b) = (context(), context());
        get(&a, &server);
        get(&a, &server);
        // B's first handshake is a full one although the server has resumable sessions of the same host, and A's
        // next one resumes again: A's session was not used up by B.
        get(&b, &server);
        get(&b, &server);
        get(&a, &server);
        assert_eq!(server.resumed(), [false, true, false, true, true], "{flavor:?}");
    }
}

/// The default contexts of two CDP connections are two `NetClient`s too, one after the other or at the same time.
#[test]
fn a_client_that_left_leaves_no_sessions_to_the_next() {
    for flavor in FLAVORS {
        let server = ResumptionServer::start(flavor);
        let first = context();
        get(&first, &server);
        get(&first, &server);
        drop(first);
        let second = context();
        get(&second, &server);
        get(&second, &server);
        assert_eq!(server.resumed(), [false, true, false, true], "{flavor:?}");
    }
}

#[test]
fn a_disposed_context_leaves_nothing_to_resume() {
    for flavor in FLAVORS {
        let server = ResumptionServer::start(flavor);
        let a = context();
        get(&a, &server);
        get(&a, &server);
        let keep = context();
        get(&keep, &server);
        drop(a);
        // A context created after the disposal of the one that made the sessions.
        let recreated = context();
        get(&recreated, &server);
        assert_eq!(server.resumed(), [false, true, false, false], "{flavor:?}");
    }
}

/// Certificate errors ignored or not is a setting of the context: a verifying attempt that fails leaves the
/// sessions made while errors were ignored in place.
#[test]
fn a_failed_verifying_attempt_leaves_the_contexts_sessions_alone() {
    let server = ResumptionServer::start(Flavor::Tls13);
    let a = context();
    get(&a, &server);
    a.set_ignore_certificate_errors(false);
    let (_, _, _, e) = collect(&a, Request::get(server.url(), Destination::Fetch));
    assert_eq!(e.map(|e| e.error_text().to_owned()).as_deref(), Some("net::ERR_CERT_AUTHORITY_INVALID"));
    a.set_ignore_certificate_errors(true);
    get(&a, &server);
    assert_eq!(server.resumed(), [false, true]);
}
