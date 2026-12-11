//! The real per-connection browser threads (JavaScriptCore) behind the server:
//! disconnect interrupts running JavaScript and the connection slot is held
//! until the browser thread has finished.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use pyro_cdp::serve::ThreadPerConnection;
use pyro_cdp::server::{Server, ServerConfig};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn masked(payload: &[u8]) -> Vec<u8> {
    let mask = [9, 8, 7, 6];
    let mut f = vec![0x81];
    if payload.len() < 126 {
        f.push(0x80 | payload.len() as u8);
    } else {
        f.push(0x80 | 126);
        f.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    f.extend_from_slice(&mask);
    f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    f
}

async fn read_text(s: &mut TcpStream) -> Option<Value> {
    let mut h = [0u8; 2];
    s.read_exact(&mut h).await.ok()?;
    let len = match h[1] & 0x7f {
        126 => {
            let mut b = [0u8; 2];
            s.read_exact(&mut b).await.ok()?;
            u16::from_be_bytes(b) as usize
        }
        127 => {
            let mut b = [0u8; 8];
            s.read_exact(&mut b).await.ok()?;
            u64::from_be_bytes(b) as usize
        }
        n => n as usize,
    };
    let mut p = vec![0u8; len];
    s.read_exact(&mut p).await.ok()?;
    if h[0] & 0x0f != 1 {
        return Some(json!({"opcode": h[0] & 0x0f}));
    }
    serde_json::from_slice(&p).ok()
}

async fn connect(addr: SocketAddr) -> TcpStream {
    let mut s = TcpStream::connect(addr).await.unwrap();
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
    s
}

async fn call(s: &mut TcpStream, message: Value) -> Value {
    let id = message["id"].clone();
    s.write_all(&masked(message.to_string().as_bytes())).await.unwrap();
    loop {
        let m = tokio::time::timeout(Duration::from_secs(10), read_text(s)).await.expect("reply").expect("frame");
        if m["id"] == id {
            return m;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disconnect_interrupts_running_javascript_and_frees_the_slot() {
    let config = ServerConfig { max_connections: 1, ..ServerConfig::default() };
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), config, ThreadPerConnection::default()).await.unwrap();
    let addr = server.local_addr().unwrap();
    tokio::spawn(server.run());

    let mut s = connect(addr).await;
    let target = call(&mut s, json!({"id":1,"method":"Target.createTarget","params":{"url":"about:blank"}})).await;
    let target = target["result"]["targetId"].clone();
    let session =
        call(&mut s, json!({"id":2,"method":"Target.attachToTarget","params":{"targetId":target,"flatten":true}}))
            .await;
    let session = session["result"]["sessionId"].clone();
    s.write_all(&masked(
        json!({"id":3,"method":"Runtime.evaluate","params":{"expression":"while (true) {}"},"sessionId":session})
            .to_string()
            .as_bytes(),
    ))
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(s); // client disappears while the script spins

    // With one slot, a second connection is only served once the first
    // browser thread has stopped the script and torn down.
    let started = Instant::now();
    let mut second = tokio::time::timeout(Duration::from_secs(10), async {
        let mut s = connect(addr).await;
        let v = call(&mut s, json!({"id":1,"method":"Browser.getVersion"})).await;
        assert!(v["result"]["product"].is_string());
        s
    })
    .await
    .expect("runaway script was interrupted and the slot released");
    assert!(started.elapsed() < Duration::from_secs(10));
    let _ = second.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pipelined_commands_are_all_answered_in_order() {
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), ServerConfig::default(), ThreadPerConnection::default())
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    tokio::spawn(server.run());
    let mut s = connect(addr).await;
    let target = call(&mut s, json!({"id":1,"method":"Target.createTarget","params":{"url":"about:blank"}})).await;
    let target = target["result"]["targetId"].clone();
    let session =
        call(&mut s, json!({"id":2,"method":"Target.attachToTarget","params":{"targetId":target,"flatten":true}}))
            .await;
    let session = session["result"]["sessionId"].clone();
    // Far more than the in-flight window, written without waiting, with a
    // slow command first so the browser thread is busy while they queue.
    let mut burst = masked(
        json!({"id":100,"method":"Runtime.evaluate","params":{"expression":"const t = Date.now(); while (Date.now() - t < 200) {} 0"},"sessionId":session})
            .to_string()
            .as_bytes(),
    );
    for id in 101..400 {
        burst.extend(masked(
            json!({"id":id,"method":"Runtime.evaluate","params":{"expression":format!("{id}"),"returnByValue":true},"sessionId":session})
                .to_string()
                .as_bytes(),
        ));
    }
    s.write_all(&burst).await.unwrap();
    let mut ids = Vec::new();
    while ids.len() < 300 {
        let m = tokio::time::timeout(Duration::from_secs(10), read_text(&mut s))
            .await
            .expect("no reply lost")
            .expect("frame");
        if let Some(id) = m["id"].as_u64() {
            if id >= 101 {
                assert_eq!(m["result"]["result"]["value"], id, "{m}");
            }
            ids.push(id);
        }
    }
    assert_eq!(ids, (100..400).collect::<Vec<_>>());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn commands_are_answered_while_page_tasks_and_timers_never_go_idle() {
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), ServerConfig::default(), ThreadPerConnection::default())
        .await
        .unwrap();
    let addr = server.local_addr().unwrap();
    tokio::spawn(server.run());
    let mut s = connect(addr).await;
    let target = call(&mut s, json!({"id":1,"method":"Target.createTarget","params":{"url":"about:blank"}})).await;
    let target = target["result"]["targetId"].clone();
    let session =
        call(&mut s, json!({"id":2,"method":"Target.attachToTarget","params":{"targetId":target,"flatten":true}}))
            .await;
    let session = session["result"]["sessionId"].clone();
    // Page work that is always ready: a self-reposting message task and a
    // zero-delay timer loop. Commands arrive between them and must still run
    // (readiness order bounds the page work that runs ahead of a command).
    let busy = "globalThis.n = 0; globalThis.ticks = 0;
                addEventListener('message', () => { n++; postMessage(0, '*'); });
                postMessage(0, '*');
                (function tick() { ticks++; setTimeout(tick, 0); })();
                0";
    call(&mut s, json!({"id":3,"method":"Runtime.evaluate","params":{"expression":busy},"sessionId":session})).await;
    let progress = "[n, ticks]";
    let mut last = (0, 0);
    for id in 4..24 {
        let v = call(
            &mut s,
            json!({"id":id,"method":"Runtime.evaluate","params":{"expression":progress,"returnByValue":true},"sessionId":session}),
        )
        .await;
        let value = &v["result"]["result"]["value"];
        let now = (value[0].as_u64().expect("n"), value[1].as_u64().expect("ticks"));
        assert!(now.0 >= last.0 && now.1 >= last.1, "{v}");
        last = now;
    }
    // Both kinds of page work kept running between the commands.
    assert!(last.0 > 0 && last.1 > 0, "{last:?}");
    let mut burst = Vec::new();
    for id in 100..200 {
        burst.extend(masked(
            json!({"id":id,"method":"Runtime.evaluate","params":{"expression":format!("{id}"),"returnByValue":true},"sessionId":session})
                .to_string()
                .as_bytes(),
        ));
    }
    s.write_all(&burst).await.unwrap();
    let mut ids = Vec::new();
    while ids.len() < 100 {
        let m = tokio::time::timeout(Duration::from_secs(10), read_text(&mut s))
            .await
            .expect("no reply lost")
            .expect("frame");
        if let Some(id) = m["id"].as_u64() {
            assert_eq!(m["result"]["result"]["value"], id, "{m}");
            ids.push(id);
        }
    }
    assert_eq!(ids, (100..200).collect::<Vec<_>>());
}

/// A client frame (masked) with any opcode; payloads up to 64 KiB.
fn masked_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = masked(payload);
    f[0] = 0x80 | opcode;
    f
}

/// Next server frame as (opcode, payload).
async fn read_frame(s: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    let mut h = [0u8; 2];
    s.read_exact(&mut h).await.ok()?;
    let len = match h[1] & 0x7f {
        126 => {
            let mut b = [0u8; 2];
            s.read_exact(&mut b).await.ok()?;
            u16::from_be_bytes(b) as usize
        }
        127 => {
            let mut b = [0u8; 8];
            s.read_exact(&mut b).await.ok()?;
            u64::from_be_bytes(b) as usize
        }
        n => n as usize,
    };
    let mut p = vec![0u8; len];
    s.read_exact(&mut p).await.ok()?;
    Some((h[0] & 0x0f, p))
}

/// Reads frames until a close frame; returns its status code.
async fn close_code(s: &mut TcpStream) -> u16 {
    loop {
        let (op, p) = tokio::time::timeout(Duration::from_secs(20), read_frame(s))
            .await
            .expect("close frame in time")
            .expect("close frame before EOF");
        if op == 8 {
            return u16::from_be_bytes([p[0], p[1]]);
        }
    }
}

async fn page_session(s: &mut TcpStream) -> Value {
    let target = call(s, json!({"id":1,"method":"Target.createTarget","params":{"url":"about:blank"}})).await;
    let target = target["result"]["targetId"].clone();
    let session =
        call(s, json!({"id":2,"method":"Target.attachToTarget","params":{"targetId":target,"flatten":true}})).await;
    session["result"]["sessionId"].clone()
}

async fn serve(config: ServerConfig) -> SocketAddr {
    let server = Server::bind("127.0.0.1:0".parse().unwrap(), config, ThreadPerConnection::default()).await.unwrap();
    let addr = server.local_addr().unwrap();
    tokio::spawn(server.run());
    addr
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_frame_during_a_script_stops_it_and_frees_the_slot() {
    let addr = serve(ServerConfig { max_connections: 1, ..ServerConfig::default() }).await;
    let mut s = connect(addr).await;
    let session = page_session(&mut s).await;
    s.write_all(&masked(
        json!({"id":3,"method":"Runtime.evaluate","params":{"expression":"while (true) {}"},"sessionId":session})
            .to_string()
            .as_bytes(),
    ))
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    // A close handshake (not just EOF) while the script spins.
    s.write_all(&masked_frame(8, &1000u16.to_be_bytes())).await.unwrap();
    assert_eq!(close_code(&mut s).await, 1000);
    let mut second = tokio::time::timeout(Duration::from_secs(10), async {
        let mut s = connect(addr).await;
        let v = call(&mut s, json!({"id":1,"method":"Browser.getVersion"})).await;
        assert!(v["result"]["product"].is_string());
        s
    })
    .await
    .expect("script stopped and slot released");
    let _ = second.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_message_closes_with_1009() {
    let mut config = ServerConfig::default();
    config.ws.max_message_size = 1024;
    let addr = serve(config).await;
    let mut s = connect(addr).await;
    let v = call(&mut s, json!({"id":1,"method":"Browser.getVersion"})).await;
    assert!(v["result"]["product"].is_string());
    let big = json!({"id":2,"method":"Runtime.evaluate","params":{"expression":"x".repeat(2000)}}).to_string();
    s.write_all(&masked(big.as_bytes())).await.unwrap();
    assert_eq!(close_code(&mut s).await, 1009);
    let mut rest = Vec::new();
    let eof = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut rest)).await;
    assert!(eof.is_ok(), "socket closed after the close frame");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_stops_reading_is_closed_with_1008_at_the_budget() {
    let addr = serve(ServerConfig::default()).await;
    let mut s = connect(addr).await;
    let session = page_session(&mut s).await;
    // ~96 MiB of by-value replies (budget: 64 MiB) while the client reads nothing.
    let mut burst = Vec::new();
    for id in 10..34 {
        burst.extend(masked(
            json!({"id":id,"method":"Runtime.evaluate","params":{"expression":"'x'.repeat(4 << 20)","returnByValue":true},"sessionId":session})
                .to_string()
                .as_bytes(),
        ));
    }
    s.write_all(&burst).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(close_code(&mut s).await, 1008);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pings_are_answered_in_order_while_the_page_is_busy() {
    let addr = serve(ServerConfig::default()).await;
    let mut s = connect(addr).await;
    let session = page_session(&mut s).await;
    let busy = "(function tick() { const t = Date.now(); while (Date.now() - t < 2) {} setTimeout(tick, 0); })(); 0";
    call(&mut s, json!({"id":3,"method":"Runtime.evaluate","params":{"expression":busy},"sessionId":session})).await;
    let mut burst = Vec::new();
    for i in 0..20u8 {
        burst.extend(masked_frame(9, &[i; 4]));
        burst.extend(masked(
            json!({"id":100 + i as u64,"method":"Runtime.evaluate","params":{"expression":format!("{i}"),"returnByValue":true},"sessionId":session})
                .to_string()
                .as_bytes(),
        ));
    }
    s.write_all(&burst).await.unwrap();
    let (mut pongs, mut ids) = (Vec::new(), Vec::new());
    while pongs.len() < 20 || ids.len() < 20 {
        let (op, p) = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut s))
            .await
            .expect("pong/reply in time")
            .expect("frame");
        match op {
            0xA => pongs.push(p[0]),
            1 => {
                let m: Value = serde_json::from_slice(&p).unwrap();
                if let Some(id) = m["id"].as_u64() {
                    ids.push(id);
                }
            }
            other => panic!("unexpected opcode {other}"),
        }
    }
    assert_eq!(pongs, (0..20).collect::<Vec<u8>>());
    assert_eq!(ids, (100..120).collect::<Vec<u64>>());
}

async fn send(s: &mut TcpStream, message: Value) {
    s.write_all(&masked(message.to_string().as_bytes())).await.unwrap();
}

/// Reads messages until `pred` matches one; returns everything read.
async fn read_until(s: &mut TcpStream, pred: impl Fn(&Value) -> bool) -> Vec<Value> {
    let mut seen = Vec::new();
    loop {
        let m = tokio::time::timeout(Duration::from_secs(10), read_text(s))
            .await
            .unwrap_or_else(|_| panic!("timed out; saw {seen:#?}"))
            .expect("frame");
        let done = pred(&m);
        seen.push(m);
        if done {
            return seen;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dialog_blocks_its_script_until_answered_over_the_socket() {
    let addr = serve(ServerConfig::default()).await;
    let mut s = connect(addr).await;
    let session = page_session(&mut s).await;
    call(&mut s, json!({"id":3,"method":"Page.enable","sessionId":session})).await;
    send(&mut s, json!({"id":4,"method":"Runtime.evaluate","params":{"expression":"confirm('sure?')","returnByValue":true},"sessionId":session})).await;
    // Pipelined behind the dialog: it waits for it.
    send(&mut s, json!({"id":5,"method":"Runtime.evaluate","params":{"expression":"'next'","returnByValue":true},"sessionId":session})).await;
    let seen = read_until(&mut s, |m| m["method"] == "Page.javascriptDialogOpening").await;
    assert!(
        seen.iter().all(|m| m.get("id").is_none() || m["id"] == 3),
        "nothing answered before the dialog: {seen:#?}"
    );
    assert_eq!(seen.last().unwrap()["params"]["message"], "sure?");
    tokio::time::sleep(Duration::from_millis(100)).await;
    send(&mut s, json!({"id":6,"method":"Page.handleJavaScriptDialog","params":{"accept":true},"sessionId":session}))
        .await;
    let seen = read_until(&mut s, |m| m["id"] == 5).await;
    let order: Vec<String> = seen
        .iter()
        .filter_map(|m| m["id"].as_u64().map(|id| format!("#{id}")).or_else(|| m["method"].as_str().map(str::to_owned)))
        .collect();
    assert_eq!(order, ["#6", "Page.javascriptDialogClosed", "#4", "#5"], "{seen:#?}");
    assert_eq!(seen[2]["result"]["result"]["value"], true);
    assert_eq!(seen[3]["result"]["result"]["value"], "next");
    let _ = s.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_the_socket_while_a_dialog_shows_frees_the_slot() {
    let addr = serve(ServerConfig { max_connections: 1, ..ServerConfig::default() }).await;
    let mut s = connect(addr).await;
    let session = page_session(&mut s).await;
    call(&mut s, json!({"id":3,"method":"Page.enable","sessionId":session})).await;
    send(&mut s, json!({"id":4,"method":"Runtime.evaluate","params":{"expression":"alert('x')"},"sessionId":session}))
        .await;
    read_until(&mut s, |m| m["method"] == "Page.javascriptDialogOpening").await;
    drop(s);
    let mut second = tokio::time::timeout(Duration::from_secs(10), async {
        let mut s = connect(addr).await;
        let v = call(&mut s, json!({"id":1,"method":"Browser.getVersion"})).await;
        assert!(v["result"]["product"].is_string());
        s
    })
    .await
    .expect("the dialog was dismissed and the connection torn down");
    let _ = second.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminate_execution_stops_a_running_script() {
    let addr = serve(ServerConfig::default()).await;
    let mut s = connect(addr).await;
    let session = page_session(&mut s).await;
    send(&mut s, json!({"id":3,"method":"Runtime.evaluate","params":{"expression":"for (;;) {}"},"sessionId":session}))
        .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    send(&mut s, json!({"id":4,"method":"Runtime.terminateExecution","sessionId":session})).await;
    let seen = read_until(&mut s, |m| m["id"] == 4).await;
    let evaluated = seen.iter().find(|m| m["id"] == 3).expect("the evaluation was answered");
    assert_eq!(evaluated["error"]["message"], "Execution was terminated", "{evaluated}");
    assert!(evaluated.get("result").is_none(), "no exceptionDetails: {evaluated}");
    let next = call(&mut s, json!({"id":5,"method":"Runtime.evaluate","params":{"expression":"1 + 1","returnByValue":true},"sessionId":session})).await;
    assert_eq!(next["result"]["result"]["value"], 2, "only that script stopped: {next}");
    let _ = s.shutdown().await;
}

/// A step times out on time while page JavaScript holds the thread (a page
/// timer that runs for seconds, as axe-core does on a large page): the
/// watchdog answers the run at the step's deadline, as Playwright's client
/// side timeout would, and the page goes on once the script returns.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_times_out_on_time_while_page_javascript_holds_the_thread() {
    let addr = serve(ServerConfig::default()).await;
    let mut s = connect(addr).await;
    let session = page_session(&mut s).await;
    let busy = "document.body.innerHTML = '<button>Present</button>'; \
        setTimeout(() => { const end = Date.now() + 3000; while (Date.now() < end) {} document.body.dataset.done = '1'; }, 50)";
    call(&mut s, json!({"id":3,"method":"Runtime.evaluate","params":{"expression":busy},"sessionId":session})).await;
    let wait = json!({"act":{"locator":{"css":"#never"},"action":"click","timeout":400}});
    let sent = Instant::now();
    send(&mut s, json!({"id":4,"method":"Pyro.run","params":{"steps":[wait]},"sessionId":session})).await;
    let seen = read_until(&mut s, |m| m["id"] == 4).await;
    let took = sent.elapsed();
    let message = seen.last().unwrap()["error"]["message"].as_str().unwrap_or_default().to_owned();
    assert!(message.starts_with("step 0 (Click "), "{message}");
    assert!(message.contains("timed out after 400 ms"), "{message}");
    assert!(took < Duration::from_millis(1500), "answered after {took:?} (the script ran 3 s)");
    // The script was not stopped: the page finishes it and serves the next run.
    let done = json!({"check":{"locator":{"css":"body[data-done='1']"},"assert":"count","expected":1,"timeout":10_000}});
    let run = call(&mut s, json!({"id":5,"method":"Pyro.run","params":{"steps":[done]},"sessionId":session})).await;
    assert!(run["result"]["results"].is_array(), "{run}");
    let _ = s.shutdown().await;
}

/// `Pyro.cancelRun`: a run waiting on a missing element is answered at once
/// with what it waited for, and the page serves what comes next.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_run_answers_a_waiting_run_and_the_page_goes_on() {
    let addr = serve(ServerConfig::default()).await;
    let mut s = connect(addr).await;
    let session = page_session(&mut s).await;
    // Nothing in flight: nothing to cancel.
    let none = call(&mut s, json!({"id":3,"method":"Pyro.cancelRun","sessionId":session})).await;
    assert_eq!(none["result"], json!({"cancelled": 0}), "{none}");
    let page = "document.body.innerHTML = '<h1>Hello</h1><button>Present</button>'";
    call(&mut s, json!({"id":4,"method":"Runtime.evaluate","params":{"expression":page},"sessionId":session})).await;
    let click = json!({"act":{"locator":{"role":"button","name":"Missing"},"action":"click","timeout":30_000}});
    send(&mut s, json!({"id":5,"method":"Pyro.run","params":{"steps":[click]},"sessionId":session})).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let sent = Instant::now();
    send(&mut s, json!({"id":6,"method":"Pyro.cancelRun","sessionId":session})).await;
    let seen = read_until(&mut s, |m| m["id"] == 6).await;
    let took = sent.elapsed();
    let ids: Vec<u64> = seen.iter().filter_map(|m| m["id"].as_u64()).collect();
    assert_eq!(ids, [5, 6], "the run is answered before the cancel: {seen:#?}");
    let message = seen[0]["error"]["message"].as_str().unwrap_or_default();
    let missing = r#"{"name":"Missing","role":"button"}"#;
    assert_eq!(message, format!("step 0 (Click {missing}): cancelled: Click {missing}: {missing} matched no element"));
    assert_eq!(seen[1]["result"], json!({"cancelled": 1}));
    assert!(took < Duration::from_millis(100), "answered in {took:?}");
    // The page is as it was and takes a screenshot, an evaluation and another run.
    let shot = call(&mut s, json!({"id":7,"method":"Page.captureScreenshot","sessionId":session})).await;
    assert!(shot["result"]["data"].as_str().is_some_and(|png| png.len() > 1000), "{shot}");
    let read = json!({"expression":"document.querySelector('h1').textContent","returnByValue":true});
    let v = call(&mut s, json!({"id":8,"method":"Runtime.evaluate","params":read,"sessionId":session})).await;
    assert_eq!(v["result"]["result"]["value"], "Hello", "{v}");
    let present = json!({"act":{"locator":{"role":"button","name":"Present"},"action":"click"}});
    let run = call(&mut s, json!({"id":9,"method":"Pyro.run","params":{"steps":[present]},"sessionId":session})).await;
    assert!(run["result"]["results"].is_array(), "{run}");
    let none = call(&mut s, json!({"id":10,"method":"Pyro.cancelRun","sessionId":session})).await;
    assert_eq!(none["result"], json!({"cancelled": 0}), "{none}");
    let _ = s.shutdown().await;
}

/// A cancel answers its own session's runs and `awaitPromise` evaluations,
/// not another session's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_run_answers_only_its_session() {
    let addr = serve(ServerConfig::default()).await;
    let mut s = connect(addr).await;
    let a = page_session(&mut s).await;
    let b = page_session(&mut s).await;
    let wait = json!({"act":{"locator":{"css":"#never"},"action":"click","timeout":30_000}});
    send(&mut s, json!({"id":3,"method":"Pyro.run","params":{"steps":[wait]},"sessionId":a})).await;
    let pending = json!({"expression":"new Promise(() => {})","awaitPromise":true});
    send(&mut s, json!({"id":4,"method":"Runtime.evaluate","params":pending,"sessionId":a})).await;
    send(&mut s, json!({"id":5,"method":"Pyro.run","params":{"steps":[wait]},"sessionId":b})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    send(&mut s, json!({"id":6,"method":"Pyro.cancelRun","sessionId":a})).await;
    let seen = read_until(&mut s, |m| m["id"] == 6).await;
    let ids: Vec<u64> = seen.iter().filter_map(|m| m["id"].as_u64()).collect();
    assert_eq!(ids, [3, 4, 6], "{seen:#?}");
    assert!(seen[0]["error"]["message"].as_str().is_some_and(|m| m.contains("cancelled: Click")), "{seen:#?}");
    assert_eq!(seen[1]["error"]["message"], "cancelled: waiting for the promise to settle");
    assert_eq!(seen[2]["result"], json!({"cancelled": 2}));
    // b's run still waits until its own cancel.
    send(&mut s, json!({"id":7,"method":"Pyro.cancelRun","sessionId":b})).await;
    let seen = read_until(&mut s, |m| m["id"] == 7).await;
    let ids: Vec<u64> = seen.iter().filter_map(|m| m["id"].as_u64()).collect();
    assert_eq!(ids, [5, 7], "{seen:#?}");
    let _ = s.shutdown().await;
}

/// A run whose script never returns (`while (true) {}`) is stopped by the
/// cancel (JavaScriptCore's termination, at the next watchdog poll), says it
/// was cancelled, and the page goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_run_stops_a_script_that_never_returns() {
    let addr = serve(ServerConfig::default()).await;
    let mut s = connect(addr).await;
    let session = page_session(&mut s).await;
    let spin = json!({"eval":{"expression":"while (true) {}"}});
    send(&mut s, json!({"id":3,"method":"Pyro.run","params":{"steps":[spin]},"sessionId":session})).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let sent = Instant::now();
    send(&mut s, json!({"id":4,"method":"Pyro.cancelRun","sessionId":session})).await;
    let seen = read_until(&mut s, |m| m["id"] == 4).await;
    let took = sent.elapsed();
    let ids: Vec<u64> = seen.iter().filter_map(|m| m["id"].as_u64()).collect();
    assert_eq!(ids, [3, 4], "{seen:#?}");
    assert_eq!(
        seen[0]["error"]["message"],
        "step 0 (eval): cancelled: the script it ran was still running and was stopped"
    );
    assert_eq!(seen[1]["result"], json!({"cancelled": 1}));
    assert!(took < Duration::from_millis(500), "stopped in {took:?}");
    // A click handler that never returns: the action is stopped and cancelled too.
    let page = "document.body.innerHTML = '<button onclick=\"while (true) {}\">Spin</button>'; 0";
    call(&mut s, json!({"id":5,"method":"Runtime.evaluate","params":{"expression":page},"sessionId":session})).await;
    let click = json!({"act":{"locator":{"css":"button"},"action":"click"}});
    send(&mut s, json!({"id":6,"method":"Pyro.run","params":{"steps":[click]},"sessionId":session})).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    send(&mut s, json!({"id":7,"method":"Pyro.cancelRun","sessionId":session})).await;
    let seen = read_until(&mut s, |m| m["id"] == 7).await;
    let ids: Vec<u64> = seen.iter().filter_map(|m| m["id"].as_u64()).collect();
    assert_eq!(ids, [6, 7], "{seen:#?}");
    let button = r#"{"css":"button"}"#;
    assert_eq!(
        seen[0]["error"]["message"],
        format!(
            "step 0 (Click {button}): cancelled: Click {button}: the script it ran was still running and was stopped"
        )
    );
    assert_eq!(seen[1]["result"], json!({"cancelled": 1}));
    let v = call(&mut s, json!({"id":8,"method":"Runtime.evaluate","params":{"expression":"1 + 1","returnByValue":true},"sessionId":session})).await;
    assert_eq!(v["result"]["result"]["value"], 2, "{v}");
    let eval = json!({"eval":{"expression":"document.querySelector('button').textContent","as":"t"}});
    let run = call(&mut s, json!({"id":9,"method":"Pyro.run","params":{"steps":[eval]},"sessionId":session})).await;
    assert_eq!(run["result"]["reads"]["t"], "Spin", "{run}");
    let _ = s.shutdown().await;
}

/// A driver command parked on its page is the client waiting for the page,
/// not a quiet client: the collection a replaced document left pending runs
/// a quiet second after the run's reply, not a second after the run arrived.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_parked_run_is_not_a_quiet_moment() {
    let addr = serve(ServerConfig::default()).await;
    let mut s = connect(addr).await;
    let session = page_session(&mut s).await;
    let run =
        |id: u64, steps: Value| json!({"id": id, "method": "Pyro.run", "params": {"steps": steps}, "sessionId": session});
    // A loaded document replaced by another leaves its collection pending.
    for (id, body) in [(10, "one"), (11, "two")] {
        let r = call(&mut s, run(id, json!([{"goto": {"url": format!("data:text/html,<p>{body}</p>")}}]))).await;
        assert!(r.get("error").is_none(), "{r}");
    }
    // Objects nothing holds, seen through weak references: a full collection
    // clears them. The run then waits 1.6 s for an element a timer adds.
    let alive = "refs.filter((ref) => ref.deref()).length";
    let waited = call(
        &mut s,
        run(
            12,
            json!([
                {"eval": {"expression": "globalThis.refs = Array.from({ length: 2000 }, () => new WeakRef({})); \
                    setTimeout(() => document.body.insertAdjacentHTML('beforeend', '<i id=late>late</i>'), 1600); 0"}},
                {"check": {"locator": {"css": "#late"}, "assert": "visible"}},
                {"eval": {"expression": alive, "as": "alive"}},
            ]),
        ),
    )
    .await;
    assert_eq!(waited["result"]["reads"]["alive"], 2000, "collected while the run waited: {waited}");
    // The client goes quiet: the pending collection runs.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let after = call(
        &mut s,
        json!({"id": 13, "method": "Runtime.evaluate", "params": {"expression": alive, "returnByValue": true}, "sessionId": session}),
    )
    .await;
    let left = after["result"]["result"]["value"].as_u64().unwrap_or_else(|| panic!("{after}"));
    assert!(left < 100, "{left} of 2000 left after a quiet moment: {after}");
    let _ = s.shutdown().await;
}

/// An `eval` step that already returned and entered its post-eval turn
/// (`Phase::Act`) must not be failed by the watchdog as `page JavaScript
/// kept the browser busy` if page JS runs past the step's timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn eval_post_step_turn_is_not_failed_by_busy_watchdog() {
    let addr = serve(ServerConfig::default()).await;
    let mut s = connect(addr).await;
    let session = page_session(&mut s).await;
    // Schedule a 600ms synchronous busy timer during eval (with 150ms timeout).
    // Eval itself finishes immediately, queues the timer, and enters its
    // post-eval turn (`Phase::Act`). The 600ms timer blocks the loop well past
    // `150ms + BUSY_DEADLINE_GRACE (100ms)` before the post-eval turn completes.
    let eval = json!({
        "eval": {
            "expression": "setTimeout(() => { const end = Date.now() + 600; while (Date.now() < end) {} }, 0); 42",
            "as": "val",
            "timeout": 150
        }
    });
    let run = call(&mut s, json!({"id": 3, "method": "Pyro.run", "params": {"steps": [eval]}, "sessionId": session})).await;
    assert!(run.get("error").is_none(), "post-eval turn should not fail with busy timeout: {run}");
    assert_eq!(run["result"]["reads"]["val"], 42, "{run}");
    let _ = s.shutdown().await;
}
