//! In-process CDP microbenchmark on the real JSC engine (no sockets).
//! Measures costs that decide which optimizations are worth doing; it is not
//! a browser benchmark. Run: `cargo run --release -p pyro-cdp --example cdp_microbench`.

use std::time::{Duration, Instant};

use pyro_cdp::engine::EngineHost;
use pyro_cdp::outbox::{Outbound, OutboundRx, Outbox, DEFAULT_OUTBOUND_BUDGET};
use pyro_cdp::target::Browser;
use serde_json::{json, Value};

fn stats(name: &str, mut samples: Vec<Duration>) {
    samples.sort();
    let us = |d: Duration| d.as_secs_f64() * 1e6;
    let median = samples[samples.len() / 2];
    let p95 = samples[(samples.len() * 95 / 100).min(samples.len() - 1)];
    println!("{name:<44} n={:<5} median={:>9.1}us p95={:>9.1}us", samples.len(), us(median), us(p95));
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

    /// `call` with params as JSON text, reading only the reply's envelope:
    /// the client's own JSON work stays out of the measurement.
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
}

fn main() {
    let t = Instant::now();
    let (out, rx) = Outbox::channel(DEFAULT_OUTBOUND_BUDGET);
    let host = EngineHost::new(out.clone()).expect("engine");
    let engine_new = t.elapsed();
    let mut h = H { b: Browser::new(host), out, rx, id: 0 };
    println!("EngineHost::new (JSC VM + browser thread state): {:.1}us", engine_new.as_secs_f64() * 1e6);
    h.call(None, "Target.setAutoAttach", json!({"autoAttach":true,"waitForDebuggerOnStart":true,"flatten":true}));

    // Page creation + Playwright-style init, per page (context + target + init commands).
    let mut page_setup = Vec::new();
    let mut session = String::new();
    for _ in 0..50 {
        let t = Instant::now();
        let ctx = h.call(None, "Target.createBrowserContext", json!({}))["result"]["browserContextId"].clone();
        h.id += 1;
        let id = h.id;
        let mut sink = h.out.clone();
        h.b.handle_text(
            &json!({"id":id,"method":"Target.createTarget","params":{"url":"about:blank","browserContextId":ctx}})
                .to_string(),
            &mut sink,
        );
        h.b.host_mut().flush();
        while let Some(Outbound::Frame(f)) = h.rx.try_recv() {
            let v = decode(f.as_ref());
            if let Some(s) = v["params"]["sessionId"].as_str() {
                session = s.to_owned();
            }
        }
        for m in ["Page.enable", "Runtime.enable", "Page.getFrameTree"] {
            h.call(Some(&session), m, json!({}));
        }
        assert!(!session.is_empty(), "attached session");
        page_setup.push(t.elapsed());
    }
    stats("context+target+Page/Runtime.enable", page_setup);

    let mut eval = Vec::new();
    for _ in 0..500 {
        let t = Instant::now();
        h.call(Some(&session), "Runtime.evaluate", json!({"expression":"1+1","returnByValue":true}));
        if let Some(secs) = std::env::var("PYRO_SPIN_NOOP_SECS").ok().and_then(|v| v.parse::<u64>().ok()) {
            // Pure message cost: releaseObject of an unknown id runs no JavaScript.
            let end = Instant::now() + Duration::from_secs(secs);
            let mut n = 0u64;
            while Instant::now() < end {
                h.call(Some(&session), "Runtime.releaseObject", json!({"objectId": "1.999999999"}));
                n += 1;
            }
            eprintln!("spin: {n} no-op messages in {secs}s = {:.1}us each", secs as f64 * 1e6 / n as f64);
            std::process::exit(0);
        }
        if let Some(secs) = std::env::var("PYRO_SPIN_HANDLE_SECS").ok().and_then(|v| v.parse::<u64>().ok()) {
            let end = Instant::now() + Duration::from_secs(secs);
            let mut n = 0u64;
            while Instant::now() < end {
                let r = h.call(Some(&session), "Runtime.evaluate", json!({"expression":"({a:1})"}));
                let id = r["result"]["result"]["objectId"].as_str().unwrap().to_owned();
                h.call(Some(&session), "Runtime.releaseObject", json!({"objectId": id}));
                n += 1;
            }
            eprintln!("spin: {n} handle pairs in {secs}s = {:.1}us each", secs as f64 * 1e6 / n as f64);
            std::process::exit(0);
        }
        if let Some(secs) = std::env::var("PYRO_SPIN_SECS").ok().and_then(|v| v.parse::<u64>().ok()) {
            let end = Instant::now() + Duration::from_secs(secs);
            let mut n = 0u64;
            while Instant::now() < end {
                h.call(Some(&session), "Runtime.evaluate", json!({"expression":"1+1","returnByValue":true}));
                n += 1;
            }
            eprintln!("spin: {n} evaluates in {secs}s = {:.1}us each", secs as f64 * 1e6 / n as f64);
            std::process::exit(0);
        }
        eval.push(t.elapsed());
    }
    stats("Runtime.evaluate 1+1 (by value)", eval);

    // Playwright re-sends large utility functions on every callFunctionOn;
    // pyro-js call_function re-evaluates the source each time.
    let body: String = (0..2000).map(|i| format!("const v{i} = {i};\n")).collect();
    let big = format!("function(a) {{ {body} return a + 1; }}");
    let ctx_id = h.call(Some(&session), "Runtime.evaluate", json!({"expression":"1"}));
    let _ = ctx_id;
    let realm = h.call(Some(&session), "Runtime.evaluate", json!({"expression":"globalThis"}))["result"]["result"]
        ["objectId"]
        .as_str()
        .unwrap()
        .to_owned();
    if let Some(secs) = std::env::var("PYRO_SPIN_BIG_SECS").ok().and_then(|v| v.parse::<u64>().ok()) {
        let big = format!("function(x) {{ const t = [{}]; return x + t.length; }}", "\"abcdefgh\",".repeat(3400));
        let end = Instant::now() + Duration::from_secs(secs);
        let mut n = 0u64;
        while Instant::now() < end {
            h.call(Some(&session), "Runtime.callFunctionOn", json!({"functionDeclaration": big, "objectId": realm, "arguments":[{"value":1}], "returnByValue": true}));
            n += 1;
        }
        eprintln!("spin: {n} big callFunctionOn ({} bytes) in {secs}s = {:.1}us each", big.len(), secs as f64 * 1e6 / n as f64);
        std::process::exit(0);
    }
    for (label, source) in
        [("callFunctionOn small fn", "function(a){return a+1}".to_owned()), ("callFunctionOn ~38KB fn", big)]
    {
        let mut samples = Vec::new();
        for _ in 0..300 {
            let t = Instant::now();
            let r = h.call(
                Some(&session),
                "Runtime.callFunctionOn",
                json!({"functionDeclaration": source, "objectId": realm, "arguments":[{"value":1}], "returnByValue": true}),
            );
            assert_eq!(r["result"]["result"]["value"], 2);
            samples.push(t.elapsed());
        }
        stats(label, samples);
    }

    // Doubles in JSON text the engine parses (serde_json `float_roundtrip`,
    // see the workspace manifest): an `Pyro.run` eval argument going in, and
    // the value an eval reads coming out.
    let doubles = h.call(
        Some(&session),
        "Runtime.evaluate",
        json!({"expression":"globalThis.doubles = Array.from({length: 1000}, Math.random)","returnByValue":true}),
    )["result"]["result"]["value"]
        .clone();
    for (label, step) in [
        (
            "Pyro.run eval arg, 1,000 doubles in",
            json!({"eval":{"expression":"(xs) => xs.length","call":true,"arg":doubles}}),
        ),
        ("Pyro.run eval read, 1,000 doubles out", json!({"eval":{"expression":"doubles"}})),
    ] {
        let params = json!({ "steps": [step] }).to_string();
        let mut samples = Vec::new();
        for _ in 0..300 {
            let t = Instant::now();
            h.call_text(&session, "Pyro.run", &params);
            samples.push(t.elapsed());
        }
        stats(label, samples);
    }

    let mut handles = Vec::new();
    for _ in 0..500 {
        let t = Instant::now();
        let r = h.call(Some(&session), "Runtime.evaluate", json!({"expression":"({a:1})"}));
        let id = r["result"]["result"]["objectId"].as_str().unwrap().to_owned();
        h.call(Some(&session), "Runtime.releaseObject", json!({"objectId": id}));
        handles.push(t.elapsed());
    }
    stats("evaluate handle + releaseObject", handles);

    // 1. Runtime.evaluate with awaitPromise: true on Promise.resolve(42)
    let mut await_p = Vec::new();
    for _ in 0..300 {
        let t = Instant::now();
        let r = h.call(
            Some(&session),
            "Runtime.evaluate",
            json!({"expression":"Promise.resolve(42)","awaitPromise":true,"returnByValue":true}),
        );
        assert_eq!(r["result"]["result"]["value"], 42);
        await_p.push(t.elapsed());
    }
    stats("Runtime.evaluate awaitPromise (resolved)", await_p);

    // 2. Runtime.getProperties (ownProperties: true) on a 20-property object
    let obj20 = h.call(
        Some(&session),
        "Runtime.evaluate",
        json!({"expression":"({p0:0,p1:1,p2:2,p3:3,p4:4,p5:5,p6:6,p7:7,p8:8,p9:9,p10:10,p11:11,p12:12,p13:13,p14:14,p15:15,p16:16,p17:17,p18:18,p19:19})"}),
    )["result"]["result"]["objectId"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut get_props = Vec::new();
    for _ in 0..300 {
        let t = Instant::now();
        let r = h.call(Some(&session), "Runtime.getProperties", json!({"objectId": obj20, "ownProperties": true}));
        assert!(r["result"]["result"].as_array().is_some_and(|a| a.len() >= 20));
        get_props.push(t.elapsed());
    }
    stats("Runtime.getProperties (20 own props)", get_props);
    h.call(Some(&session), "Runtime.releaseObject", json!({"objectId": obj20}));

    // 3. Runtime.releaseObjectGroup after creating 10 handles
    let mut rel_group = Vec::new();
    for _ in 0..200 {
        for _ in 0..10 {
            h.call(Some(&session), "Runtime.evaluate", json!({"expression":"({x:1})","objectGroup":"bench"}));
        }
        let t = Instant::now();
        h.call(Some(&session), "Runtime.releaseObjectGroup", json!({"objectGroup": "bench"}));
        rel_group.push(t.elapsed());
    }
    stats("Runtime.releaseObjectGroup (10 handles)", rel_group);

    // 4. DOM.describeNode (depth: 2) and DOM.resolveNode on backendNodeId
    h.call(Some(&session), "DOM.enable", json!({}));
    let body_obj = h.call(Some(&session), "Runtime.evaluate", json!({"expression":"document.body"}))["result"]["result"]
        ["objectId"]
        .as_str()
        .unwrap()
        .to_owned();
    let desc0 = h.call(Some(&session), "DOM.describeNode", json!({"objectId": body_obj, "depth": 0}));
    let backend_id = desc0["result"]["node"]["backendNodeId"].as_i64().unwrap();
    let mut dom_desc = Vec::new();
    let mut dom_res = Vec::new();
    for _ in 0..300 {
        let t = Instant::now();
        let d = h.call(Some(&session), "DOM.describeNode", json!({"backendNodeId": backend_id, "depth": 2}));
        assert!(d["result"]["node"]["backendNodeId"].as_i64() == Some(backend_id));
        dom_desc.push(t.elapsed());

        let t2 = Instant::now();
        let res = h.call(Some(&session), "DOM.resolveNode", json!({"backendNodeId": backend_id, "objectGroup": "dom"}));
        assert!(res["result"]["object"]["objectId"].as_str().is_some());
        dom_res.push(t2.elapsed());
    }
    h.call(Some(&session), "Runtime.releaseObjectGroup", json!({"objectGroup": "dom"}));
    h.call(Some(&session), "Runtime.releaseObject", json!({"objectId": body_obj}));
    stats("DOM.describeNode (depth: 2)", dom_desc);
    stats("DOM.resolveNode (backendNodeId)", dom_res);

    let mut nav = Vec::new();
    for _ in 0..100 {
        let t = Instant::now();
        h.call(Some(&session), "Page.navigate", json!({"url":"about:blank"}));
        nav.push(t.elapsed());
    }
    stats("Page.navigate about:blank (realm rebuild)", nav);
}
