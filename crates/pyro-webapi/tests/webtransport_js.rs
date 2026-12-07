//! The WebTransport module (webtransport.js) driven without a network: its natives are stubs of this file that count
//! calls, and the engine's events are delivered by hand, as pyro-net's session would. Counters, never time.
use crate::support::network::*;

const SOURCE: &str = include_str!("../src/webtransport.js");

/// A secure window with the module loaded and a connected transport `t` (module `m`, native call logs `accepted`).
fn connected() -> Env {
    let env = Env::new("https://example.test/dir/page");
    env.eval(&format!("globalThis.make = (0, eval)({});", serde_json::to_string(SOURCE).unwrap()));
    env.eval(
        r#"globalThis.accepted = [];
        // (The test page has no `performance`; the module reads the clock for datagram ages.)
        if (typeof performance === 'undefined') globalThis.performance = { now: () => Date.now() };
        const natives = {
            connect: () => [7, 'https://example.test/'], open() {}, write: () => 0, finish() {}, reset() {}, stopReceive() {},
            pull() {}, priority() {}, sendDatagram: () => 0, maxDatagramSize: () => 1000, stats: () => ({}), close() {},
            abort() {}, closeReason: s => s, accepted(key, id) { accepted.push(key + ':' + id); },
            streamConstructors: () => [ReadableStream, WritableStream, WritableStreamDefaultWriter],
        };
        globalThis.m = make(natives);
        globalThis.t = new m.WebTransport('https://example.test/');
        m.deliver(t, 'ready', '', new Headers());
        'ok'"#,
    );
    env
}

#[test]
fn a_stream_is_accepted_when_the_page_takes_it_from_the_queue_even_after_the_peer_reset_it() {
    let env = connected();
    // The server opened and reset 300 unidirectional streams before the page took any from the queue.
    let before = env.eval(
        r#"globalThis.rd = t.incomingUnidirectionalStreams.getReader();
        for (let i = 0; i < 300; i++) { m.deliver(t, 'incoming', 1000 + i, false); m.deliver(t, 'recvReset', 1000 + i, 5); }
        // (The reader's first pull was waiting, so at most the first stream went straight to it.)
        String(accepted.length <= 1)"#,
    );
    assert_eq!(before, "true");
    // The page takes them one by one: each leaves the queue exactly once and is reported to the engine then, which is what
    // frees its place in the engine's limit of 256 streams nobody has taken (a reset stream is never read from).
    env.eval("globalThis.reads = []; for (let i = 0; i < 300; i++) reads.push(rd.read()); 'ok'");
    env.until("accepted.length === 300");
    let counts = env.eval("[accepted.length, new Set(accepted).size, accepted[0], accepted[299]].join()");
    assert_eq!(counts, "300,300,7:1000,7:1299");
}

#[test]
fn nothing_is_accepted_while_streams_wait_in_the_queue() {
    let env = connected();
    // Two streams arrive, the page has not read the reader a second time: the one that waits is not accepted.
    env.eval(
        r#"globalThis.rd = t.incomingBidirectionalStreams.getReader(); globalThis.first = rd.read();
        for (let i = 0; i < 50; i++) m.deliver(t, 'incoming', 2000 + i, true);
        'ok'"#,
    );
    // The read waited for a stream and took the first one; the other 49 wait in the queue and keep their places in the
    // engine (nothing is reported for them).
    env.until("accepted.length === 1");
    assert_eq!(env.eval("accepted.join()"), "7:2000");
}

#[test]
fn the_datagram_buffer_options_report_what_was_set_but_hold_65536_datagrams() {
    let env = connected();
    let shown = env.eval(
        r#"const d = t.datagrams; const out = [];
        for (const v of [4294967295, 4294967296, 65537, 65536, 5, 0, -1]) {
            d.incomingMaxBufferedDatagrams = v; d.outgoingMaxBufferedDatagrams = v;
            out.push(d.incomingMaxBufferedDatagrams + '/' + d.outgoingMaxBufferedDatagrams);
        }
        out.join(' ')"#,
    );
    // The getters report the value (an unsigned long of at least 1): 2^32 wraps to 0, which is raised to 1; -1 wraps to
    // 2^32 - 1. The queues are what the engine bounds, below.
    assert_eq!(shown, "4294967295/4294967295 1/1 65537/65537 65536/65536 5/5 1/1 4294967295/4294967295");
    // A flood of 70,000 datagrams with the largest value the page can ask for keeps 65,536 of them.
    env.eval(
        r#"t.datagrams.incomingMaxBufferedDatagrams = 4294967295;
        for (let i = 0; i < 70000; i++) m.deliver(t, 'datagram', new Uint8Array(1));
        globalThis.dropped = -1; t.getStats().then(s => { dropped = s.datagrams.droppedIncoming; });
        'ok'"#,
    );
    env.until("dropped !== -1");
    assert_eq!(env.eval("String(dropped)"), (70_000 - 65_536).to_string());
}
