use std::time::Instant;

use pyro_agent::annotate::{annotate_png, annotate_rgba, AnnotationBox};
use pyro_agent::cdp_client::CdpClient;
use pyro_agent::protocol::{CommandRequest, SecurityConfig, SessionInitConfig, PROTOCOL_VERSION};
use pyro_agent::security::{fence_untrusted, Capabilities, OriginPolicy, SecurityGuard};
use pyro_agent::session::AgentSession;
use pyro_agent::snapshot::{
    diff_snapshots, render_snapshot, render_snapshot_text_only, SnapshotOptions,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

fn build_large_aria_tree(sections: usize, items_per_section: usize) -> Value {
    let mut children = Vec::with_capacity(sections);
    let mut ref_idx = 1usize;
    for s in 0..sections {
        let mut sec_children = Vec::with_capacity(items_per_section);
        sec_children.push(json!({
            "role": "heading",
            "name": format!("Section {s}: \"Overview\" & Details"),
            "level": 2,
            "children": []
        }));
        for i in 0..items_per_section {
            let r1 = format!("e{ref_idx}");
            ref_idx += 1;
            let r2 = format!("e{ref_idx}");
            ref_idx += 1;
            sec_children.push(json!({
                "role": "generic",
                "name": "",
                "children": [
                    {
                        "role": "generic",
                        "name": "",
                        "children": [
                            {
                                "role": "button",
                                "name": format!("Action \"Item\" {s}-{i}\nLine2"),
                                "ref": r1,
                                "disabled": (i % 7 == 0),
                                "expanded": (i % 3 == 0),
                                "children": []
                            },
                            {
                                "role": "link",
                                "name": format!("Link to item {i}"),
                                "ref": r2,
                                "props": { "url": format!("https://example.com/s/{s}/i/{i}") },
                                "children": []
                            },
                            {
                                "role": "generic",
                                "name": "",
                                "children": [format!("Plain description text for item {s}-{i}")]
                            }
                        ]
                    }
                ]
            }));
        }
        children.push(json!({
            "role": "region",
            "name": format!("Region {s}"),
            "children": sec_children
        }));
    }
    json!({
        "role": "fragment",
        "name": "",
        "children": children
    })
}

fn make_test_png(w: u32, h: u32) -> Vec<u8> {
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            rgba[idx] = (x & 0xFF) as u8;
            rgba[idx + 1] = (y & 0xFF) as u8;
            rgba[idx + 2] = ((x ^ y) & 0xFF) as u8;
            rgba[idx + 3] = 255;
        }
    }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&rgba).unwrap();
    drop(writer);
    out
}

async fn start_mock_cdp_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let _ = stream.set_nodelay(true);
        let (r, mut w) = stream.into_split();
        let mut reader = BufReader::new(r);
        let mut key = String::new();
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).await.unwrap();
            if n == 0 || line == "\r\n" {
                break;
            }
            if let Some(rest) = line.strip_prefix("Sec-WebSocket-Key:") {
                key = rest.trim().to_string();
            }
        }
        use base64::Engine as _;
        let mut hasher = Sha256::new();
        // We don't even need exact Sec-WebSocket-Accept because CdpClient only checks "101".
        hasher.update(key.as_bytes());
        let accept = base64::engine::general_purpose::STANDARD.encode(hasher.finalize());
        let resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        w.write_all(resp.as_bytes()).await.unwrap();

        loop {
            let mut hdr = [0u8; 2];
            if reader.read_exact(&mut hdr).await.is_err() {
                break;
            }
            let masked = (hdr[1] & 0x80) != 0;
            let mut len = (hdr[1] & 0x7F) as u64;
            if len == 126 {
                let mut ext = [0u8; 2];
                reader.read_exact(&mut ext).await.unwrap();
                len = u16::from_be_bytes(ext) as u64;
            } else if len == 127 {
                let mut ext = [0u8; 8];
                reader.read_exact(&mut ext).await.unwrap();
                len = u64::from_be_bytes(ext);
            }
            let mask = if masked {
                let mut m = [0u8; 4];
                reader.read_exact(&mut m).await.unwrap();
                Some(m)
            } else {
                None
            };
            let mut payload = vec![0u8; len as usize];
            reader.read_exact(&mut payload).await.unwrap();
            if let Some(m) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i & 3];
                }
            }
            let req: Value = serde_json::from_slice(&payload).unwrap();
            let id = req.get("id").and_then(Value::as_u64).unwrap();
            let reply = format!("{{\"id\":{id},\"result\":{{\"ok\":true}}}}");
            let rb = reply.as_bytes();
            let mut frame = Vec::with_capacity(2 + rb.len());
            frame.push(0x81);
            if rb.len() < 126 {
                frame.push(rb.len() as u8);
            } else {
                frame.push(126);
                frame.extend_from_slice(&(rb.len() as u16).to_be_bytes());
            }
            frame.extend_from_slice(rb);
            w.write_all(&frame).await.unwrap();
        }
    });
    format!("ws://{addr}/")
}

#[test]
fn bench_hotpaths() {
    // 1. render_snapshot (compact + interactive)
    let tree = build_large_aria_tree(20, 25); // 500 items, ~2000 nodes, 1000 refs
    let opts_full = SnapshotOptions {
        compact: true,
        ..Default::default()
    };
    let opts_inter = SnapshotOptions {
        interactive: true,
        ..Default::default()
    };

    // Warmup
    let snap_a = render_snapshot(&tree, &opts_full);
    let _ = render_snapshot(&tree, &opts_inter);

    let iters = 200;
    let t0 = Instant::now();
    for _ in 0..iters {
        let s = render_snapshot(&tree, &opts_full);
        std::hint::black_box(s);
    }
    let dt_full = t0.elapsed();

    let t0 = Instant::now();
    for _ in 0..iters {
        let s = render_snapshot(&tree, &opts_inter);
        std::hint::black_box(s);
    }
    let dt_inter = t0.elapsed();

    let t0 = Instant::now();
    for _ in 0..iters {
        let s = render_snapshot_text_only(&tree, &opts_inter);
        std::hint::black_box(s);
    }
    let dt_inter_text_only = t0.elapsed();

    // 2. diff_snapshots (small 2-line change & scattered 30-line change)
    let mut lines_b: Vec<String> = snap_a.text.lines().take(400).map(String::from).collect();
    let prev = lines_b.join("\n");
    lines_b[10] = "- button \"Changed 10\" [ref=@e999]".into();
    lines_b[200] = "- button \"Changed 200\" [ref=@e998]".into();
    let curr = lines_b.join("\n");

    let mut lines_c: Vec<String> = snap_a.text.lines().take(400).map(String::from).collect();
    for k in (5..395).step_by(13) {
        lines_c[k] = format!("- button \"Mutated line {k}\" [ref=@e{}]", 5000 + k);
    }
    let curr_scattered = lines_c.join("\n");

    let t0 = Instant::now();
    for _ in 0..200 {
        let d = diff_snapshots(&prev, &curr);
        std::hint::black_box(d);
    }
    let dt_diff = t0.elapsed();

    let t0 = Instant::now();
    for _ in 0..200 {
        let d = diff_snapshots(&prev, &curr_scattered);
        std::hint::black_box(d);
    }
    let dt_diff_scattered = t0.elapsed();

    // 3. annotate_png & annotate_rgba (1280x720, 64 boxes)
    let png_bytes = make_test_png(1280, 720);
    let mut raw_rgba = vec![0u8; 1280 * 720 * 4];
    for y in 0..720u32 {
        for x in 0..1280u32 {
            let idx = ((y * 1280 + x) * 4) as usize;
            raw_rgba[idx] = (x & 0xFF) as u8;
            raw_rgba[idx + 1] = (y & 0xFF) as u8;
            raw_rgba[idx + 2] = ((x ^ y) & 0xFF) as u8;
            raw_rgba[idx + 3] = 255;
        }
    }
    let boxes: Vec<AnnotationBox> = (0..64)
        .map(|i| AnnotationBox {
            label: format!("@e{}", i + 1),
            x: ((i % 8) * 140 + 20) as f64,
            y: ((i / 8) * 80 + 20) as f64,
            width: 100.0,
            height: 40.0,
        })
        .collect();
    let t0 = Instant::now();
    for _ in 0..10 {
        let out = annotate_png(&png_bytes, &boxes).unwrap();
        std::hint::black_box(out);
    }
    let dt_annotate = t0.elapsed();

    let t0 = Instant::now();
    for _ in 0..10 {
        let mut buf = raw_rgba.clone();
        let out = annotate_rgba(&mut buf, 1280, 720, &boxes).unwrap();
        std::hint::black_box(out);
    }
    let dt_annotate_rgba = t0.elapsed();

    // 4. OriginPolicy::check, Capabilities::require, fence_untrusted
    let policy = OriginPolicy::from_lists(
        &["https://app.example.com".into(), "*.trusted.org".into()],
        &["evil.trusted.org".into()],
    )
    .unwrap();
    let urls = [
        "https://app.example.com/api/v1/users",
        "https://cdn.trusted.org/assets/main.js",
        "https://evil.trusted.org/tracker.js",
        "data:image/png;base64,iVBORw0KGgo=",
        "about:blank",
    ];
    let t0 = Instant::now();
    for i in 0..100_000 {
        let _ = std::hint::black_box(policy.check(urls[i % urls.len()]));
    }
    let dt_origin = t0.elapsed();

    let caps = Capabilities::parse(Some("core,tabs,files,network"), false).unwrap();
    let cap_names = ["core", "tabs", "evaluate", "files", "profiles", "network"];
    let t0 = Instant::now();
    for i in 0..1_000_000 {
        let _ = std::hint::black_box(caps.has(cap_names[i % cap_names.len()]));
    }
    let dt_caps = t0.elapsed();

    let sample_text = "Some untrusted page content\nwith multiple lines.";
    let t0 = Instant::now();
    for _ in 0..20_000 {
        let f = fence_untrusted(sample_text);
        std::hint::black_box(f);
    }
    let dt_fence = t0.elapsed();

    // 5. CdpClient::send round-trips (2000 messages with ~1KB payload)
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .unwrap();
    let dt_cdp = rt.block_on(async {
        let ws_url = start_mock_cdp_server().await;
        let client = CdpClient::connect(&ws_url).await.unwrap();
        let big_str = "x".repeat(1024);
        let t0 = Instant::now();
        for i in 0..2000 {
            let res = client
                .send(
                    "Pyro.run",
                    json!({ "steps": [{ "eval": { "expression": big_str, "idx": i } }] }),
                    Some("session-1"),
                )
                .await
                .unwrap();
            std::hint::black_box(res);
        }
        t0.elapsed()
    });

    // 6. AgentSession::execute("snapshot") with 1000 refs in mode:"agent" + noisy events
    let agent_snap_payload = json!({
        "reads": {
            "tree": {
                "text": snap_a.text,
                "refs": snap_a.refs,
                "truncated": false
            },
            "meta": {
                "url": "https://example.com/app",
                "title": "Example App"
            }
        }
    })
    .to_string();
    let (
        dt_session_snap,
        dt_session_snap_text_only,
        dt_session_network,
        dt_session_noisy,
        dt_session_connect,
    ) = rt.block_on(async {
        let ws_url = start_agent_mock_cdp_server(agent_snap_payload).await;
        let init = SessionInitConfig {
            session: "bench".into(),
            ..Default::default()
        };
        let guard = SecurityGuard::new(SecurityConfig::default(), None).unwrap();
        let t_conn = Instant::now();
        let mut session = AgentSession::connect(&ws_url, init, guard).await.unwrap();
        let dt_conn = t_conn.elapsed();

        let snap_req = CommandRequest {
            v: PROTOCOL_VERSION,
            id: 1,
            cmd: "snapshot".into(),
            args: json!({ "interactive": true }),
            explicit_security: None,
            explicit_init: None,
            cwd: None,
            want_data: true,
        };
        // Warmup
        let _ = session.execute(&snap_req).await;

        let t0 = Instant::now();
        for _ in 0..100 {
            let r = session.execute(&snap_req).await;
            assert!(r.ok);
            std::hint::black_box(r);
        }
        let dt_snap = t0.elapsed();

        let snap_req_no_data = CommandRequest {
            v: PROTOCOL_VERSION,
            id: 1,
            cmd: "snapshot".into(),
            args: json!({ "interactive": true }),
            explicit_security: None,
            explicit_init: None,
            cwd: None,
            want_data: false,
        };
        let mut wire_buf = Vec::with_capacity(131072);
        let t0 = Instant::now();
        for _ in 0..100 {
            let r = session.execute(&snap_req_no_data).await;
            assert!(r.ok);
            wire_buf.clear();
            r.write_json(&mut wire_buf).unwrap();
            std::hint::black_box(&wire_buf);
        }
        let dt_snap_no_data = t0.elapsed();

        // Trigger 500 Network.requestWillBeSent + 500 Network.responseReceived events
        let t0 = Instant::now();
        let burst_req = CommandRequest {
            v: PROTOCOL_VERSION,
            id: 2,
            cmd: "eval".into(),
            args: json!({ "expression": "__bench_network_burst__" }),
            explicit_security: None,
            explicit_init: None,
            cwd: None,
            want_data: true,
        };
        for _ in 0..5 {
            let r = session.execute(&burst_req).await;
            assert!(r.ok);
            std::hint::black_box(r);
        }
        let dt_net = t0.elapsed();

        // Verify network status tracking matched requests in O(1)
        let net_list = session
            .execute(&CommandRequest {
                v: PROTOCOL_VERSION,
                id: 3,
                cmd: "network".into(),
                args: json!({ "sub": "requests", "clear": true }),
                explicit_security: None,
                explicit_init: None,
                cwd: None,
                want_data: false,
            })
            .await;
        assert!(net_list.ok);
        assert!(net_list.text.contains("[200] Script"));

        // Trigger 1000 unhandled noisy CDP events with large nested params
        let t0 = Instant::now();
        let noisy_req = CommandRequest {
            v: PROTOCOL_VERSION,
            id: 4,
            cmd: "eval".into(),
            args: json!({ "expression": "__bench_noisy_events__" }),
            explicit_security: None,
            explicit_init: None,
            cwd: None,
            want_data: true,
        };
        for _ in 0..5 {
            let r = session.execute(&noisy_req).await;
            assert!(r.ok);
            std::hint::black_box(r);
        }
        let dt_noisy = t0.elapsed();
        (dt_snap, dt_snap_no_data, dt_net, dt_noisy, dt_conn)
    });

    println!(
        "BENCHMARK RESULTS:\n  \
        render_snapshot_full ({iters}x): {:?} ({:.3} ms/iter)\n  \
        render_snapshot_inter ({iters}x): {:?} ({:.3} ms/iter)\n  \
        render_snapshot_text_only_inter ({iters}x): {:?} ({:.3} ms/iter)\n  \
        diff_snapshots_small (200x, 400 lines): {:?} ({:.3} ms/iter)\n  \
        diff_snapshots_scattered (200x, 400 lines): {:?} ({:.3} ms/iter)\n  \
        annotate_png (10x, 1280x720, 64 boxes): {:?} ({:.3} ms/iter)\n  \
        annotate_rgba (10x, 1280x720, 64 boxes): {:?} ({:.3} ms/iter)\n  \
        origin_policy_check (100000x): {:?}\n  \
        capabilities_has (1000000x): {:?}\n  \
        fence_untrusted (20000x): {:?}\n  \
        cdp_client_send (2000x, 1KB): {:?} ({:.3} ms/iter)\n  \
        session_snapshot_agent (100x, 1000 refs): {:?} ({:.3} ms/iter)\n  \
        session_snapshot_no_data (100x, 1000 refs): {:?} ({:.3} ms/iter)\n  \
        session_network_burst (5x 500 req+resp): {:?} ({:.3} ms/iter)\n  \
        session_noisy_events (5x 1000 unhandled): {:?} ({:.3} ms/iter)\n  \
        session_connect (1x): {:?}",
        dt_full,
        dt_full.as_secs_f64() * 1000.0 / iters as f64,
        dt_inter,
        dt_inter.as_secs_f64() * 1000.0 / iters as f64,
        dt_inter_text_only,
        dt_inter_text_only.as_secs_f64() * 1000.0 / iters as f64,
        dt_diff,
        dt_diff.as_secs_f64() * 1000.0 / 200.0,
        dt_diff_scattered,
        dt_diff_scattered.as_secs_f64() * 1000.0 / 200.0,
        dt_annotate,
        dt_annotate.as_secs_f64() * 1000.0 / 10.0,
        dt_annotate_rgba,
        dt_annotate_rgba.as_secs_f64() * 1000.0 / 10.0,
        dt_origin,
        dt_caps,
        dt_fence,
        dt_cdp,
        dt_cdp.as_secs_f64() * 1000.0 / 2000.0,
        dt_session_snap,
        dt_session_snap.as_secs_f64() * 1000.0 / 100.0,
        dt_session_snap_text_only,
        dt_session_snap_text_only.as_secs_f64() * 1000.0 / 100.0,
        dt_session_network,
        dt_session_network.as_secs_f64() * 1000.0 / 5.0,
        dt_session_noisy,
        dt_session_noisy.as_secs_f64() * 1000.0 / 5.0,
        dt_session_connect,
    );
}

async fn write_ws_text<W: AsyncWriteExt + Unpin>(w: &mut W, text: &str) {
    let rb = text.as_bytes();
    let mut frame = Vec::with_capacity(10 + rb.len());
    frame.push(0x81);
    if rb.len() < 126 {
        frame.push(rb.len() as u8);
    } else if rb.len() <= 0xFFFF {
        frame.push(126);
        frame.extend_from_slice(&(rb.len() as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(rb.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(rb);
    let _ = w.write_all(&frame).await;
}

async fn start_agent_mock_cdp_server(snap_result_json: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let _ = stream.set_nodelay(true);
        let (r, mut w) = stream.into_split();
        let mut reader = BufReader::new(r);
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).await.unwrap();
            if n == 0 || line == "\r\n" {
                break;
            }
        }
        let resp = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: dummy\r\n\r\n";
        w.write_all(resp.as_bytes()).await.unwrap();

        loop {
            let mut hdr = [0u8; 2];
            if reader.read_exact(&mut hdr).await.is_err() {
                break;
            }
            let masked = (hdr[1] & 0x80) != 0;
            let mut len = (hdr[1] & 0x7F) as u64;
            if len == 126 {
                let mut ext = [0u8; 2];
                reader.read_exact(&mut ext).await.unwrap();
                len = u16::from_be_bytes(ext) as u64;
            } else if len == 127 {
                let mut ext = [0u8; 8];
                reader.read_exact(&mut ext).await.unwrap();
                len = u64::from_be_bytes(ext);
            }
            let mask = if masked {
                let mut m = [0u8; 4];
                reader.read_exact(&mut m).await.unwrap();
                Some(m)
            } else {
                None
            };
            let mut payload = vec![0u8; len as usize];
            reader.read_exact(&mut payload).await.unwrap();
            if let Some(m) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i & 3];
                }
            }
            let req: Value = serde_json::from_slice(&payload).unwrap();
            let id = req.get("id").and_then(Value::as_u64).unwrap();
            let method = req.get("method").and_then(Value::as_str).unwrap_or("");
            let reply = match method {
                "Target.createBrowserContext" => {
                    format!("{{\"id\":{id},\"result\":{{\"browserContextId\":\"ctx-1\"}}}}")
                }
                "Target.createTarget" => {
                    format!("{{\"id\":{id},\"result\":{{\"targetId\":\"t-1\"}}}}")
                }
                "Target.attachToTarget" => {
                    format!("{{\"id\":{id},\"result\":{{\"sessionId\":\"s-1\"}}}}")
                }
                "Pyro.run" => {
                    let s = payload.iter().copied().collect::<Vec<u8>>();
                    let text = String::from_utf8_lossy(&s);
                    if text.contains("__bench_network_burst__") {
                        for k in 0..500 {
                            let ev1 = format!(
                                "{{\"method\":\"Network.requestWillBeSent\",\"sessionId\":\"s-1\",\"params\":{{\"requestId\":\"req-{k}\",\"request\":{{\"method\":\"GET\",\"url\":\"https://example.com/asset/{k}.js\"}},\"type\":\"Script\"}}}}"
                            );
                            write_ws_text(&mut w, &ev1).await;
                        }
                        for k in 0..500 {
                            let ev2 = format!(
                                "{{\"method\":\"Network.responseReceived\",\"sessionId\":\"s-1\",\"params\":{{\"requestId\":\"req-{k}\",\"response\":{{\"status\":200}}}}}}"
                            );
                            write_ws_text(&mut w, &ev2).await;
                        }
                        format!("{{\"id\":{id},\"result\":{{\"reads\":{{\"v\":true}}}}}}")
                    } else if text.contains("__bench_noisy_events__") {
                        let ev = "{\"method\":\"Network.dataReceived\",\"sessionId\":\"s-1\",\"params\":{\"requestId\":\"req-1\",\"timestamp\":12345.67,\"dataLength\":4096,\"encodedDataLength\":1024,\"extra\":{\"headers\":{\"a\":\"1\",\"b\":\"2\",\"c\":\"3\",\"d\":\"4\"}}}}";
                        for _ in 0..1000 {
                            write_ws_text(&mut w, ev).await;
                        }
                        format!("{{\"id\":{id},\"result\":{{\"reads\":{{\"v\":true}}}}}}")
                    } else if text.contains("\"aria\"") {
                        format!("{{\"id\":{id},\"result\":{snap_result_json}}}")
                    } else {
                        format!("{{\"id\":{id},\"result\":{{\"reads\":{{\"meta\":{{\"url\":\"https://example.com\",\"title\":\"T\"}}}}}}}}")
                    }
                }
                _ => format!("{{\"id\":{id},\"result\":{{}}}}"),
            };
            write_ws_text(&mut w, &reply).await;
        }
    });
    format!("ws://{addr}/")
}
