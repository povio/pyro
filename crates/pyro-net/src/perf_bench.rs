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

#[test]
#[ignore]
fn perf_bench_round2() {
    println!("=== pyro-net Round 2 benchmarks ===");

    // R2-1: build_headers_https with cookies + cross-site partition check
    {
        let client = crate::NetClient::new(crate::NetConfig { shared_asset_cache: None, ..Default::default() }).unwrap();
        let url = Url::parse("https://app.example.com/api/v1/items").unwrap();
        let now = crate::cookies::now_secs();
        {
            let mut jar = client.cookies().lock().unwrap();
            jar.set_from_header(&url, "sid=abc123; Path=/; Secure", crate::cookies::Access::Http, now);
            jar.set_from_header(&url, "pref=dark; Path=/; Secure", crate::cookies::Access::Http, now);
        }
        let mut req = crate::Request::get(url, crate::Destination::Fetch);
        req.origin = Some("https://app.example.com".into());
        req.top_level_site = Some("https://app.example.com".into());
        req.referrer = Some(Url::parse("https://app.example.com/dashboard").unwrap());
        bench_ns("r2_build_headers_https_cookies", 100_000, || {
            let h = client.bench_build_headers(&req);
            black_box(h.len());
        });
    }

    // R2-2: WS permessage-deflate compress (128 KiB JSON-like text)
    {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let payload = b"{\"type\":\"event\",\"seq\":12345,\"data\":\"the quick brown fox jumps over the lazy dog\"}\n".repeat(1500);
        let mut ctx = crate::ws_deflate::Deflate::new(crate::ws_deflate::Params::default());
        bench_ns("r2_ws_deflate_compress_128k", 300, || {
            let out = rt.block_on(ctx.compress(&payload)).unwrap();
            black_box(out.len());
        });
    }

    // R2-3: CORS needs_preflight & PreflightCache::covers
    {
        let mut simple_req = crate::Request::get(Url::parse("https://api.other.test/v1/data").unwrap(), crate::Destination::Fetch);
        simple_req.method = http::Method::POST;
        simple_req.headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("Application/X-WWW-Form-Urlencoded; charset=UTF-8"));
        simple_req.headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        bench_ns("r2_cors_needs_preflight_simple", 200_000, || {
            black_box(crate::cors::needs_preflight(&simple_req));
        });

        let mut pf_req = crate::Request::get(Url::parse("https://api.other.test/v1/items").unwrap(), crate::Destination::Fetch);
        pf_req.method = http::Method::PUT;
        pf_req.top_level_site = Some("https://app.example.com".into());
        pf_req.headers.insert(header::HeaderName::from_static("x-api-key"), HeaderValue::from_static("secret"));
        pf_req.headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let mut pf_resp = HeaderMap::new();
        pf_resp.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("https://app.example.com"));
        pf_resp.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, POST, PUT, DELETE"));
        pf_resp.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("content-type, x-api-key, x-trace-id"));
        pf_resp.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
        let mut pf_cache = crate::cors::PreflightCache::default();
        pf_cache.record(204, &pf_resp, &pf_req, "https://app.example.com").unwrap();
        bench_ns("r2_cors_preflight_cache_covers", 200_000, || {
            black_box(pf_cache.covers(&pf_req, "https://app.example.com"));
        });
    }

    // R2-4: HTTP cache lookup miss (populated cache)
    {
        let mut cache = crate::cache::HttpCache::new(64 * 1024 * 1024, 4 * 1024 * 1024);
        let now = 1_761_031_680.0;
        let mut req_h = HeaderMap::new();
        req_h.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip, br"));
        let mut resp_h = HeaderMap::new();
        resp_h.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=3600"));
        for i in 0..100 {
            let u = Url::parse(&format!("https://cdn.example.com/assets/chunk-{i}.js")).unwrap();
            cache.insert(
                Some("https://example.com\nhttps://example.com"),
                &u,
                &req_h,
                false,
                StatusCode::OK,
                &resp_h,
                Bytes::from_static(b"body"),
                now,
                now,
                http::Version::HTTP_2,
                4,
            );
        }
        let miss_url = Url::parse("https://cdn.example.com/assets/not-cached.js").unwrap();
        bench_ns("r2_http_cache_lookup_miss", 200_000, || {
            let l = cache.lookup(
                Some("https://example.com\nhttps://example.com"),
                &miss_url,
                &req_h,
                false,
                crate::CacheMode::Default,
                now + 10.0,
            );
            black_box(matches!(l, crate::cache::Lookup::Miss));
        });
    }

    // R2-5: referrer_for same-origin & cross-origin
    {
        let r = Url::parse("https://app.example.com/dashboard/settings?tab=security").unwrap();
        let same = Url::parse("https://app.example.com/api/v1/user").unwrap();
        let cross = Url::parse("https://cdn.other.net/static/app.js").unwrap();
        bench_ns("r2_referrer_for_same_origin", 200_000, || {
            let s = crate::referrer::referrer_for(&r, &same, crate::ReferrerPolicy::StrictOriginWhenCrossOrigin);
            black_box(s);
        });
        bench_ns("r2_referrer_for_cross_origin", 200_000, || {
            let s = crate::referrer::referrer_for(&r, &cross, crate::ReferrerPolicy::StrictOriginWhenCrossOrigin);
            black_box(s);
        });
    }

    // R2-6: ORB sniff + empty MediaSeen
    {
        let headers = HeaderMap::new();
        let html_body = b"   <!DOCTYPE html><html><head><title>Secret</title></head><body>data</body></html>";
        let media = crate::orb::MediaSeen::default();
        bench_ns("r2_orb_html_sniff_whole", 200_000, || {
            let d = match crate::orb::start(200, "text/plain", &headers, false, crate::orb::Media::No) {
                crate::orb::Start::Sniff(g) => g.finish(html_body),
                crate::orb::Start::Block => crate::orb::Decision::Block,
                crate::orb::Start::Allow => crate::orb::Decision::Allow,
            };
            black_box(d);
        });
        bench_ns("r2_orb_media_seen_empty", 200_000, || {
            black_box(media.verified("https://cdn.example.com/video.mp4"));
        });
    }

    // R2-7: Zstd chunked streaming decode (256 KiB in 8 KiB chunks)
    {
        let raw_payload: Vec<u8> = (0..(256 * 1024)).map(|i| (i % 251) as u8).collect();
        // Build valid multi-block zstd raw frame (64 KiB blocks)
        let mut frame = 0xFD2F_B528u32.to_le_bytes().to_vec();
        frame.push(0x00); // descriptor: no checksum, window descriptor present
        frame.push(0x30); // window descriptor
        let mut pieces = raw_payload.chunks(64 * 1024).peekable();
        while let Some(piece) = pieces.next() {
            let h = ((piece.len() as u32) << 3) | u32::from(pieces.peek().is_none());
            frame.extend_from_slice(&h.to_le_bytes()[..3]);
            frame.extend_from_slice(piece);
        }
        bench_ns("r2_zstd_decode_256k_8k_chunks", 500, || {
            let mut z = crate::zstd::Zstd::new();
            let mut total = 0usize;
            for chunk in frame.chunks(8 * 1024) {
                z.write_all(chunk).unwrap();
                let out = std::mem::take(z.out());
                total += out.len();
            }
            total += z.finish().unwrap().len();
            black_box(total);
        });
    }

    // R2-8: ConnectionAllowlist::allows & NoVarySearch
    {
        let resp_url = Url::parse("https://app.example.com/index.html").unwrap();
        let allowlist = crate::connection_allowlist::ConnectionAllowlist::parse(
            "(response-origin \"https://cdn.example.net/*\"); redirects=allow",
            crate::csp::Disposition::Enforce,
            &resp_url,
        )
        .unwrap();
        let target = Url::parse("https://app.example.com/api/items").unwrap();
        bench_ns("r2_conn_allowlist_origin_hit", 200_000, || {
            black_box(allowlist.allows(&target, false));
        });

        let mut nvs_h = HeaderMap::new();
        nvs_h.insert(header::HeaderName::from_static("no-vary-search"), HeaderValue::from_static("params"));
        let a = Url::parse("https://app.example.com/page?utm_source=x&id=1").unwrap();
        let b = Url::parse("https://app.example.com/page?utm_source=y&id=2").unwrap();
        bench_ns("r2_nvs_from_headers_and_equiv", 100_000, || {
            let nvs = crate::nvs::NoVarySearch::from_headers(&nvs_h);
            black_box(nvs.equivalent(&a, &b));
        });
    }
}

#[test]
#[ignore]
fn perf_bench_round3() {
    use base64::Engine as _;

    // R3-1: data_url::parse_str (256 KiB & 256 B base64)
    {
        let raw_big: Vec<u8> = (0..(256 * 1024)).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
        let b64_big = base64::engine::general_purpose::STANDARD.encode(&raw_big);
        let url_big = format!("data:image/png;base64,{b64_big}");
        bench_ns("r3_data_url_parse_256k_b64", 1_000, || {
            let out = crate::data_url::parse_str(&url_big).unwrap();
            black_box(out.1.len());
        });

        let raw_small: Vec<u8> = (0..256).map(|i| (i & 0xff) as u8).collect();
        let b64_small = base64::engine::general_purpose::STANDARD.encode(&raw_small);
        let url_small = format!("data:image/png;base64,{b64_small}");
        bench_ns("r3_data_url_parse_small_b64", 100_000, || {
            let out = crate::data_url::parse_str(&url_small).unwrap();
            black_box(out.1.len());
        });
    }

    // R3-3: client_hints::Store, dictionary::Dictionaries, auth::BasicSessions
    {
        let url = Url::parse("https://app.example.com/static/bundle.js").unwrap();
        let mut resp_h = HeaderMap::new();
        resp_h.insert(
            crate::client_hints::ACCEPT_CH,
            HeaderValue::from_static("Sec-CH-UA-Arch, Sec-CH-UA-Bitness, Sec-CH-UA-Model, Sec-CH-UA-Platform-Version, Sec-CH-DPR, Device-Memory"),
        );
        let mut store = crate::client_hints::Store::default();
        store.response(&url, &resp_h, true, true);
        let denied = vec!["ch-ua-model".to_owned(), "ch-viewport-width".to_owned()];
        bench_ns("r3_client_hints_add_to_unless", 50_000, || {
            let mut h = HeaderMap::with_capacity(8);
            store.add_to_unless(&url, true, &denied, Some((1440, 900)), None, &mut h);
            black_box(h.len());
        });
        bench_ns("r3_client_hints_hints_of", 100_000, || {
            let s = store.hints_of(&url);
            black_box(s);
        });

        let mut dicts = crate::dictionary::Dictionaries::default();
        let mut target_hdr = HeaderValue::from_static("");
        for i in 0..32 {
            let u = Url::parse(&format!("https://cdn.example.com/v{i}/dict.bin")).unwrap();
            let mut dh = HeaderMap::new();
            dh.insert(
                crate::dictionary::USE_AS_DICTIONARY,
                HeaderValue::from_str(&format!("match=\"/v{i}/*\"")).unwrap(),
            );
            let reg = crate::dictionary::parse_use_as_dictionary(&dh, &u).unwrap();
            let body = vec![(i as u8).wrapping_mul(17); 64];
            dicts.register(Some("https://example.com".into()), &u, reg, body, 1e12);
            if i == 0 {
                let (d, _) = dicts.best(Some("https://example.com"), &Url::parse("https://cdn.example.com/v0/app.js").unwrap(), "", 0.0).unwrap();
                target_hdr = HeaderValue::from_str(&crate::dictionary::hash_header(&d.hash)).unwrap();
            }
        }
        bench_ns("r3_dictionary_by_header", 50_000, || {
            let found = dicts.by_header(&target_hdr);
            black_box(found.is_some());
        });

        let mut auth = crate::auth::BasicSessions::default();
        auth.store(&Url::parse("https://app.example.com/api/v1/items").unwrap(), "api", HeaderValue::from_static("Basic dXNlcjpwYXNz"));
        let api_url = Url::parse("https://app.example.com/api/v1/users/42").unwrap();
        bench_ns("r3_basic_auth_preemptive", 100_000, || {
            let v = auth.preemptive(&api_url);
            black_box(v.is_some());
        });
    }

    // R3-4: timing_allowed (same-origin) & corp_check (UnsafeNone)
    {
        let url = Url::parse("https://app.example.com/assets/app.js").unwrap();
        let headers = HeaderMap::new();
        bench_ns("r3_timing_allowed_same_origin", 200_000, || {
            black_box(crate::timing::timing_allowed(&url, &headers, "https://app.example.com"));
        });

        let mut req = crate::Request::get(url.clone(), crate::Destination::Script);
        req.origin = Some("https://app.example.com".into());
        req.mode = crate::RequestMode::NoCors;
        let mut corp_headers = HeaderMap::new();
        corp_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/javascript"));
        bench_ns("r3_corp_check_unsafe_none", 200_000, || {
            black_box(crate::client::corp_check(&req, &url, &corp_headers).is_ok());
        });
    }

    // R3-6: csp::Policy::parse (realistic multi-directive CSP header)
    {
        let header = "default-src 'self'; script-src 'self' 'unsafe-inline' 'nonce-abc123XYZ' 'sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=' https://cdn.example.com https://*.analytics.example.net/v2/; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; img-src 'self' data: blob: https:; font-src 'self' https://fonts.gstatic.com; connect-src 'self' https://api.example.com wss://ws.example.com; frame-ancestors 'none'; base-uri 'self'; object-src 'none'";
        bench_ns("r3_csp_policy_parse", 50_000, || {
            let p = crate::csp::Policy::parse(header, crate::csp::PolicySource::Header, crate::csp::Disposition::Enforce);
            black_box(p.directives.len());
        });
    }
}
