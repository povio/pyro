use std::time::Instant;

use pyro_agent::annotate::{annotate_png, AnnotationBox};
use pyro_agent::cdp_client::CdpClient;
use pyro_agent::security::OriginPolicy;
use pyro_agent::snapshot::{diff_snapshots, render_snapshot, SnapshotOptions};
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

    // 2. diff_snapshots
    let mut lines_b: Vec<String> = snap_a.text.lines().take(400).map(String::from).collect();
    let prev = lines_b.join("\n");
    lines_b[10] = "- button \"Changed 10\" [ref=@e999]".into();
    lines_b[200] = "- button \"Changed 200\" [ref=@e998]".into();
    let curr = lines_b.join("\n");

    let t0 = Instant::now();
    for _ in 0..200 {
        let d = diff_snapshots(&prev, &curr);
        std::hint::black_box(d);
    }
    let dt_diff = t0.elapsed();

    // 3. annotate_png (1280x720, 64 boxes)
    let png_bytes = make_test_png(1280, 720);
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

    // 4. OriginPolicy::check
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

    println!(
        "BENCHMARK RESULTS:\n  render_snapshot_full ({iters}x): {:?} ({:.3} ms/iter)\n  render_snapshot_inter ({iters}x): {:?} ({:.3} ms/iter)\n  diff_snapshots (200x, 400 lines): {:?} ({:.3} ms/iter)\n  annotate_png (10x, 1280x720, 64 boxes): {:?} ({:.3} ms/iter)\n  origin_policy_check (100000x): {:?}\n  cdp_client_send (2000x, 1KB): {:?} ({:.3} ms/iter)",
        dt_full,
        dt_full.as_secs_f64() * 1000.0 / iters as f64,
        dt_inter,
        dt_inter.as_secs_f64() * 1000.0 / iters as f64,
        dt_diff,
        dt_diff.as_secs_f64() * 1000.0 / 200.0,
        dt_annotate,
        dt_annotate.as_secs_f64() * 1000.0 / 10.0,
        dt_origin,
        dt_cdp,
        dt_cdp.as_secs_f64() * 1000.0 / 2000.0,
    );
}
