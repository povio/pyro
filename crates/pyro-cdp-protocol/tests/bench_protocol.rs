//! Standalone release microbenchmarks for `pyro-cdp-protocol` (Before vs After).
//!
//! Run with:
//! `CARGO_TARGET_DIR=/Users/xban1x/pyro/target cargo test --release -p pyro-cdp-protocol --test bench_protocol -- --ignored --nocapture`

use std::hint::black_box;
use std::net::SocketAddr;
use std::time::Instant;

use bytes::Bytes;
use http::{HeaderMap, Method, StatusCode};
use pyro_cdp_protocol::fetch_protocol::{EnableParams, InterceptState, ResourceType, RequestStage};
use pyro_cdp_protocol::msg::{self, CdpResult, Command};
use pyro_cdp_protocol::network_protocol::{
    BodyBudget, BodyLimits, BodyStore, NetworkTranslator,
};
use pyro_cdp_protocol::outbox::{Outbound, Outbox, DEFAULT_OUTBOUND_BUDGET};
use pyro_cdp_protocol::runtime_protocol::{parse_call_arguments, CallArgument, HandleBudget, HandleTable, RemoteObject};
use pyro_cdp_protocol::server::{Inbound, Server, ServerConfig, SessionChannels, SessionFactory};
use pyro_cdp_protocol::target::{Browser, ContextKey, Host, PageCommand, PageKey, Sink};
use pyro_cdp_protocol::ws::{Decoder, MessageRef, OutFrame, WsConfig};
use pyro_net::{Destination, NetEvent, RequestId, RequestInfo, ResponseHead, ResponseKind, Url, WebSocketActivity};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

fn measure<F: FnMut()>(name: &str, warmup: usize, iters: usize, mut f: F) {
    for _ in 0..warmup {
        f();
    }
    let mut samples = Vec::with_capacity(5);
    for _ in 0..5 {
        let t0 = Instant::now();
        for _ in 0..iters {
            f();
        }
        samples.push(t0.elapsed());
    }
    samples.sort();
    let med = samples[samples.len() / 2];
    let per_iter_ns = med.as_secs_f64() * 1e9 / (iters as f64);
    println!("BENCH | {name:<48} | {med:>10.3?} ({per_iter_ns:>10.1} ns/iter, iters={iters})");
}

// ---------- #1: Outbox + Server TCP burst ----------

struct BenchHost;
impl Host for BenchHost {
    fn create_context(&mut self) -> CdpResult<ContextKey> {
        Ok(1)
    }
    fn dispose_context(&mut self, _: ContextKey) {}
    fn create_page(&mut self, _: ContextKey) -> CdpResult<(PageKey, String)> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok((n, format!("T{n:031X}")))
    }
    fn navigate(&mut self, _: PageKey, _: &str) -> CdpResult<()> {
        Ok(())
    }
    fn close_page(&mut self, _: PageKey) {}
    fn page_url(&self, _: PageKey) -> String {
        "https://example.com/".into()
    }
    fn page_title(&self, _: PageKey) -> String {
        "Example".into()
    }
    fn session_attached(&mut self, _: PageKey, _: &str) {}
    fn session_detached(&mut self, _: PageKey, _: &str) {}
    fn page_command(&mut self, cmd: PageCommand<'_, '_>, out: &mut dyn Sink) {
        out.send(msg::empty_result_frame(cmd.command.id, Some(cmd.session_id)));
    }
    fn browser_command(&mut self, command: &Command<'_>, _: Option<ContextKey>, out: &mut dyn Sink) {
        out.send(msg::empty_result_frame(command.id, command.session_id()));
    }
}

struct BurstFactory;
impl SessionFactory for BurstFactory {
    fn start(&self, _peer: SocketAddr) -> std::io::Result<SessionChannels> {
        let (in_tx, mut in_rx) = mpsc::channel::<Inbound>(1024);
        let (out_tx, out_rx) = Outbox::channel(DEFAULT_OUTBOUND_BUDGET);
        std::thread::spawn(move || {
            let mut browser = Browser::new(BenchHost);
            let mut sink = out_tx;
            while let Some(msg) = in_rx.blocking_recv() {
                match msg {
                    Inbound::Text(text) => browser.handle_text(&text, &mut sink),
                    Inbound::Closed => break,
                }
            }
            browser.shutdown();
        });
        Ok(SessionChannels { inbound: in_tx, outbound: out_rx, finished: None, on_close: None })
    }
}

fn make_masked_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mask = [0x37, 0xfa, 0x21, 0x3d];
    let mut out = Vec::with_capacity(14 + payload.len());
    out.push(0x80 | opcode);
    if payload.len() < 126 {
        out.push(0x80 | payload.len() as u8);
    } else if payload.len() <= 0xFFFF {
        out.push(0x80 | 126);
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i & 3]));
    out
}

async fn read_ws_frame(s: &mut TcpStream, scratch: &mut Vec<u8>) {
    let mut h = [0u8; 2];
    s.read_exact(&mut h).await.unwrap();
    let len = match h[1] & 0x7f {
        126 => {
            let mut b = [0u8; 2];
            s.read_exact(&mut b).await.unwrap();
            u16::from_be_bytes(b) as usize
        }
        127 => {
            let mut b = [0u8; 8];
            s.read_exact(&mut b).await.unwrap();
            u64::from_be_bytes(b) as usize
        }
        n => n as usize,
    };
    scratch.resize(len, 0);
    s.read_exact(scratch).await.unwrap();
}

#[test]
#[ignore]
fn bench_all_protocol() {
    println!("=== pyro-cdp-protocol benchmark suite ===");

    // 1a. Outbox push + drain microbench (10,000 frames)
    {
        let (out, mut rx) = Outbox::channel(DEFAULT_OUTBOUND_BUDGET);
        measure("1a. outbox_push_drain_10k", 2, 10, || {
            for i in 0..10_000u64 {
                let mut f = OutFrame::take_pooled(128);
                f.payload().extend_from_slice(br#"{"id":"#);
                msg::write_u64(f.payload(), i);
                f.payload().extend_from_slice(br#","result":{"ok":true},"sessionId":"00000000000000000000000000000001"}"#);
                out.push(f);
            }
            let mut count = 0usize;
            while let Some(Outbound::Frame(fb)) = rx.try_recv() {
                count += fb.as_ref().len();
            }
            black_box(count);
        });
    }

    // 1b. Server TCP pipelined burst (1,000 commands over loopback WS)
    {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async {
            let server = Server::bind("127.0.0.1:0".parse().unwrap(), ServerConfig::default(), BurstFactory)
                .await
                .unwrap();
            let addr = server.local_addr().unwrap();
            tokio::spawn(server.run());

            let mut s = TcpStream::connect(addr).await.unwrap();
            let _ = s.set_nodelay(true);
            s.write_all(
                b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                  Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            )
            .await
            .unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                let mut b = [0u8; 1];
                s.read_exact(&mut b).await.unwrap();
                head.push(b[0]);
            }

            let mut burst = Vec::new();
            for i in 1..=1000u64 {
                let cmd = format!(r#"{{"id":{i},"method":"Browser.getVersion"}}"#);
                burst.extend_from_slice(&make_masked_frame(1, cmd.as_bytes()));
            }
            let mut scratch = Vec::new();
            // Warmup
            for _ in 0..2 {
                s.write_all(&burst).await.unwrap();
                for _ in 0..1000 {
                    read_ws_frame(&mut s, &mut scratch).await;
                }
            }
            let mut samples = Vec::new();
            for _ in 0..5 {
                let t0 = Instant::now();
                for _ in 0..5 {
                    s.write_all(&burst).await.unwrap();
                    for _ in 0..1000 {
                        read_ws_frame(&mut s, &mut scratch).await;
                    }
                }
                samples.push(t0.elapsed());
            }
            samples.sort();
            let med = samples[2];
            let per_iter_ns = med.as_secs_f64() * 1e9 / 5.0;
            println!(
                "BENCH | {:<48} | {:>10.3?} ({:>10.1} ns/iter, iters=5)",
                "1b. server_tcp_burst_1k_cmds", med, per_iter_ns
            );
        });
    }

    // 2a. BodyStore::append eviction with 3,900 zero-byte entries at head
    {
        let make_resp = |id: u64| NetEvent::ResponseReceived {
            id: RequestId(id),
            head: Box::new(ResponseHead {
                url: Url::parse("https://example.com/a").unwrap(),
                status: StatusCode::NO_CONTENT,
                status_text: "No Content".into(),
                headers: HeaderMap::new(),
                mime: "text/plain".into(),
                charset: None,
                multipart_boundary: None,
                redirected: false,
                from_cache: false,
                from_prefetch_cache: false,
                kind: ResponseKind::Basic,
                remote_addr: None,
                protocol: pyro_net::http::Version::HTTP_11,
                timing: Default::default(),
            }),
            destination: Destination::Fetch,
            frame_id: Some("F1".into()),
            loader_id: None,
            timestamp: 1.0,
        };
        let chunk = Bytes::from(vec![b'x'; 1024]);
        measure("2a. bodystore_evict_4k_empty_head_1k_chunks", 1, 5, || {
            let budget = BodyBudget::new(BodyLimits { total: 16 * 1024, per_body: 4096 });
            let mut store = BodyStore::new(budget);
            // 3,900 zero-byte responses at the head
            for id in 1..=3900u64 {
                store.observe(&make_resp(id));
                store.observe(&NetEvent::LoadingFinished { id: RequestId(id), encoded_len: 0, timestamp: 1.0 });
            }
            // Now stream 1,000 responses with 1 KiB each under tight 16 KiB budget
            for id in 3901..=4900u64 {
                store.observe(&make_resp(id));
                store.observe(&NetEvent::DataReceived { id: RequestId(id), data: chunk.clone(), timestamp: 2.0 });
                store.observe(&NetEvent::LoadingFinished { id: RequestId(id), encoded_len: 1024, timestamp: 2.0 });
            }
            black_box(store.retained_bytes());
        });
    }

    // 2b. BodyStore::get + msg::result_frame for 1 MiB binary & 1 MiB text body
    {
        let budget = BodyBudget::new(BodyLimits::default());
        let mut store = BodyStore::new(budget);
        let bin_chunks: Vec<Bytes> = (0..16).map(|i| Bytes::from(vec![(i * 17) as u8; 65536])).collect();
        let txt_chunk = Bytes::from(vec![b'a'; 1024 * 1024]);

        let resp = |id: u64, mime: &str| NetEvent::ResponseReceived {
            id: RequestId(id),
            head: Box::new(ResponseHead {
                url: Url::parse("https://example.com/big").unwrap(),
                status: StatusCode::OK,
                status_text: "OK".into(),
                headers: HeaderMap::new(),
                mime: mime.into(),
                charset: None,
                multipart_boundary: None,
                redirected: false,
                from_cache: false,
                from_prefetch_cache: false,
                kind: ResponseKind::Basic,
                remote_addr: None,
                protocol: pyro_net::http::Version::HTTP_11,
                timing: Default::default(),
            }),
            destination: Destination::Fetch,
            frame_id: Some("F1".into()),
            loader_id: None,
            timestamp: 1.0,
        };
        store.observe(&resp(10, "application/octet-stream"));
        for c in &bin_chunks {
            store.observe(&NetEvent::DataReceived { id: RequestId(10), data: c.clone(), timestamp: 1.0 });
        }
        store.observe(&NetEvent::LoadingFinished { id: RequestId(10), encoded_len: 1024 * 1024, timestamp: 1.0 });

        store.observe(&resp(11, "text/plain"));
        store.observe(&NetEvent::DataReceived { id: RequestId(11), data: txt_chunk.clone(), timestamp: 1.0 });
        store.observe(&NetEvent::LoadingFinished { id: RequestId(11), encoded_len: 1024 * 1024, timestamp: 1.0 });

        measure("2b. bodystore_get_1mb_binary_to_frame", 2, 20, || {
            let val = store.get_by_protocol_id("10").unwrap();
            let frame = msg::result_frame(1, &val, Some("S1")).finish_text();
            black_box(frame.as_ref().len());
        });
        measure("2b_new. bodystore_get_frame_1mb_binary", 2, 20, || {
            let frame = store.get_frame_by_protocol_id(1, "10", Some("S1")).unwrap().finish_text();
            black_box(frame.as_ref().len());
        });
        measure("2c. bodystore_get_1mb_text_to_frame", 2, 20, || {
            let val = store.get_by_protocol_id("11").unwrap();
            let frame = msg::result_frame(1, &val, Some("S1")).finish_text();
            black_box(frame.as_ref().len());
        });
        measure("2c_new. bodystore_get_frame_1mb_text", 2, 20, || {
            let frame = store.get_frame_by_protocol_id(1, "11", Some("S1")).unwrap().finish_text();
            black_box(frame.as_ref().len());
        });
    }

    // 2d. NetworkTranslator + event_frame (HTTP with 24 headers + POST + WebSocket frames)
    {
        let mut headers = HeaderMap::new();
        for i in 0..24 {
            let name = http::header::HeaderName::from_bytes(format!("x-header-{:02}", 24 - i).as_bytes()).unwrap();
            headers.append(name, http::HeaderValue::from_static("value-1234567890-abcdef"));
        }
        let post_body = Bytes::from_static(br#"{"user":"alice","action":"update","items":[1,2,3,4,5]}"#);
        let req_ev = NetEvent::RequestWillBeSent {
            id: RequestId(1),
            request: Box::new(RequestInfo {
                url: Url::parse("https://api.example.com/v1/items?limit=50").unwrap(),
                method: Method::POST,
                headers: headers.clone(),
                post_data: Some(post_body),
                destination: Destination::Fetch,
                frame_id: Some("F1".into()),
                loader_id: Some("L1".into()),
            }),
            redirect_response: None,
            timestamp: 1.25,
            wall_time: 1_700_000_000.5,
        };
        let resp_ev = NetEvent::ResponseReceived {
            id: RequestId(1),
            head: Box::new(ResponseHead {
                url: Url::parse("https://api.example.com/v1/items?limit=50").unwrap(),
                status: StatusCode::OK,
                status_text: "OK".into(),
                headers,
                mime: "application/json".into(),
                charset: Some("utf-8".into()),
                multipart_boundary: None,
                redirected: false,
                from_cache: false,
                from_prefetch_cache: false,
                kind: ResponseKind::Basic,
                remote_addr: Some("127.0.0.1:443".into()),
                protocol: pyro_net::http::Version::HTTP_2,
                timing: Default::default(),
            }),
            destination: Destination::Fetch,
            frame_id: Some("F1".into()),
            loader_id: Some("L1".into()),
            timestamp: 1.5,
        };
        let fin_ev = NetEvent::LoadingFinished { id: RequestId(1), encoded_len: 4096, timestamp: 1.6 };
        let ws_ev = NetEvent::WebSocket {
            id: RequestId(99),
            activity: Box::new(WebSocketActivity::FrameReceived {
                opcode: 1,
                payload: Bytes::from_static(br#"{"type":"tick","price":123.45,"volume":999}"#),
            }),
            timestamp: 2.0,
        };

        let mut tr = NetworkTranslator::default();
        measure("2d. network_translate_http_lifecycle_24hdrs", 50, 2_000, || {
            for ev in [&req_ev, &resp_ev, &fin_ev] {
                if let Some((m, p)) = tr.translate(ev) {
                    let f = msg::event_frame(m, &p, Some("S1")).finish_text();
                    black_box(f.as_ref().len());
                }
            }
        });
        measure("2e. network_translate_ws_frame_event", 50, 10_000, || {
            if let Some((m, p)) = tr.translate(&ws_ev) {
                let f = msg::event_frame(m, &p, Some("S1")).finish_text();
                black_box(f.as_ref().len());
            }
        });
    }

    // 3. Fetch InterceptState::matches (multi-pattern + multi-wildcard + mismatched stage/type)
    {
        let mut state_multi: InterceptState<u32> = InterceptState::default();
        let mut pat_json = String::from(r#"{"patterns":["#);
        for i in 0..32 {
            if i > 0 {
                pat_json.push(',');
            }
            pat_json.push_str(&format!(
                r#"{{"urlPattern":"https://*.cdn{i}.example.com/assets/*/v*/*.js","resourceType":"Script","requestStage":"Request"}}"#
            ));
        }
        pat_json.push_str("]}");
        state_multi.enable(serde_json::from_str::<EnableParams>(&pat_json).unwrap()).unwrap();

        let urls = [
            "https://static.cdn31.example.com/assets/app/v2/bundle.main.js",
            "https://static.cdn99.example.com/assets/app/v2/other.css",
            "https://api.example.com/v1/users/12345/profile?include=roles",
            "https://sub.cdn15.example.com/assets/lib/v10/chunk.js",
        ];

        measure("3a. fetch_matches_32_multistar_script", 10, 5_000, || {
            let mut hits = 0usize;
            for url in &urls {
                if state_multi.matches(RequestStage::Request, url, ResourceType::Script) {
                    hits += 1;
                }
            }
            black_box(hits);
        });
        measure("3b. fetch_matches_32_stage_type_mismatch", 10, 20_000, || {
            let mut hits = 0usize;
            for url in &urls {
                if state_multi.matches(RequestStage::Response, url, ResourceType::Image) {
                    hits += 1;
                }
            }
            black_box(hits);
        });
    }

    // 4. WebSocket Decoder (small 128B frames & large 300 KiB frames)
    {
        let small_payload = br#"{"id":42,"method":"Runtime.evaluate","params":{"expression":"1+1","returnByValue":true},"sessionId":"S1"}"#;
        let small_wire = make_masked_frame(1, small_payload);
        let mut small_batch = Vec::with_capacity(small_wire.len() * 100);
        for _ in 0..100 {
            small_batch.extend_from_slice(&small_wire);
        }
        let mut dec = Decoder::new(WsConfig::default());
        measure("4a. ws_decode_100x_105b_frames", 10, 500, || {
            dec.feed(&small_batch);
            let mut n = 0usize;
            while let Some(m) = dec.next_message().unwrap() {
                if let pyro_cdp_protocol::ws::Message::Text(t) = m {
                    n += t.len();
                }
            }
            black_box(n);
        });
        measure("4a_new. ws_decode_ref_100x_105b_frames", 10, 500, || {
            dec.feed(&small_batch);
            let mut n = 0usize;
            while let Some(m) = dec.next_message_ref().unwrap() {
                if let MessageRef::Text(t) = m {
                    n += t.len();
                }
            }
            black_box(n);
        });

        let mut big_payload = Vec::with_capacity(320 * 1024);
        big_payload.extend_from_slice(br#"{"id":7,"method":"Runtime.callFunctionOn","params":{"functionDeclaration":""#);
        big_payload.extend(std::iter::repeat_n(b'a', 300 * 1024));
        big_payload.extend_from_slice(br#"","arguments":[]},"sessionId":"S1"}"#);
        let big_wire = make_masked_frame(1, &big_payload);
        let mut dec_big = Decoder::new(WsConfig::default());
        measure("4b. ws_decode_300kb_frame", 5, 200, || {
            let mut cur = std::io::Cursor::new(&big_wire);
            while cur.position() < big_wire.len() as u64 {
                dec_big.read_from(&mut cur, 64 * 1024).unwrap();
            }
            let m = dec_big.next_message().unwrap().unwrap();
            black_box(m);
        });
        measure("4b_new. ws_decode_ref_300kb_frame", 5, 200, || {
            let mut cur = std::io::Cursor::new(&big_wire);
            while cur.position() < big_wire.len() as u64 {
                dec_big.read_from(&mut cur, 64 * 1024).unwrap();
            }
            let m = dec_big.next_message_ref().unwrap().unwrap();
            black_box(m);
        });
    }

    // 5. JSON msg primitives, surrogate fallback, CallArgument, HandleTable
    {
        let big_plain_str = "x".repeat(64 * 1024);
        measure("5a. msg_is_plain_json_str_64kb", 10, 2_000, || {
            black_box(msg::is_plain_json_str(black_box(&big_plain_str)));
        });

        let mut cmd_surrogate = String::with_capacity(65 * 1024);
        cmd_surrogate.push_str(r#"{"id":99,"method":"Runtime.evaluate","params":{"expression":""#);
        for _ in 0..32_000 {
            cmd_surrogate.push_str("ab");
        }
        cmd_surrogate.push_str(r#"\uD83D\uDE00"},"sessionId":"S1"}"#);
        measure("5b. msg_parse_command_64kb_with_surrogate", 5, 500, || {
            let c = msg::parse_command(black_box(&cmd_surrogate)).unwrap();
            black_box(c.id);
        });

        let call_args_json = r#"[{"value":{"selector":"div.row > span","timeout":5000,"strict":true}},{"objectId":"1.42"},{"value":"hello world"},{"unserializableValue":"NaN"}]"#;
        measure("5c. runtime_call_arguments_parse", 50, 20_000, || {
            let args: Vec<CallArgument> = serde_json::from_str(black_box(call_args_json)).unwrap();
            let mut n = 0usize;
            for a in &args {
                let _ = black_box(a.decode().unwrap());
                n += 1;
            }
            black_box(n);
        });
        measure("5c_new. runtime_call_arguments_parse_ref", 50, 20_000, || {
            let args = parse_call_arguments(black_box(call_args_json)).unwrap();
            let mut n = 0usize;
            for a in &args {
                let _ = black_box(a.decode().unwrap());
                n += 1;
            }
            black_box(n);
        });

        let mut table: HandleTable<u64> = HandleTable::new(HandleBudget::new(HandleBudget::DEFAULT_LIMIT));
        measure("5d. handle_table_insert_lookup_release_1k", 5, 100, || {
            let mut ids = Vec::with_capacity(1000);
            for i in 0..1000u64 {
                ids.push(table.insert(1, Some("console"), i).unwrap());
            }
            let mut sum = 0u64;
            for id in &ids {
                sum += *table.get(id).unwrap().1;
            }
            for id in &ids {
                black_box(table.release(id));
            }
            black_box(sum);
        });

        measure("5e. remote_object_number_1k", 10, 200, || {
            let mut n = 0usize;
            for i in 0..1000 {
                let r = RemoteObject::number(if i % 3 == 0 { f64::NAN } else { (i as f64) * 1.25 + 100.5 });
                n += r.description.as_deref().map_or(0, str::len);
            }
            black_box(n);
        });
    }

    // 6. Browser (target.rs) multi-target dispatch & O(T*S^2) teardown
    {
        let mut browser = Browser::new(BenchHost);
        let mut sink: Vec<OutFrame> = Vec::new();
        browser.handle_text(r#"{"id":1,"method":"Target.setAutoAttach","params":{"autoAttach":true,"waitForDebuggerOnStart":false,"flatten":true}}"#, &mut sink);
        sink.clear();
        let mut last_sid = String::new();
        for i in 0..64u64 {
            browser.handle_text(&format!(r#"{{"id":{},"method":"Target.createTarget","params":{{"url":"about:blank"}}}}"#, i + 10), &mut sink);
            for f in sink.drain(..) {
                let bytes = f.finish_text();
                let wire = bytes.as_ref();
                let hdr = match wire[1] { 126 => 4, 127 => 10, _ => 2 };
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&wire[hdr..]) {
                    if v["method"] == "Target.attachedToTarget" {
                        if let Some(s) = v["params"]["sessionId"].as_str() {
                            last_sid = s.to_owned();
                        }
                    }
                }
            }
        }
        let page_cmd = format!(r#"{{"id":999,"method":"Page.enable","sessionId":"{last_sid}"}}"#);
        measure("6a. target_dispatch_64th_target_page_cmd", 50, 20_000, || {
            browser.handle_text(black_box(&page_cmd), &mut sink);
            sink.clear();
        });

        let browser_cmd = r#"{"id":1000,"method":"Browser.setDownloadBehavior","params":{"behavior":"deny"}}"#;
        measure("6b. target_dispatch_host_browser_cmd", 50, 20_000, || {
            browser.handle_text(black_box(browser_cmd), &mut sink);
            sink.clear();
        });

        // 6c. Teardown of a browser context with 64 targets x 3 sessions = 192 sessions (measure dispose only)
        {
            let build_ctx = || {
                let mut b = Browser::new(BenchHost);
                let mut s: Vec<OutFrame> = Vec::new();
                b.handle_text(r#"{"id":1,"method":"Target.setAutoAttach","params":{"autoAttach":true,"waitForDebuggerOnStart":false,"flatten":true}}"#, &mut s);
                b.handle_text(r#"{"id":2,"method":"Target.createBrowserContext"}"#, &mut s);
                let ctx_frame = s.pop().unwrap().finish_text();
                let w = ctx_frame.as_ref();
                let hdr = match w[1] { 126 => 4, 127 => 10, _ => 2 };
                let ctx_id = serde_json::from_slice::<serde_json::Value>(&w[hdr..]).unwrap()["result"]["browserContextId"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                s.clear();
                for i in 0..64u64 {
                    b.handle_text(
                        &format!(r#"{{"id":{},"method":"Target.createTarget","params":{{"url":"about:blank","browserContextId":"{ctx_id}"}}}}"#, i + 10),
                        &mut s,
                    );
                    let res = s.pop().unwrap().finish_text();
                    let rw = res.as_ref();
                    let rhdr = match rw[1] { 126 => 4, 127 => 10, _ => 2 };
                    let tid = serde_json::from_slice::<serde_json::Value>(&rw[rhdr..]).unwrap()["result"]["targetId"]
                        .as_str()
                        .unwrap()
                        .to_owned();
                    s.clear();
                    for k in 0..2u64 {
                        b.handle_text(
                            &format!(r#"{{"id":{},"method":"Target.attachToTarget","params":{{"targetId":"{tid}","flatten":true}}}}"#, i * 10 + k + 1000),
                            &mut s,
                        );
                        s.clear();
                    }
                }
                let dispose_cmd = format!(r#"{{"id":9999,"method":"Target.disposeBrowserContext","params":{{"browserContextId":"{ctx_id}"}}}}"#);
                (b, dispose_cmd)
            };
            // Warmup
            {
                let (mut b, cmd) = build_ctx();
                let mut s: Vec<OutFrame> = Vec::new();
                b.handle_text(&cmd, &mut s);
                black_box(s.len());
            }
            let mut samples = Vec::new();
            for _ in 0..5 {
                let mut total = std::time::Duration::ZERO;
                for _ in 0..20 {
                    let (mut b, cmd) = build_ctx();
                    let mut s: Vec<OutFrame> = Vec::new();
                    let t0 = Instant::now();
                    b.handle_text(&cmd, &mut s);
                    total += t0.elapsed();
                    black_box(s.len());
                }
                samples.push(total);
            }
            samples.sort();
            let med = samples[2];
            let per_iter_ns = med.as_secs_f64() * 1e9 / 20.0;
            println!(
                "BENCH | {:<48} | {:>10.3?} ({:>10.1} ns/iter, iters=20)",
                "6c. target_dispose_ctx_64_targets_192_sessions", med, per_iter_ns
            );
        }
    }
}
