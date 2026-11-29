//! A browser context's TLS sessions are its own: its connections resume them, those of the browser's other
//! contexts (the default one included), of a context created after it was closed and of another browser
//! (another CDP connection's) do not. A local TLS server counts the resumed handshakes.
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pyro_browser::{BrowserThread, ContextId, DEFAULT_CONTEXT};
use pyro_net::{Destination, Request, ResponseEvent};

/// A TLS 1.3 server that answers every request and closes the connection; `resumed` is, per connection in
/// arrival order, whether the handshake resumed a session.
fn start_server() -> (u16, Arc<Mutex<Vec<bool>>>) {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let cert = CertificateDer::from(include_bytes!("../../pyro-net/tests/data/self-signed.der").to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        include_bytes!("../../pyro-net/tests/data/self-signed.key.der").to_vec(),
    ));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let key = provider.key_provider.load_private_key(key).unwrap();
    let certified = rustls::sign::CertifiedKey::new(vec![cert], key);
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(certified)));
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let resumed = Arc::new(Mutex::new(Vec::new()));
    let seen = resumed.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let conn = rustls::ServerConnection::new(config.clone()).unwrap();
            let mut tls = rustls::StreamOwned::new(conn, stream);
            let mut reader = BufReader::new(&mut tls);
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) && line != "\r\n" {
                line.clear();
            }
            if line != "\r\n" {
                continue;
            }
            seen.lock().unwrap().push(tls.conn.handshake_kind() == Some(rustls::HandshakeKind::Resumed));
            let _ = tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi");
            tls.conn.send_close_notify();
            let _ = tls.flush();
            let _ = tls.sock.shutdown(std::net::Shutdown::Both);
        }
    });
    (port, resumed)
}

/// One request through the context's own network client, as its pages' loads go out.
fn get(thread: &BrowserThread, context: ContextId, port: u16) {
    let net = thread.browser.context_net(context).expect("the context has a network client");
    let url = url::Url::parse(&format!("https://127.0.0.1:{port}/")).unwrap();
    let (tx, rx) = mpsc::channel();
    net.fetch(Request::get(url, Destination::Fetch), Box::new(move |ev| tx.send(ev).unwrap()));
    loop {
        match rx.recv_timeout(Duration::from_secs(10)).expect("event") {
            ResponseEvent::Finished { .. } => return,
            ResponseEvent::Failed(e) => panic!("{e}"),
            _ => {}
        }
    }
}

fn thread_with_network() -> BrowserThread {
    let mut thread = crate::browser_thread().unwrap();
    thread.enable_network(Default::default()).unwrap();
    thread.browser.set_ignore_certificate_errors(true);
    thread
}

#[test]
fn contexts_and_browsers_resume_only_their_own_tls_sessions() {
    let (port, resumed) = start_server();
    let mut thread = thread_with_network();
    let other = thread.browser.create_context().unwrap();

    get(&thread, DEFAULT_CONTEXT, port);
    get(&thread, DEFAULT_CONTEXT, port); // the same context: resumed
    get(&thread, other, port); // a second context of the browser: a full handshake
    get(&thread, other, port); // its own session: resumed
    assert_eq!(*resumed.lock().unwrap(), [false, true, false, true]);

    // Closed, then another created: nothing of the closed context to resume.
    assert!(thread.browser.close_context(other));
    let recreated = thread.browser.create_context().unwrap();
    get(&thread, recreated, port);
    assert_eq!(*resumed.lock().unwrap(), [false, true, false, true, false]);
    drop(thread);

    // The default context of another browser (the next CDP connection's), made after the first one went away.
    std::thread::spawn(move || {
        let thread = thread_with_network();
        get(&thread, DEFAULT_CONTEXT, port);
        get(&thread, DEFAULT_CONTEXT, port);
    })
    .join()
    .unwrap();
    assert_eq!(*resumed.lock().unwrap(), [false, true, false, true, false, false, true]);
}
