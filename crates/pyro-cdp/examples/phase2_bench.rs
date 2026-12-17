//! Targeted Phase 2 microbenchmark for pyro-cdp improvements #1-#5:
//! 1. Repeated locator resolution on unchanged DOM (text, role, css) via Pyro.run / Pyro.query
//! 2. ARIA / AI / agent snapshots on a large DOM (2,000 rows)
//! 3. Local subresource loads (`file:` and `data:` URLs) via blitz_geometry / layout
//! 4. Page lifecycle / navigation event serialization
//! 5. Session lookup / event fan-out with multiple attached sessions
//!
//! Run: `CARGO_TARGET_DIR=/Users/xban1x/pyro/target cargo run --release -p pyro-cdp --example phase2_bench`

use std::time::{Duration, Instant};

use pyro_cdp::engine::{BrowserProfile, EngineHost};
use pyro_cdp::outbox::{Outbound, OutboundRx, Outbox, DEFAULT_OUTBOUND_BUDGET};
use pyro_cdp::target::Browser;
use serde_json::{json, Value};

fn stats(name: &str, mut samples: Vec<Duration>) {
    samples.sort();
    let us = |d: Duration| d.as_secs_f64() * 1e6;
    let median = samples[samples.len() / 2];
    let p95 = samples[(samples.len() * 95 / 100).min(samples.len() - 1)];
    println!("{name:<48} n={:<4} median={:>9.1}us p95={:>9.1}us", samples.len(), us(median), us(p95));
}

fn decode(bytes: &[u8]) -> Value {
    let header = match bytes[1] {
        126 => 4,
        127 => 10,
        _ => 2,
    };
    serde_json::from_slice(&bytes[header..]).expect("JSON frame")
}

struct H {
    b: Browser<EngineHost>,
    out: Outbox,
    rx: OutboundRx,
    id: u64,
}

impl H {
    fn with_profile(profile: &BrowserProfile) -> Self {
        let (out, rx) = Outbox::channel(DEFAULT_OUTBOUND_BUDGET);
        let thread = EngineHost::prepare_thread_with(profile, true).expect("prepare thread");
        let host = EngineHost::with_thread(thread, out.clone(), EngineHost::body_budget()).expect("engine");
        Self { b: Browser::new(host), out, rx, id: 0 }
    }

    fn call(&mut self, session: Option<&str>, method: &str, params: Value) -> Value {
        self.id += 1;
        let mut m = json!({"id": self.id, "method": method, "params": params});
        if let Some(s) = session {
            m["sessionId"] = json!(s);
        }
        let mut sink = self.out.clone();
        self.b.handle_text(&m.to_string(), &mut sink);
        loop {
            self.b.host_mut().flush();
            while let Some(Outbound::Frame(f)) = self.rx.try_recv() {
                let v = decode(f.as_ref());
                if v["id"] == self.id {
                    assert!(v.get("error").is_none(), "{method} failed: {v}");
                    return v;
                }
            }
            self.b.host_mut().run_until_work(Some(Instant::now() + Duration::from_millis(5)), || false);
        }
    }

    fn call_text(&mut self, session: &str, method: &str, params: &str) {
        self.id += 1;
        let m = format!(r#"{{"id":{},"method":"{method}","params":{params},"sessionId":"{session}"}}"#, self.id);
        let (ok, failed) = (format!(r#"{{"id":{},"result":"#, self.id), format!(r#"{{"id":{},"#, self.id));
        let mut sink = self.out.clone();
        self.b.handle_text(&m, &mut sink);
        loop {
            self.b.host_mut().flush();
            while let Some(Outbound::Frame(f)) = self.rx.try_recv() {
                let bytes = f.as_ref();
                let text = &bytes[match bytes[1] {
                    126 => 4,
                    127 => 10,
                    _ => 2,
                }..];
                if text.starts_with(ok.as_bytes()) {
                    return;
                }
                assert!(!text.starts_with(failed.as_bytes()), "{method} failed: {}", String::from_utf8_lossy(text));
            }
            self.b.host_mut().run_until_work(Some(Instant::now() + Duration::from_millis(5)), || false);
        }
    }

    fn new_page(&mut self) -> (String, String) {
        let ctx = self.call(None, "Target.createBrowserContext", json!({}))["result"]["browserContextId"].clone();
        self.id += 1;
        let id = self.id;
        let mut sink = self.out.clone();
        self.b.handle_text(
            &json!({"id":id,"method":"Target.createTarget","params":{"url":"about:blank","browserContextId":ctx}})
                .to_string(),
            &mut sink,
        );
        self.b.host_mut().flush();
        let mut session = String::new();
        let mut target_id = String::new();
        while let Some(Outbound::Frame(f)) = self.rx.try_recv() {
            let v = decode(f.as_ref());
            if let Some(s) = v["params"]["sessionId"].as_str() {
                session = s.to_owned();
            }
            if v["id"] == id {
                if let Some(t) = v["result"]["targetId"].as_str() {
                    target_id = t.to_owned();
                }
            }
        }
        assert!(!session.is_empty(), "attached session");
        (session, target_id)
    }
}

fn build_large_html(rows: usize) -> String {
    let mut s = String::with_capacity(rows * 160 + 256);
    s.push_str("<!doctype html><html><head><title>Bench</title></head><body><main><ul id='list'>");
    for i in 0..rows {
        s.push_str(&format!(
            "<li class='row' data-testid='row-{i}'><a href='/item/{i}'>Item {i}</a> <button>Action {i}</button> <span class='meta'>Status {i}</span></li>"
        ));
    }
    s.push_str("</ul></main></body></html>");
    s
}

fn main() {
    let mut h = H::with_profile(&BrowserProfile::default());
    h.call(None, "Target.setAutoAttach", json!({"autoAttach":true,"waitForDebuggerOnStart":true,"flatten":true}));
    let (session, target_id) = h.new_page();
    h.call(Some(&session), "Page.enable", json!({}));
    h.call(Some(&session), "Page.setLifecycleEventsEnabled", json!({"enabled": true}));
    h.call(Some(&session), "Runtime.enable", json!({}));

    let frame_id = h.call(Some(&session), "Page.getFrameTree", json!({}))["result"]["frameTree"]["frame"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Load a 1,000-row DOM (~4,000 elements) for locator + ARIA benchmarks.
    let html = build_large_html(1000);
    h.call(Some(&session), "Page.setDocumentContent", json!({"frameId": frame_id, "html": html}));

    // #1: Repeated locator resolution on unchanged DOM (text, role, css)
    let text_params = json!({"locator": {"text": "Status 999"}, "read": "text"}).to_string();
    let role_params = json!({"locator": {"role": "button", "name": "Action 999"}, "read": "text"}).to_string();
    let css_params = json!({"locator": {"css": "li.row > span.meta", "nth": 999}, "read": "text"}).to_string();
    let batch10_params = json!({
        "steps": (0..10).map(|_| json!({"read": {"read": "text", "locator": {"text": "Status 999"}}})).collect::<Vec<_>>()
    })
    .to_string();

    // Warm up once
    h.call_text(&session, "Pyro.query", &text_params);
    h.call_text(&session, "Pyro.query", &role_params);
    h.call_text(&session, "Pyro.query", &css_params);

    for (label, params, iters) in [
        ("1a. locate text (1k rows, unchanged DOM)", text_params.as_str(), 100),
        ("1b. locate role+name (1k rows, unchanged DOM)", role_params.as_str(), 100),
        ("1c. locate css+nth (1k rows, unchanged DOM)", css_params.as_str(), 100),
    ] {
        let mut samples = Vec::with_capacity(iters);
        for _ in 0..iters {
            let t = Instant::now();
            h.call_text(&session, "Pyro.query", params);
            samples.push(t.elapsed());
        }
        stats(label, samples);
    }

    let mut batch_samples = Vec::with_capacity(50);
    for _ in 0..50 {
        let t = Instant::now();
        h.call_text(&session, "Pyro.run", &batch10_params);
        batch_samples.push(t.elapsed());
    }
    stats("1d. Pyro.run 10x same text locator", batch_samples);

    // #2: ARIA snapshots (default, AI, agent) on 1,000-row DOM
    let aria_default = json!({"locator": {"css": "body"}, "read": "aria"}).to_string();
    let aria_ai = json!({"locator": {"css": "body"}, "read": "aria", "mode": "ai"}).to_string();
    let aria_agent = json!({"locator": {"css": "body"}, "read": "aria", "mode": "agent", "agent": {"interactive": true}}).to_string();

    // Warm up
    h.call_text(&session, "Pyro.query", &aria_default);
    h.call_text(&session, "Pyro.query", &aria_ai);
    h.call_text(&session, "Pyro.query", &aria_agent);

    for (label, params, iters) in [
        ("2a. aria default (1k rows, unchanged DOM)", aria_default.as_str(), 30),
        ("2b. aria mode=ai (1k rows, unchanged DOM)", aria_ai.as_str(), 30),
        ("2c. aria mode=agent (1k rows, unchanged DOM)", aria_agent.as_str(), 30),
    ] {
        let mut samples = Vec::with_capacity(iters);
        for _ in 0..iters {
            let t = Instant::now();
            h.call_text(&session, "Pyro.query", params);
            samples.push(t.elapsed());
        }
        stats(label, samples);
    }

    // Also measure ARIA cold (DOM mutated before each snapshot) to see RawValue serialization speedup
    let mut aria_ai_cold = Vec::with_capacity(15);
    for i in 0..15 {
        h.call(
            Some(&session),
            "Runtime.evaluate",
            json!({"expression": format!("document.body.dataset.tick = '{i}'"), "returnByValue": true}),
        );
        let t = Instant::now();
        h.call_text(&session, "Pyro.query", &aria_ai);
        aria_ai_cold.push(t.elapsed());
    }
    stats("2d. aria mode=ai (1k rows, mutated DOM)", aria_ai_cold);

    // #3: Local subresource loads (file: images + data: images in layout)
    let tmp_dir = std::env::temp_dir().join(format!("pyro-cdp-bench-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp_dir);
    // Minimal valid 1x1 PNG (67 bytes)
    let png_bytes: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
        0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
        0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
        0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let mut img_tags = String::new();
    for i in 0..32 {
        let p = tmp_dir.join(format!("img_{i}.png"));
        std::fs::write(&p, png_bytes).expect("write png");
        img_tags.push_str(&format!("<img src='file://{}' width='10' height='10'>", p.display()));
    }
    let img_html = format!("<!doctype html><html><body>{img_tags}</body></html>");

    let mut local_res_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let t = Instant::now();
        h.call(Some(&session), "Page.navigate", json!({"url": "about:blank"}));
        let fid = h.call(Some(&session), "Page.getFrameTree", json!({}))["result"]["frameTree"]["frame"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        h.call(Some(&session), "Page.setDocumentContent", json!({"frameId": fid, "html": img_html}));
        // Trigger layout so LocalFiles::load runs for all 32 file:// images
        h.call(
            Some(&session),
            "Runtime.evaluate",
            json!({"expression": "document.body.getBoundingClientRect().height", "returnByValue": true}),
        );
        local_res_samples.push(t.elapsed());
    }
    stats("3. 32x file:// imgs nav+layout", local_res_samples);
    let _ = std::fs::remove_dir_all(&tmp_dir);

    // #4 & #5: Event serialization + multi-session fan-out (attach 4 sessions to same target)
    let mut extra_sessions = Vec::new();
    for _ in 0..3 {
        let s = h.call(None, "Target.attachToTarget", json!({"targetId": target_id, "flatten": true}))["result"]
            ["sessionId"]
            .as_str()
            .unwrap()
            .to_owned();
        h.call(Some(&s), "Page.enable", json!({}));
        h.call(Some(&s), "Page.setLifecycleEventsEnabled", json!({"enabled": true}));
        h.call(Some(&s), "Runtime.enable", json!({}));
        extra_sessions.push(s);
    }

    let mut nav_samples = Vec::with_capacity(60);
    for _ in 0..60 {
        let t = Instant::now();
        h.call(Some(&session), "Page.navigate", json!({"url": "about:blank"}));
        nav_samples.push(t.elapsed());
    }
    stats("4+5. Page.navigate (4 sessions, lifecycle+rt)", nav_samples);

    let mut push_state_samples = Vec::with_capacity(200);
    for i in 0..200 {
        let t = Instant::now();
        h.call(
            Some(&session),
            "Runtime.evaluate",
            json!({"expression": format!("history.pushState(null, '', '#s{i}')"), "returnByValue": true}),
        );
        push_state_samples.push(t.elapsed());
    }
    stats("4+5. pushState event fanout (4 sessions)", push_state_samples);
}
