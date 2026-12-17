//! Micro + macro benchmarks for `pyro-net` hot paths.
//! Run with:
//!   PYRO_JSC=system cargo test --release -p pyro-net --lib perf_bench -- --ignored --nocapture

use std::hint::black_box;
use std::io::Write;
use std::net::TcpListener as StdListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{header, HeaderMap, HeaderValue, StatusCode, Version};
use tokio::net::TcpListener;
use url::Url;

fn bench_ns(name: &str, iters: u64, mut f: impl FnMut()) {
    for _ in 0..(iters / 20).max(1) {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed();
    let ns = elapsed.as_secs_f64() * 1e9 / iters as f64;
    println!("BENCH {name:<36} {ns:>10.1} ns/iter  ({iters} iters, {:.2} ms)", elapsed.as_secs_f64() * 1e3);
}

#[test]
#[ignore]
fn perf_bench_all() {
    println!("=== pyro-net benchmarks ===");

    // 1. HttpCache::lookup (fresh hit with Date, Cache-Control, Vary)
    {
        let mut cache = crate::cache::HttpCache::new(64 << 20, 8 << 20);
        let url = Url::parse("https://cdn.example.com/assets/app.bundle.js").unwrap();
        let mut req_h = HeaderMap::new();
        req_h.insert(header::ACCEPT_LANGUAGE, HeaderValue::from_static("en-US, en;q=0.9"));
        req_h.insert(header::ORIGIN, HeaderValue::from_static("https://app.example.com"));
        let mut resp_h = HeaderMap::new();
        resp_h.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=86400, immutable"));
        resp_h.insert(header::DATE, HeaderValue::from_static("Wed, 21 Oct 2025 07:28:00 GMT"));
        resp_h.insert(header::ETAG, HeaderValue::from_static("\"abc123def456\""));
        resp_h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/javascript; charset=utf-8"));
        resp_h.insert(header::VARY, HeaderValue::from_static("Accept-Language, Origin"));
        let t0 = 1_761_031_680.0;
        cache.insert(
            Some("https://example.com\nhttps://example.com"),
            &url,
            &req_h,
            true,
            StatusCode::OK,
            &resp_h,
            Bytes::from_static(b"console.log('hello');"),
            t0,
            t0 + 0.05,
            Version::HTTP_2,
            21,
        );
        bench_ns("http_cache_lookup_hit_vary", 100_000, || {
            let res = cache.lookup(
                Some("https://example.com\nhttps://example.com"),
                &url,
                &req_h,
                true,
                crate::CacheMode::Default,
                t0 + 100.0,
            );
            black_box(res);
        });
    }

    // 2. Decompression: gzip + brotli + zstd streaming in 16 KiB chunks + WS deflate
    {
        // Build 512 KiB of realistic JS/HTML text
        let mut sample = Vec::with_capacity(512 * 1024);
        let pattern = b"function renderComponent(props, state) { return '<div class=\"card\">' + props.title + '</div>'; }\n";
        while sample.len() < 512 * 1024 {
            sample.extend_from_slice(pattern);
        }
        sample.truncate(512 * 1024);

        // gzip
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&sample).unwrap();
        let gz_bytes = gz.finish().unwrap();

        bench_ns("decode_gzip_512k_16k_chunks", 500, || {
            let mut dec = crate::client::bench_decoder_for("gzip");
            let mut total = 0usize;
            for c in gz_bytes.chunks(16 * 1024) {
                total += dec.push(c).unwrap().len();
            }
            total += dec.finish().unwrap().len();
            black_box(total);
        });

        // ws_deflate decompress (512 KiB)
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let ws_comp = rt.block_on(async {
            let mut d = crate::ws_deflate::Deflate::new(crate::ws_deflate::Params::default());
            d.compress(&sample).await.unwrap()
        });
        bench_ns("ws_deflate_decompress_512k", 400, || {
            let mut d = crate::ws_deflate::Deflate::new(crate::ws_deflate::Params {
                server_no_context_takeover: true,
                ..Default::default()
            });
            let out = rt.block_on(d.decompress(&ws_comp, 2 << 20)).unwrap();
            black_box(out.len());
        });
    }

    // 3. Per-request header build + own_headers + extract_mime_info
    {
        let client = crate::NetClient::new(crate::NetConfig { shared_asset_cache: None, ..Default::default() }).unwrap();
        let url = Url::parse("https://app.example.com/api/v1/items?page=1").unwrap();
        let mut req = crate::Request::get(url.clone(), crate::Destination::Fetch);
        req.origin = Some("https://app.example.com".into());
        req.top_level_site = Some("https://example.com".into());
        req.referrer = Some(Url::parse("https://app.example.com/dashboard").unwrap());
        bench_ns("build_headers_https", 100_000, || {
            let h = client.bench_build_headers(&req);
            black_box(h);
        });

        let mut resp_h = HeaderMap::new();
        for (k, v) in [
            ("content-type", "application/json; charset=utf-8"),
            ("cache-control", "public, max-age=3600"),
            ("etag", "\"1234567890abcdef\""),
            ("date", "Wed, 21 Oct 2025 07:28:00 GMT"),
            ("content-encoding", "gzip"),
            ("vary", "Accept-Encoding"),
            ("server", "nginx"),
            ("x-request-id", "req-0123456789abcdef"),
            ("strict-transport-security", "max-age=31536000; includeSubDomains"),
            ("x-content-type-options", "nosniff"),
        ] {
            resp_h.insert(header::HeaderName::from_static(k), HeaderValue::from_static(v));
        }
        bench_ns("own_headers_10", 100_000, || {
            let cloned = resp_h.clone();
            let owned = crate::client::bench_own_headers(cloned);
            black_box(owned);
        });
        bench_ns("extract_mime_info", 200_000, || {
            let info = crate::request::extract_mime_info(&resp_h);
            black_box(info);
        });
    }

    // 4. CSP checks (source list with many hosts/paths + hash list)
    {
        let origin = Url::parse("https://app.example.com/page").unwrap();
        let mut list = crate::csp::PolicyList::new(Some(&origin));
        list.add_header(
            "default-src 'self'; script-src 'self' 'unsafe-inline' https://cdn1.example.com/static/ https://cdn2.example.com/js/ https://cdn3.example.com:8443/app/ *.trusted.example.org https://analytics.example.net/v2/script.js 'sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=' 'sha256-BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=' 'sha256-CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC=' 'sha256-DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD=' 'sha256-EEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEEE=' 'sha256-FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF='; img-src 'self' data: https:",
            crate::csp::Disposition::Enforce,
        );
        let req_url = Url::parse("https://analytics.example.net/v2/script.js").unwrap();
        let csp_req = crate::csp::CspRequest::new(req_url, crate::csp::RequestDest::Script);
        bench_ns("csp_pre_request_12_sources", 100_000, || {
            let res = list.pre_request(&csp_req);
            black_box(res.blocked);
        });

        let inline_src = "window.__INIT__ = { user: 'alice', flags: [1, 2, 3, 4, 5], theme: 'dark' };";
        bench_ns("csp_inline_check_6_hashes", 50_000, || {
            let res = list.inline_check(crate::csp::InlineKind::Script, "", inline_src);
            black_box(res.blocked);
        });
    }

    // 5. CookieJar lookups & insecure Set-Cookie shadow check & delete_for_host
    {
        let mut jar = crate::CookieJar::new();
        let now = 1_761_031_680.0;
        for d in 0..100 {
            let u = Url::parse(&format!("https://s{d}.example.com/app/page")).unwrap();
            for k in 0..10 {
                jar.set_from_header(
                    &u,
                    &format!("c{k}=val{k}_{d}; Path=/; Max-Age=3600; Secure"),
                    crate::cookies::Access::Http,
                    now,
                );
            }
        }
        let dom_u = Url::parse("https://sub.s50.example.com/app/page").unwrap();
        jar.set_from_header(&dom_u, "shared=1; Domain=example.com; Path=/; Max-Age=3600", crate::cookies::Access::Http, now);
        jar.set_from_header(&dom_u, "hostc=2; Path=/app; Max-Age=3600", crate::cookies::Access::Http, now);

        bench_ns("cookie_header_for_1000_jar", 100_000, || {
            let h = jar.header_for_context(&dom_u, crate::cookies::SiteContext::SameSite, now + 10.0, None, false);
            black_box(h);
        });

        let http_u = Url::parse("http://sub.s50.example.com/app/page").unwrap();
        bench_ns("cookie_set_insecure_1000_jar", 50_000, || {
            let ok = jar.set_from_header(&http_u, "fresh=abc; Path=/; Max-Age=3600", crate::cookies::Access::Http, now);
            black_box(ok);
        });

        bench_ns("cookie_delete_for_host_1000_jar", 50_000, || {
            let n = jar.delete_for_host(&Url::parse("https://nope.other.test/").unwrap(), None);
            black_box(n);
        });
    }

    // 6. WebSocket frame masking (64 KiB payload)
    {
        let payload = vec![0x5Au8; 64 * 1024];
        bench_ns("ws_encode_frame_64k", 20_000, || {
            let f = crate::client::websocket::bench_encode_frame(0x2, false, &payload);
            black_box(f.len());
        });
    }

    // 7. StaticFiles lookup + Subscriptions emit
    {
        let dir = std::env::temp_dir().join(format!("pyro-net-bench-{}", std::process::id()));
        let _ = std::fs::create_dir_all(dir.join("assets"));
        std::fs::write(dir.join("index.html"), "<html>hello</html>").unwrap();
        std::fs::write(dir.join("assets/app.js"), "console.log(1);").unwrap();
        let sf = crate::StaticFiles::new(vec![("https://app.example.com".into(), dir.clone())]).unwrap();
        let _ = sf.preloaded();
        let url = Url::parse("https://app.example.com/assets/app.js").unwrap();
        bench_ns("static_files_lookup_hit", 200_000, || {
            let hit = sf.lookup(&url, false);
            black_box(hit.is_some());
        });
        let _ = std::fs::remove_dir_all(&dir);

        let subs = crate::subscription::Subscriptions::default();
        let sub = subs.subscribe(crate::SubscriptionLimits { max_events: 100_000, max_bytes: 1 << 30 }, None);
        let chunk = Bytes::from_static(&[1u8; 4096]);
        bench_ns("subscriptions_emit_recv", 100_000, || {
            subs.emit(crate::NetEvent::DataReceived {
                id: crate::RequestId(1),
                data: chunk.clone(),
                timestamp: 1.0,
            });
            let ev = sub.try_recv().unwrap();
            black_box(ev);
        });
    }

    // 8. End-to-end HTTP/2 large body transfer + DNS repeated lookups + full cached fetch
    {
        // Local H2 server serving 1 MiB body
        use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
        let cert = CertificateDer::from(include_bytes!("../tests/data/self-signed.der").to_vec());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(include_bytes!("../tests/data/self-signed.key.der").to_vec()));
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap();
        config.alpn_protocols = vec![b"h2".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = StdListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let body_1m = Bytes::from(vec![b'x'; 1024 * 1024]);
        let body_server = body_1m.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let local = tokio::task::LocalSet::new();
            local.block_on(&rt, async move {
                let listener = TcpListener::from_std(listener).unwrap();
                loop {
                    let Ok((tcp, _)) = listener.accept().await else { continue };
                    let (acceptor, body_server) = (acceptor.clone(), body_server.clone());
                    tokio::task::spawn_local(async move {
                        let Ok(tls) = acceptor.accept(tcp).await else { return };
                        let Ok(mut conn) = h2::server::handshake(tls).await else { return };
                        while let Some(Ok((req, mut respond))) = conn.accept().await {
                            let body_server = body_server.clone();
                            let path = req.uri().path().to_owned();
                            tokio::task::spawn_local(async move {
                                let mut b = http::Response::builder().status(200).header("content-type", "application/octet-stream");
                                if path == "/cached" {
                                    b = b.header("cache-control", "max-age=3600");
                                }
                                let Ok(mut s) = respond.send_response(b.body(()).unwrap(), false) else { return };
                                if path == "/big" {
                                    let _ = s.send_data(body_server, true);
                                } else {
                                    let _ = s.send_data(Bytes::from_static(b"ok"), true);
                                }
                            });
                        }
                    });
                }
            });
        });

        let client = crate::NetClient::new(crate::NetConfig { shared_asset_cache: None, ..Default::default() }).unwrap();
        client.set_ignore_certificate_errors(true);
        let big_url = Url::parse(&format!("https://127.0.0.1:{port}/big")).unwrap();
        let cached_url = Url::parse(&format!("https://127.0.0.1:{port}/cached")).unwrap();

        let do_fetch = |url: &Url| {
            let mut req = crate::Request::get(url.clone(), crate::Destination::Fetch);
            req.top_level_site = Some("https://127.0.0.1".into());
            req.origin = Some(url.origin().ascii_serialization());
            let (tx, rx) = std::sync::mpsc::channel();
            client.fetch(req, Box::new(move |ev| {
                if matches!(ev, crate::ResponseEvent::Finished { .. } | crate::ResponseEvent::Failed(_)) {
                    let _ = tx.send(());
                }
            }));
            rx.recv_timeout(Duration::from_secs(10)).unwrap();
        };

        // Warm connection and cache
        do_fetch(&cached_url);
        do_fetch(&big_url);

        bench_ns("e2e_h2_fetch_1mib_uncached", 50, || {
            do_fetch(&big_url);
        });

        bench_ns("e2e_fetch_http_cache_hit", 2_000, || {
            do_fetch(&cached_url);
        });

        // Repeated DNS lookups for a non-localhost hostname (simulated with Fake + TimedResolver::new() for real gai)
        {
            use tower_service::Service;
            let mut r = crate::timing::TimedResolver::new();
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let host: hyper_util::client::legacy::connect::dns::Name = "127.0.0.1".parse().unwrap();
            // Warm once
            let _ = rt.block_on(async { r.call(host.clone()).await });
            bench_ns("dns_resolve_repeated_ip_name", 2_000, || {
                let res = rt.block_on(async { r.call(host.clone()).await.unwrap().count() });
                black_box(res);
            });
        }
    }
}
