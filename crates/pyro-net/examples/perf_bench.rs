//! End-to-end and micro-benchmarks for `pyro-net` hot paths (#1-#6).
//!
//! Run with:
//! `CARGO_TARGET_DIR=/Users/xban1x/pyro/target cargo run --release -p pyro-net --example perf_bench`

use std::hint::black_box;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use bytes::Bytes;
use pyro_net::cookies::{Access, CookieJar, SiteContext};
use pyro_net::csp::{
    CspRequest, Disposition, InlineKind, PolicyList, RequestDest, ScriptInitiator, SelfOrigin,
};
use pyro_net::{Destination, NetClient, NetConfig, Request, ResponseEvent, Url, WebSocketRequest, WsEvent};
use sha2::{Digest, Sha256};

fn bench<F: FnMut()>(name: &str, iters: usize, mut f: F) {
    for _ in 0..(iters / 20).clamp(1, 50) {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed();
    let total_ms = elapsed.as_secs_f64() * 1000.0;
    let ns_per_op = elapsed.as_nanos() as f64 / iters as f64;
    println!("{name:<42} {total_ms:8.2} ms  ({ns_per_op:9.1} ns/op, iters={iters})");
}

fn bench_csp() {
    let mut list = PolicyList::default();
    list.self_origin = SelfOrigin::of(&Url::parse("https://app.example.com/dashboard").unwrap());

    let mut hashes = String::new();
    for i in 0..24 {
        let h = Sha256::digest(format!("inline-script-variant-{i}").as_bytes());
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD.encode(h);
        hashes.push_str(&format!(" 'sha256-{b64}'"));
    }
    let policy_str = format!(
        "default-src 'self' https://cdn1.example.com https://cdn2.example.com https://assets.example.net/static/v2/ *.trusted.example.org; \
         script-src 'self' 'nonce-abc123def456' 'nonce-xyz789'{hashes} https://scripts.example.com/js/app/ https://analytics.example.net/v1/ https://*.cdn.example.com; \
         style-src 'self' 'unsafe-inline' https://fonts.googleapis.com https://cdn.example.com/css/; \
         img-src 'self' data: blob: https://images.example.com https://*.imgcdn.example.net; \
         connect-src 'self' https://api.example.com/v2/ wss://ws.example.com https://metrics.example.net; \
         frame-ancestors 'self' https://portal.example.com https://embed.partner.example.org; \
         block-all-mixed-content"
    );
    list.add_header(&policy_str, Disposition::Enforce);
    list.add_header(&policy_str, Disposition::Report);

    let req_script = CspRequest::new(
        Url::parse("https://scripts.example.com/js/app/bundle.js").unwrap(),
        RequestDest::Script,
    );
    let req_img = CspRequest::new(
        Url::parse("https://eu.imgcdn.example.net/avatars/42.png").unwrap(),
        RequestDest::Image,
    );
    let req_nonce = CspRequest {
        initiator: ScriptInitiator::Element { nonce: "abc123def456".into(), parser_inserted: true },
        ..CspRequest::new(Url::parse("https://other.example.com/x.js").unwrap(), RequestDest::Script)
    };
    let inline_body = "inline-script-variant-23".to_string() + &" ".repeat(4096);
    let inline_match = "inline-script-variant-23";
    let ancestors = vec![
        Some(Url::parse("https://portal.example.com/frame").unwrap()),
        Some(Url::parse("https://embed.partner.example.org/host").unwrap()),
    ];

    bench("1a_csp_pre_request_script_url", 50_000, || {
        black_box(list.pre_request(black_box(&req_script)));
    });
    bench("1b_csp_pre_request_img_wildcard", 50_000, || {
        black_box(list.pre_request(black_box(&req_img)));
    });
    bench("1c_csp_pre_request_nonce_hit", 50_000, || {
        black_box(list.pre_request(black_box(&req_nonce)));
    });
    bench("1d_csp_inline_hash_24_hashes_4kb", 2_000, || {
        black_box(list.inline_check(InlineKind::Script, "", black_box(&inline_body)));
    });
    bench("1e_csp_inline_hash_24_hashes_match", 10_000, || {
        black_box(list.inline_check(InlineKind::Script, "", black_box(inline_match)));
    });
    bench("1f_csp_frame_ancestors", 50_000, || {
        black_box(list.frame_ancestors_check(black_box(&ancestors)));
    });
}

fn populate_jar(now: f64) -> CookieJar {
    let mut jar = CookieJar::new();
    for d in 0..60 {
        let url = Url::parse(&format!("https://sub.site{d}.example.com/app/v1/page")).unwrap();
        for c in 0..20 {
            let hdr = if c % 2 == 0 {
                format!("k{c}=val{c}_long_cookie_payload; Path=/; Domain=site{d}.example.com; Max-Age=3600; Secure")
            } else {
                format!("k{c}=val{c}_long_cookie_payload; Path=/app; Max-Age=3600")
            };
            jar.set_from_header(&url, &hdr, Access::Http, now);
        }
    }
    jar
}

fn bench_cookies() {
    let now = 1_700_000_000.0;
    let mut jar = populate_jar(now);

    let lookup_url = Url::parse("https://sub.site30.example.com/app/v1/page").unwrap();
    bench("5a_cookies_header_for_1200", 50_000, || {
        black_box(jar.header_for(black_box(&lookup_url), SiteContext::SameSite, now + 10.0));
    });

    let http_url = Url::parse("http://sub.site30.example.com/app/v1/page").unwrap();
    bench("5b_cookies_set_insecure_1200", 10_000, || {
        black_box(jar.set_from_header(
            black_box(&http_url),
            "plain_key=updated_val; Path=/app; Max-Age=3600",
            Access::Http,
            now + 10.0,
        ));
    });

    let miss_url = Url::parse("https://nonexistent.other.org/x").unwrap();
    bench("5c_cookies_delete_for_host_1200", 20_000, || {
        black_box(jar.delete_for_host(black_box(&miss_url), None));
    });
}

fn start_local_http_server(
    body_plain: Bytes,
    body_gzip: Bytes,
    body_br: Bytes,
    body_zstd: Bytes,
) -> (u16, u16) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let http_port = http_listener.local_addr().unwrap().port();
            let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let ws_port = ws_listener.local_addr().unwrap().port();
            let _ = tx.send((http_port, ws_port));

            let http_task = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = http_listener.accept().await else { break };
                    let body_plain = body_plain.clone();
                    let body_gzip = body_gzip.clone();
                    let body_br = body_br.clone();
                    let body_zstd = body_zstd.clone();
                    tokio::spawn(async move {
                        use tokio::io::{AsyncReadExt, AsyncWriteExt};
                        let mut buf = vec![0u8; 4096];
                        loop {
                            let Ok(n) = stream.read(&mut buf).await else { break };
                            if n == 0 {
                                break;
                            }
                            let req_str = String::from_utf8_lossy(&buf[..n]);
                            let path = req_str
                                .lines()
                                .next()
                                .and_then(|l| l.split_whitespace().nth(1))
                                .unwrap_or("/");
                            let (enc, cache, body): (Option<&str>, &str, &Bytes) = if path.starts_with("/cached") {
                                (None, "public, max-age=864000", &body_plain)
                            } else if path.starts_with("/gzip") {
                                (Some("gzip"), "no-store", &body_gzip)
                            } else if path.starts_with("/br") {
                                (Some("br"), "no-store", &body_br)
                            } else if path.starts_with("/zstd") {
                                (Some("zstd"), "no-store", &body_zstd)
                            } else {
                                (None, "no-store", &body_plain)
                            };
                            let mut resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nCache-Control: {cache}\r\nDate: Wed, 17 Dec 2026 06:00:00 GMT\r\nConnection: keep-alive\r\n",
                                body.len()
                            );
                            if let Some(e) = enc {
                                resp.push_str(&format!("Content-Encoding: {e}\r\n"));
                            }
                            resp.push_str("\r\n");
                            if stream.write_all(resp.as_bytes()).await.is_err() {
                                break;
                            }
                            if stream.write_all(body).await.is_err() {
                                break;
                            }
                        }
                    });
                }
            });

            let ws_task = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = ws_listener.accept().await else { break };
                    tokio::spawn(async move {
                        use tokio::io::{AsyncReadExt, AsyncWriteExt};
                        let mut buf = vec![0u8; 4096];
                        let Ok(n) = stream.read(&mut buf).await else { return };
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let key = req
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("sec-websocket-key").then(|| v.trim())
                            })
                            .unwrap_or("");
                        let accept = pyro_net::websocket_accept_key(key);
                        let resp = format!(
                            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                        );
                        if stream.write_all(resp.as_bytes()).await.is_err() {
                            return;
                        }
                        let mut rbuf = Vec::with_capacity(65536);
                        let mut tmp = vec![0u8; 65536];
                        let mut frames = 0usize;
                        loop {
                            let Ok(n) = stream.read(&mut tmp).await else { break };
                            if n == 0 {
                                break;
                            }
                            rbuf.extend_from_slice(&tmp[..n]);
                            let mut pos = 0;
                            while rbuf.len() - pos >= 2 {
                                let b0 = rbuf[pos];
                                let b1 = rbuf[pos + 1];
                                let masked = b1 & 0x80 != 0;
                                let mut len = (b1 & 0x7f) as usize;
                                let mut hdr = 2;
                                if len == 126 {
                                    if rbuf.len() - pos < 4 {
                                        break;
                                    }
                                    len = u16::from_be_bytes([rbuf[pos + 2], rbuf[pos + 3]]) as usize;
                                    hdr = 4;
                                } else if len == 127 {
                                    if rbuf.len() - pos < 10 {
                                        break;
                                    }
                                    len = u64::from_be_bytes(rbuf[pos + 2..pos + 10].try_into().unwrap()) as usize;
                                    hdr = 10;
                                }
                                let total = hdr + if masked { 4 } else { 0 } + len;
                                if rbuf.len() - pos < total {
                                    break;
                                }
                                let opcode = b0 & 0x0f;
                                pos += total;
                                if opcode == 8 {
                                    let _ = stream.write_all(&[0x88, 0x00]).await;
                                    return;
                                }
                                frames += 1;
                                if frames % 500 == 0 {
                                    let _ = stream.write_all(&[0x81, 0x02, b'o', b'k']).await;
                                }
                            }
                            if pos > 0 {
                                rbuf.drain(..pos);
                            }
                        }
                    });
                }
            });

            let _ = tokio::join!(http_task, ws_task);
        });
    });
    rx.recv().unwrap()
}

fn fetch_sync(client: &NetClient, url: &Url, top_level: &str) -> usize {
    let mut req = Request::get(url.clone(), Destination::Script);
    req.top_level_site = Some(top_level.to_owned());
    req.origin = Some(top_level.to_owned());
    let (tx, rx) = std::sync::mpsc::channel();
    let total = Arc::new(Mutex::new(0usize));
    let total_c = total.clone();
    client.fetch(
        req,
        Box::new(move |ev| match ev {
            ResponseEvent::Data(b) => *total_c.lock().unwrap() += b.len(),
            ResponseEvent::Finished { .. } => {
                let _ = tx.send(Ok(()));
            }
            ResponseEvent::Failed(e) => {
                let _ = tx.send(Err(e));
            }
            _ => {}
        }),
    );
    rx.recv().unwrap().unwrap();
    let n = *total.lock().unwrap();
    n
}

fn fetch_concurrent(client: &NetClient, urls: &[Url], top_level: &str) -> usize {
    let (tx, rx) = std::sync::mpsc::channel();
    for url in urls {
        let mut req = Request::get(url.clone(), Destination::Script);
        req.top_level_site = Some(top_level.to_owned());
        req.origin = Some(top_level.to_owned());
        let tx = tx.clone();
        let mut size = 0usize;
        client.fetch(
            req,
            Box::new(move |ev| match ev {
                ResponseEvent::Data(b) => size += b.len(),
                ResponseEvent::Finished { .. } => {
                    let _ = tx.send(size);
                }
                ResponseEvent::Failed(e) => panic!("fetch failed: {e:?}"),
                _ => {}
            }),
        );
    }
    let mut sum = 0;
    for _ in 0..urls.len() {
        sum += rx.recv().unwrap();
    }
    sum
}

fn main() {
    println!("=== pyro-net perf_bench ===");

    // #1 CSP
    bench_csp();

    // #5 Cookies
    bench_cookies();

    // Build realistic 512 KiB compressible payload for HTTP & decompression benchmarks
    let mut plain = Vec::with_capacity(512 * 1024);
    for i in 0..4000u32 {
        let line = format!(
            "function component_{i}(props) {{ const id = \"item-{i}-{}\"; return `<div class=\"card\" data-idx=\"{i}\">${{props.title || id}}</div>`; }}\n",
            i.wrapping_mul(2654435761)
        );
        plain.extend_from_slice(line.as_bytes());
    }

    let mut gz_enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz_enc.write_all(&plain).unwrap();
    let body_gzip = Bytes::from(gz_enc.finish().unwrap());

    let body_br = std::process::Command::new("brotli")
        .args(["-q", "5", "-c"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child.stdin.take().unwrap().write_all(&plain)?;
            let out = child.wait_with_output()?;
            Ok(Bytes::from(out.stdout))
        })
        .unwrap_or_else(|_| Bytes::new());

    let body_zstd = std::process::Command::new("zstd")
        .args(["-q", "-c"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child.stdin.take().unwrap().write_all(&plain)?;
            let out = child.wait_with_output()?;
            Ok(Bytes::from(out.stdout))
        })
        .unwrap_or_else(|_| Bytes::new());

    let (port, ws_port) = start_local_http_server(
        Bytes::from_static(b"/* small cached asset */ export const v = 42;"),
        body_gzip,
        body_br.clone(),
        body_zstd.clone(),
    );

    let client = NetClient::new(NetConfig::default()).unwrap();
    let top_level = format!("http://127.0.0.1:{port}");

    // #2 HTTP Cache Hit end-to-end
    let cached_urls: Vec<Url> = (0..50)
        .map(|i| Url::parse(&format!("http://127.0.0.1:{port}/cached/{i}.js")).unwrap())
        .collect();
    for u in &cached_urls {
        assert_eq!(fetch_sync(&client, u, &top_level), 45);
    }
    let mut idx = 0usize;
    bench("2_http_cache_hit_e2e", 5_000, || {
        let u = &cached_urls[idx % cached_urls.len()];
        idx += 1;
        black_box(fetch_sync(&client, u, &top_level));
    });

    // #4 Per-request local HTTP keep-alive hot path (no-store small asset)
    let uncached_url = Url::parse(&format!("http://127.0.0.1:{port}/uncached.js")).unwrap();
    bench("4_http_uncached_keepalive_e2e", 2_000, || {
        black_box(fetch_sync(&client, &uncached_url, &top_level));
    });

    // #3 Decompression pipeline (gzip, br, zstd — 8 concurrent)
    let gz_urls: Vec<Url> = (0..8)
        .map(|i| Url::parse(&format!("http://127.0.0.1:{port}/gzip/{i}")).unwrap())
        .collect();
    assert_eq!(fetch_sync(&client, &gz_urls[0], &top_level), plain.len());
    bench("3a_decompress_gzip_512kb_x8_conc", 30, || {
        black_box(fetch_concurrent(&client, &gz_urls, &top_level));
    });

    if !body_br.is_empty() {
        let br_urls: Vec<Url> = (0..8)
            .map(|i| Url::parse(&format!("http://127.0.0.1:{port}/br/{i}")).unwrap())
            .collect();
        assert_eq!(fetch_sync(&client, &br_urls[0], &top_level), plain.len());
        bench("3b_decompress_br_512kb_x8_conc", 30, || {
            black_box(fetch_concurrent(&client, &br_urls, &top_level));
        });
    }
    if !body_zstd.is_empty() {
        let zstd_urls: Vec<Url> = (0..8)
            .map(|i| Url::parse(&format!("http://127.0.0.1:{port}/zstd/{i}")).unwrap())
            .collect();
        assert_eq!(fetch_sync(&client, &zstd_urls[0], &top_level), plain.len());
        bench("3c_decompress_zstd_512kb_x8_conc", 20, || {
            black_box(fetch_concurrent(&client, &zstd_urls, &top_level));
        });
    }

    // #6 WebSocket burst send (500 x 16 KiB binary frames per iter)
    let (open_tx, open_rx) = std::sync::mpsc::channel();
    let (ack_tx, ack_rx) = std::sync::mpsc::channel();
    let ws_req = WebSocketRequest {
        url: Url::parse(&format!("ws://127.0.0.1:{ws_port}/bench")).unwrap(),
        protocols: Vec::new(),
        origin: format!("http://127.0.0.1:{ws_port}"),
        top_level_site: None,
        cross_site_ancestor: false,
        frame_id: None,
        csp: None,
        defaults: Default::default(),
    };
    let (_id, ws) = client.websocket(
        ws_req,
        Box::new(move |ev| match ev {
            WsEvent::Open { .. } => {
                let _ = open_tx.send(());
            }
            WsEvent::Text(_) => {
                let _ = ack_tx.send(());
            }
            _ => {}
        }),
    );
    open_rx.recv().unwrap();
    let payload = Bytes::from(vec![0x5Au8; 16 * 1024]);
    bench("6_ws_send_500x16kb_frames", 20, || {
        for _ in 0..500 {
            ws.send_binary(payload.clone());
        }
        ack_rx.recv().unwrap();
    });
    ws.close(Some(1000), "done".into());
}
