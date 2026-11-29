//! Client Hints over a real client: a site's persisted `Accept-CH` hints go to its own navigations,
//! not to a third-party embed of it (the store is keyed by origin only, so a frame of that site embedded
//! by another page must not carry what the site stored as a top-level one).

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

use pyro_net::*;

/// A server that sends `Accept-CH: sec-ch-ua-model` and reports each request's header names.
fn start() -> (u16, mpsc::Receiver<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let tx = tx.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                let mut names = Vec::new();
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    names.push(h.split(':').next().unwrap_or("").to_ascii_lowercase());
                }
                let _ = tx.send(names);
                let body = "body";
                let out = format!(
                    "HTTP/1.1 200 OK\r\nAccept-CH: sec-ch-ua-model\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(out.as_bytes());
            });
        }
    });
    (port, rx)
}

fn fetch_headers(client: &NetClient, rx: &mpsc::Receiver<Vec<String>>, req: Request) -> Vec<String> {
    let (done_tx, done_rx) = mpsc::channel();
    client.fetch(req, Box::new(move |ev| {
        if matches!(ev, ResponseEvent::Finished { .. } | ResponseEvent::Failed(_)) {
            let _ = done_tx.send(());
        }
    }));
    done_rx.recv_timeout(Duration::from_secs(10)).expect("finished");
    rx.recv_timeout(Duration::from_secs(10)).expect("request seen")
}

#[test]
fn a_third_party_frame_does_not_get_the_targets_persisted_hints() {
    let (port, seen) = start();
    let client = NetClient::new(NetConfig { shared_asset_cache: None, ..NetConfig::default() }).unwrap();
    let url = Url::parse(&format!("http://127.0.0.1:{port}/page")).unwrap();
    // The site persists a high-entropy hint on a top-level visit.
    let first = fetch_headers(&client, &seen, Request::get(url.clone(), Destination::Document));
    assert!(!first.contains(&"sec-ch-ua-model".to_owned()));
    // Its next top-level navigation carries it.
    let again = fetch_headers(&client, &seen, Request::get(url.clone(), Destination::Document));
    assert!(again.contains(&"sec-ch-ua-model".to_owned()), "{again:?}");
    // Embedded by another origin's top-level page, with no delegation, its frame carries none of it.
    let mut frame = Request::get(url.clone(), Destination::Iframe);
    frame.defaults.embedder_origin = Some("http://localhost:1".to_owned());
    frame.defaults.ch_top_origin = Some("http://localhost:1".to_owned());
    let framed = fetch_headers(&client, &seen, frame);
    assert!(!framed.contains(&"sec-ch-ua-model".to_owned()), "{framed:?}");
    // The same origin embedding itself (main frame and parent are the target's origin) does.
    let own = format!("http://127.0.0.1:{port}");
    let mut same = Request::get(url, Destination::Iframe);
    same.defaults.embedder_origin = Some(own.clone());
    same.defaults.ch_top_origin = Some(own);
    let same = fetch_headers(&client, &seen, same);
    assert!(same.contains(&"sec-ch-ua-model".to_owned()), "{same:?}");
}
