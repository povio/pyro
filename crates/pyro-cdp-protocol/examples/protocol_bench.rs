//! Microbenchmarks of the protocol layer's hot paths (no engine, no sockets).
//! Run: `PYRO_JSC=system cargo run --release -p pyro-cdp-protocol --example protocol_bench`.

use std::hint::black_box;
use std::time::Instant;

use bytes::Bytes;
use http::{HeaderMap, Method, StatusCode};
use pyro_cdp_protocol::fetch_protocol::{EnableParams, InterceptState, RequestStage, ResourceType};
use pyro_cdp_protocol::msg::{self, CdpResult, Command};
use pyro_cdp_protocol::network_protocol::{
    base64_encode, BodyBudget, BodyLimits, BodyStore, Headers, NetworkTranslator,
};
use pyro_cdp_protocol::outbox::{Outbound, Outbox};
use pyro_cdp_protocol::runtime_protocol::{HandleBudget, HandleTable, RemoteObject};
use pyro_cdp_protocol::target::{Browser, ContextKey, Host, PageCommand, PageKey, Sink};
use pyro_cdp_protocol::ws::{Decoder, OutFrame, WsConfig};
use pyro_net::{Destination, NetEvent, RequestId, RequestInfo, ResponseHead, ResponseKind, Url};

/// Median ns per iteration over several rounds. `BENCH_FILTER` (substring)
/// runs only the matching benchmarks.
fn bench(name: &str, iters: u64, mut f: impl FnMut()) {
    if std::env::var("BENCH_FILTER").is_ok_and(|filter| !name.contains(&filter)) {
        return;
    }
    for _ in 0..iters.min(1000) {
        f();
    }
    let mut rounds = Vec::new();
    for _ in 0..9 {
        let t = Instant::now();
        for _ in 0..iters {
            f();
        }
        rounds.push(t.elapsed().as_nanos() as f64 / iters as f64);
    }
    rounds.sort_by(|a, b| a.partial_cmp(b).unwrap());
    println!("{name:<48} {:>12.1} ns/op", rounds[rounds.len() / 2]);
}

/// Drops frames like the connection writer does (returning them to the pool).
struct Drop1;
impl Sink for Drop1 {
    fn send(&mut self, frame: OutFrame) {
        black_box(frame.finish_text());
    }
}

#[derive(Default)]
struct MockHost {
    next: u64,
}

impl Host for MockHost {
    fn create_context(&mut self) -> CdpResult<ContextKey> {
        self.next += 1;
        Ok(self.next)
    }
    fn dispose_context(&mut self, _context: ContextKey) {}
    fn create_page(&mut self, _context: ContextKey) -> CdpResult<(PageKey, String)> {
        self.next += 1;
        Ok((self.next, format!("{:032X}", self.next + 1_000_000)))
    }
    fn navigate(&mut self, _page: PageKey, _url: &str) -> CdpResult<()> {
        Ok(())
    }
    fn close_page(&mut self, _page: PageKey) {}
    fn page_url(&self, _page: PageKey) -> String {
        "about:blank".into()
    }
    fn page_title(&self, _page: PageKey) -> String {
        String::new()
    }
    fn session_attached(&mut self, _page: PageKey, _session_id: &str) {}
    fn session_detached(&mut self, _page: PageKey, _session_id: &str) {}
    fn page_command(&mut self, cmd: PageCommand<'_, '_>, out: &mut dyn Sink) {
        black_box(cmd.page);
        out.send(msg::empty_result_frame(cmd.command.id, Some(cmd.session_id)));
    }
    fn browser_command(&mut self, command: &Command<'_>, _context: Option<ContextKey>, out: &mut dyn Sink) {
        out.send(msg::empty_result_frame(command.id, command.session_id()));
    }
}

fn client_frame(payload: &[u8]) -> Vec<u8> {
    let mask = [0x37, 0xfa, 0x21, 0x3d];
    let mut out = vec![0x81];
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
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

fn headers(n: usize) -> HeaderMap {
    let mut h = HeaderMap::new();
    for i in 0..n {
        let name: http::HeaderName = format!("x-header-{:02}", (i * 7919) % 97).parse().unwrap();
        h.append(name, format!("value-{i}-some-typical-header-content").parse().unwrap());
    }
    h
}

fn head(n_headers: usize) -> ResponseHead {
    ResponseHead {
        url: Url::parse("https://example.com/api/items?x=1").unwrap(),
        status: StatusCode::OK,
        status_text: "OK".into(),
        headers: headers(n_headers),
        mime: "application/json".into(),
        charset: Some("utf-8".into()),
        multipart_boundary: None,
        redirected: false,
        from_cache: false,
        from_prefetch_cache: false,
        kind: ResponseKind::Basic,
        remote_addr: Some("127.0.0.1:8080".into()),
        protocol: pyro_net::http::Version::HTTP_11,
        timing: Default::default(),
    }
}

fn main() {
    // --- Browser dispatch -------------------------------------------------
    let mut browser = Browser::new(MockHost::default());
    let mut sink = Drop1;
    let mut cap: Vec<OutFrame> = Vec::new();
    browser.handle_text(r#"{"id":1,"method":"Target.setAutoAttach","params":{"autoAttach":true,"waitForDebuggerOnStart":false,"flatten":true}}"#, &mut cap);
    for i in 0..16 {
        browser.handle_text(&format!(r#"{{"id":{},"method":"Target.createTarget","params":{{"url":"about:blank"}}}}"#, 10 + i), &mut cap);
    }
    let mut session = String::new();
    for f in cap.drain(..) {
        let bytes = f.finish_text();
        let wire = bytes.as_ref();
        let h = match wire[1] {
            126 => 4,
            127 => 10,
            _ => 2,
        };
        let v: serde_json::Value = serde_json::from_slice(&wire[h..]).unwrap();
        if let Some(s) = v["params"]["sessionId"].as_str() {
            session = s.to_owned();
        }
    }
    let page_cmd = format!(r#"{{"id":12345,"method":"Runtime.releaseObject","params":{{"objectId":"1.99"}},"sessionId":"{session}"}}"#);
    bench("dispatch: page command (16 targets)", 200_000, || browser.handle_text(black_box(&page_cmd), &mut sink));
    let browser_cmd = r#"{"id":12345,"method":"Browser.setDownloadBehavior","params":{"behavior":"allow","downloadPath":"/tmp/x"}}"#;
    bench("dispatch: browser command (fallback)", 200_000, || browser.handle_text(black_box(browser_cmd), &mut sink));
    let run_if = format!(r#"{{"id":7,"method":"Runtime.runIfWaitingForDebugger","sessionId":"{session}"}}"#);
    bench("dispatch: runIfWaitingForDebugger", 200_000, || browser.handle_text(black_box(&run_if), &mut sink));

    // --- Envelopes ----------------------------------------------------------
    let remote = RemoteObject::number(42.5);
    #[derive(serde::Serialize)]
    struct R<'a> {
        result: &'a RemoteObject,
    }
    bench("frame: result_frame (RemoteObject, sid)", 1_000_000, || {
        black_box(msg::result_frame(7, &R { result: &remote }, Some(black_box(&session))).finish_text());
    });
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Ev<'a> {
        frame_id: &'a str,
        name: &'a str,
        timestamp: f64,
    }
    let ev = Ev { frame_id: "AAAABBBBCCCCDDDDEEEEFFFF00001111", name: "DOMContentLoaded", timestamp: 1234.5678 };
    bench("frame: event_frame (lifecycle, sid)", 1_000_000, || {
        black_box(msg::event_frame("Page.lifecycleEvent", &ev, Some(black_box(&session))).finish_text());
    });
    bench("frame: empty_result_frame (sid)", 1_000_000, || {
        black_box(msg::empty_result_frame(7, Some(black_box(&session))).finish_text());
    });
    bench("frame: alternating empty/result/20KB", 300_000, {
        let big = "x".repeat(20_000);
        let mut i = 0u32;
        move || {
            i = i.wrapping_add(1);
            match i % 3 {
                0 => black_box(msg::empty_result_frame(7, Some("S")).finish_text()),
                1 => black_box(msg::result_frame(7, &R { result: &remote }, Some("S")).finish_text()),
                _ => black_box(msg::result_frame(7, &big, Some("S")).finish_text()),
            };
        }
    });
    let pyro = serde_json::json!({"ok": true});
    let png = vec![0x5au8; 200_000];
    bench("frame: binary_result_frame 200KB", 5_000, || {
        black_box(msg::binary_result_frame(1, &png, &pyro, Some("S")).finish_text());
    });

    // --- Command parsing / JSON scanning ----------------------------------
    let small = format!(r#"{{"id":42,"method":"DOM.describeNode","params":{{"backendNodeId":17,"depth":2}},"sessionId":"{session}"}}"#);
    bench("parse: small command", 2_000_000, || {
        black_box(msg::parse_command(black_box(&small)).unwrap());
    });
    let plain_src: String = (0..1_000_000).map(|i| (b'a' + (i % 26) as u8) as char).collect();
    let big_plain = format!(r#"{{"id":1,"method":"Runtime.callFunctionOn","params":{{"functionDeclaration":"{plain_src}","objectId":"1.2"}},"sessionId":"S"}}"#);
    bench("parse: 1MB plain functionDeclaration", 300, || {
        black_box(msg::parse_command(black_box(&big_plain)).unwrap());
    });
    let js_line = r#"  const value = obj[\"key\"] + compute(a, b);\n"#;
    let escaped_src = js_line.repeat(1_000_000 / js_line.len());
    let big_escaped = format!(r#"{{"id":1,"method":"Runtime.callFunctionOn","params":{{"functionDeclaration":"{escaped_src}","objectId":"1.2"}},"sessionId":"S"}}"#);
    bench("parse: 1MB escaped functionDeclaration", 300, || {
        black_box(msg::parse_command(black_box(&big_escaped)).unwrap());
    });
    bench("scan: scan_plain_str 1MB", 300, || {
        let s = format!("\"{plain_src}\"");
        black_box(msg::scan_plain_str(black_box(&s), 0));
    });
    let quoted = format!("\"{plain_src}\"");
    bench("scan: scan_plain_str 1MB (no alloc)", 1000, || {
        black_box(msg::scan_plain_str(black_box(&quoted), 0));
    });
    bench("scan: is_plain_json_str 1MB", 1000, || {
        black_box(msg::is_plain_json_str(black_box(&plain_src)));
    });
    bench("scan: is_plain_json_str 32B", 10_000_000, || {
        black_box(msg::is_plain_json_str(black_box(&session)));
    });

    // --- WebSocket decode --------------------------------------------------
    let frame_1m = client_frame(&vec![b'a'; 1 << 20]);
    let mut dec = Decoder::new(WsConfig::default());
    bench("ws: decode 1MiB text frame", 500, || {
        dec.feed(&frame_1m);
        black_box(dec.next_message().unwrap());
    });
    let frame_small = client_frame(small.as_bytes());
    let mut dec = Decoder::new(WsConfig::default());
    bench("ws: decode small text frame", 2_000_000, || {
        dec.feed(&frame_small);
        black_box(dec.next_message().unwrap());
    });

    // --- Network ------------------------------------------------------------
    let data_64k = vec![0xa5u8; 64 * 1024];
    bench("net: base64_encode 64KiB", 20_000, || {
        black_box(base64_encode(black_box(&data_64k)));
    });
    for n in [8usize, 24] {
        let h = headers(n);
        let mut buf = Vec::with_capacity(4096);
        bench(&format!("net: Headers serialize ({n} headers)"), 300_000, || {
            buf.clear();
            serde_json::to_writer(&mut buf, &Headers(black_box(&h))).unwrap();
            black_box(&buf);
        });
    }
    let req_headers = headers(12);
    let response_head = head(24);
    let mut t = NetworkTranslator::default();
    let mut n = 0u64;
    bench("net: translate+serialize request lifecycle", 100_000, || {
        n += 1;
        let id = RequestId(n);
        let events = [
            NetEvent::RequestWillBeSent {
                id,
                request: Box::new(RequestInfo {
                    url: Url::parse("https://example.com/api/items?x=1").unwrap(),
                    method: Method::POST,
                    headers: req_headers.clone(),
                    post_data: Some(Bytes::from_static(b"{\"a\":1,\"b\":[1,2,3]}")),
                    destination: Destination::Fetch,
                    frame_id: Some("F".into()),
                    loader_id: Some("L".into()),
                }),
                redirect_response: None,
                timestamp: 1.0,
                wall_time: 2.0,
            },
            NetEvent::ResponseReceived {
                id,
                head: Box::new(response_head.clone()),
                destination: Destination::Fetch,
                frame_id: Some("F".into()),
                loader_id: Some("L".into()),
                timestamp: 3.0,
            },
            NetEvent::DataReceived { id, data: Bytes::from_static(b"0123456789"), timestamp: 4.0 },
            NetEvent::LoadingFinished { id, encoded_len: 10, timestamp: 5.0 },
        ];
        for e in &events {
            if let Some((method, params)) = t.translate(e) {
                black_box(msg::event_frame(method, &params, Some("S")).finish_text());
            }
        }
    });
    let ws_text = Bytes::from("y".repeat(1024));
    bench("net: websocket frame event", 300_000, || {
        let e = NetEvent::WebSocket {
            id: RequestId(9),
            activity: Box::new(pyro_net::WebSocketActivity::FrameReceived { opcode: 1, payload: ws_text.clone() }),
            timestamp: 1.0,
        };
        if let Some((method, params)) = t.translate(&e) {
            black_box(msg::event_frame(method, &params, Some("S")).finish_text());
        }
    });
    let mut store = BodyStore::new(BodyBudget::new(BodyLimits::default()));
    let mut text_head = head(4);
    text_head.mime = "text/html".into();
    store.observe(&NetEvent::ResponseReceived {
        id: RequestId(1),
        head: Box::new(text_head),
        destination: Destination::Fetch,
        frame_id: None,
        loader_id: None,
        timestamp: 0.0,
    });
    store.observe(&NetEvent::DataReceived { id: RequestId(1), data: Bytes::from("h".repeat(100_000)), timestamp: 0.0 });
    store.observe(&NetEvent::LoadingFinished { id: RequestId(1), encoded_len: 0, timestamp: 0.0 });
    bench("net: BodyStore::get 100KB text", 50_000, || {
        black_box(store.get(RequestId(1)).unwrap());
    });

    // --- HandleTable --------------------------------------------------------
    let mut table: HandleTable<u32> = HandleTable::new(HandleBudget::new(1_000_000));
    for i in 0..100 {
        table.insert(1 + (i % 3) as i64, Some("keep"), i).unwrap();
    }
    bench("handles: insert+lookup+release", 2_000_000, || {
        let id = table.insert(2, Some("utility"), 7).unwrap();
        black_box(table.lookup(&id).unwrap().handle);
        black_box(table.release(&id));
    });
    bench("handles: insert+release (no group)", 2_000_000, || {
        let id = table.insert(3, None, 7).unwrap();
        black_box(table.release(&id));
    });

    // --- Fetch --------------------------------------------------------------
    let mut fetch_simple: InterceptState<u32> = InterceptState::default();
    let simple_params: EnableParams = serde_json::from_str(
        r#"{"patterns":[{"urlPattern":"*/api/*"},{"urlPattern":"*.png"},{"urlPattern":"http://example.com/foo*"}]}"#,
    )
    .unwrap();
    fetch_simple.enable(simple_params).unwrap();
    let url = "https://www.example.org/static/js/main.0123456789abcdef.chunk.js?v=12345";
    bench("fetch: matches (3 simple patterns)", 2_000_000, || {
        black_box(fetch_simple.matches(RequestStage::Request, black_box(url), ResourceType::Script));
    });
    let mut fetch: InterceptState<u32> = InterceptState::default();
    let params: EnableParams = serde_json::from_str(
        r#"{"patterns":[{"urlPattern":"*/api/*"},{"urlPattern":"*.png"},{"urlPattern":"http://example.com/foo*"},{"urlPattern":"*://cdn.*/lib?.js"}]}"#,
    )
    .unwrap();
    fetch.enable(params).unwrap();
    bench("fetch: matches (4 patterns w/ glob)", 2_000_000, || {
        black_box(fetch.matches(RequestStage::Request, black_box(url), ResourceType::Script));
    });
    bench("fetch: pause+take", 2_000_000, || {
        let id = fetch.pause(1).unwrap();
        black_box(fetch.take(&id).unwrap());
    });

    // --- Outbox -------------------------------------------------------------
    let (out, mut rx) = Outbox::channel(64 << 20);
    bench("outbox: push+try_recv small frame", 2_000_000, || {
        out.push(msg::empty_result_frame(1, Some("S")));
        if let Some(Outbound::Frame(f)) = rx.try_recv() {
            black_box(f);
        }
    });
}
