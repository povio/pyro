//! Structured clone of Error, DOMException, Blob, File and FileList,
//! transfer lists (ArrayBuffer detaching, MessagePort transfer), the
//! cross-VM wire format of those types (BroadcastChannel uses it), and
//! same-window `postMessage` cloning and target origins.

use crate::support::network::Env;

fn env() -> Env {
    let env = Env::new("http://messaging.test/");
    env.realm.set_exception_reporter(Some(pyro_webapi::lifecycle::report_exception));
    env
}

#[test]
fn structured_clone_copies_errors_and_dom_exceptions() {
    let env = env();
    assert_eq!(
        env.eval(
            r#"(() => {
              const e = new TypeError('m', {cause: 'c'}); e.foo = 1;
              const c = structuredClone(e), empty = structuredClone(new Error);
              const renamed = structuredClone(Object.assign(new Error('x'), {name: 'Custom'}));
              const cyc = new Error('cyc'); cyc.cause = cyc; const cc = structuredClone(cyc);
              const errors = [EvalError, RangeError, ReferenceError, SyntaxError, URIError]
                .map(C => structuredClone(new C('k')).constructor === C).join('/');
              const d = structuredClone(new DOMException('dm', 'NotFoundError'));
              const fake = Object.create(DOMException.prototype);
              let fakeError; try { structuredClone(fake); } catch (x) { fakeError = x.name; }
              // A `Symbol.toStringTag` (here on the prototype, with name and message getters of its own) does not make
              // a DOMException.
              const spoof = Object.create({ [Symbol.toStringTag]: 'DOMException', get name() { return 'AbortError'; }, get message() { return 'spoofed'; } });
              let spoofError; try { structuredClone(spoof); } catch (x) { spoofError = x.name; }
              fakeError += '/' + spoofError;
              // The same for a QuotaExceededError, whose accessors are the ones captured when the realm was made:
              // replacing the global does not change what is read, and a spoofed tag is no QuotaExceededError.
              const quota = new QuotaExceededError('q', { quota: 3, requested: 5 });
              const realQuota = QuotaExceededError;
              globalThis.QuotaExceededError = function () { throw new Error('patched'); };
              const q = structuredClone(quota);
              globalThis.QuotaExceededError = realQuota;
              const spoofQuota = Object.create({ [Symbol.toStringTag]: 'QuotaExceededError', get quota() { return 1; }, get requested() { return 2; }, get message() { return 'm'; } });
              let spoofQuotaError; try { structuredClone(spoofQuota); } catch (x) { spoofQuotaError = x.name; }
              fakeError += '/' + [q.constructor === realQuota, q.quota, q.requested, spoofQuotaError].join(',');
              return [c !== e, c.constructor === TypeError, c.message, c.cause, c.foo, Object.keys(c).length,
                c.stack === e.stack, empty.hasOwnProperty('message'), renamed.name, renamed instanceof Error,
                cc.cause === cc, errors, d instanceof DOMException, d.name, d.message, d.code, fakeError].join('|');
            })()"#
        ),
        "true|true|m|c||0|true|false|Error|true|true|true/true/true/true/true|true|NotFoundError|dm|8|DataCloneError/DataCloneError/true,3,5,DataCloneError"
    );
}

#[test]
fn structured_clone_copies_blobs_files_and_file_lists_sharing_bytes() {
    let env = env();
    env.eval(
        r#"globalThis.out = null; (async () => {
          const blob = new Blob(['abc'], {type: 'text/plain'});
          const file = new File(['xy'], 'n.txt', {type: 'text/x', lastModified: 42});
          const [b, f, again] = structuredClone([blob, file, blob]);
          const sub = structuredClone(new (class extends File {})([], 'z'));
          const input = document.createElement('input'); input.type = 'file';
          const list = structuredClone({l: input.files}).l;
          let response; try { structuredClone(new Response('')); } catch (e) { response = e.name; }
          out = [b !== blob, b instanceof Blob, b instanceof File, b === again, b.size, b.type, await b.text(),
            f instanceof File, f.name, f.lastModified, f.type, await f.text(),
            Object.getPrototypeOf(sub) === File.prototype, list instanceof FileList, list !== input.files, list.length,
            response].join('|');
        })()"#,
    );
    env.until("out !== null");
    assert_eq!(
        env.eval("out"),
        "true|true|false|true|3|text/plain|abc|true|n.txt|42|text/x|xy|true|true|true|0|DataCloneError"
    );
}

#[test]
fn structured_clone_transfers_array_buffers_and_message_ports() {
    let env = env();
    assert_eq!(
        env.eval(
            r#"(() => {
              const err = (f) => { try { f(); return 'ok'; } catch (e) { return e.name; } };
              const b = new Uint8Array([1, 2]).buffer;
              const c = structuredClone({b, v: new Uint8Array(b)}, {transfer: [b]});
              const r = new ArrayBuffer(4, {maxByteLength: 8}), rc = structuredClone(r, {transfer: [r]});
              const twice = new ArrayBuffer(1), keep = new ArrayBuffer(3), blob = new Blob();
              return [b.byteLength, c.b.byteLength, new Uint8Array(c.b)[1], c.v.buffer === c.b, r.byteLength,
                rc.resizable, rc.maxByteLength,
                err(() => structuredClone(b, {transfer: [b]})), err(() => structuredClone(1, {transfer: [twice, twice]})),
                twice.byteLength, err(() => structuredClone({keep, f() {}}, {transfer: [keep]})), keep.byteLength,
                err(() => structuredClone(blob, {transfer: [blob]})), err(() => structuredClone(1, {transfer: [1]})),
                err(() => structuredClone(1, {transfer: 1}))].join();
            })()"#
        ),
        "0,2,2,true,0,true,8,DataCloneError,DataCloneError,1,DataCloneError,3,DataCloneError,TypeError,TypeError"
    );
    // A transferred port keeps the entanglement and the queued messages; the
    // original is detached.
    env.eval(
        r#"globalThis.log = [];
          const {port1, port2} = new MessageChannel();
          port1.postMessage('queued');
          const moved = structuredClone({p: port2}, {transfer: [port2]}).p;
          moved.onmessage = (e) => { log.push('moved:' + e.data); moved.postMessage('reply'); };
          port1.onmessage = (e) => log.push('port1:' + e.data);
          port2.postMessage('from-detached');
          globalThis.check = [moved !== port2, moved instanceof MessagePort,
            (() => { try { structuredClone(port2, {transfer: [port2]}); return 'ok'; } catch (e) { return e.name; } })(),
            (() => { try { structuredClone(moved); return 'ok'; } catch (e) { return e.name; } })()].join();"#,
    );
    env.until("log.length >= 2");
    assert_eq!(
        env.eval("check + '|' + log.join()"),
        "true,true,DataCloneError,DataCloneError|moved:queued,port1:reply"
    );
}

#[test]
fn message_ports_travel_through_post_message_as_event_ports() {
    let env = env();
    env.eval(
        r#"globalThis.log = [];
          const a = new MessageChannel(), b = new MessageChannel();
          a.port2.onmessage = (e) => {
            log.push([e.ports.length, e.ports[0] instanceof MessagePort, e.data.p === e.ports[0], e.ports === e.ports].join(':'));
            e.ports[0].postMessage('via');
          };
          b.port2.onmessage = (e) => log.push('b:' + e.data);
          a.port1.postMessage({p: b.port1}, [b.port1]);
          const err = (f) => { try { f(); return 'ok'; } catch (e) { return e.name; } };
          const c = new MessageChannel(), held = new MessageChannel();
          globalThis.check = [err(() => a.port1.postMessage(1, [a.port1])), err(() => c.port1.postMessage(1, [c.port2])),
            new MessageEvent('message', {ports: [held.port1]}).ports[0] === held.port1,
            err(() => new MessageEvent('message', {ports: [1]}))].join();"#,
    );
    env.until("log.length >= 2");
    assert_eq!(env.eval("check + '|' + log.join()"), "DataCloneError,ok,true,TypeError|1:true:true:true,b:via");
}

#[test]
fn window_post_message_clones_checks_target_origin_and_transfers() {
    let env = env();
    env.eval(
        r#"globalThis.log = [];
          addEventListener('message', (e) => log.push([e.data.n, e.data.d instanceof Date, e.origin, e.source === window,
            e.ports.length, e.data.buf && e.data.buf.byteLength].join(':')));
          const o = {n: 1, d: new Date(0)}; postMessage(o, '*'); o.n = 9;
          postMessage({n: 2}, 'http://other.test');
          postMessage({n: 3}, {targetOrigin: 'http://messaging.test/some/path'});
          const buf = new ArrayBuffer(8), ch = new MessageChannel();
          postMessage({n: 4, buf}, '/', [buf, ch.port1]);
          postMessage({n: 5}, 'data:text/plain,opaque');
          const err = (f) => { try { f(); return 'ok'; } catch (e) { return e.name; } };
          globalThis.check = [buf.byteLength, err(() => postMessage(() => 1, '*')), err(() => postMessage(1, 'nope')),
            err(() => postMessage(1, {targetOrigin: 'http://foo bar'})), err(() => postMessage(1, {transfer: null})),
            err(() => postMessage())].join();"#,
    );
    env.until("log.length >= 3");
    assert_eq!(
        env.eval("check + '|' + log.join('|')"),
        "0,DataCloneError,SyntaxError,SyntaxError,TypeError,TypeError|\
         1:true:http://messaging.test:true:0:|3:false:http://messaging.test:true:0:|4:false:http://messaging.test:true:1:8"
    );
}

#[test]
fn wire_format_carries_errors_dom_exceptions_and_files() {
    let env = env();
    env.eval(
        r#"globalThis.out = null;
          const tx = new BroadcastChannel('wire'), rx = new BroadcastChannel('wire');
          rx.onmessage = async (e) => {
            const {err, dom, file, blob, list, again} = e.data;
            out = [err instanceof RangeError, err.message, err.cause, err.cause2, dom instanceof DOMException, dom.name,
              dom.message, file instanceof File, file.name, file.lastModified, await file.text(), blob instanceof File,
              blob.type, again === file, list instanceof FileList, list.length].join('|');
          };
          const file = new File(['q'], 'n', {lastModified: 5});
          const input = document.createElement('input'); input.type = 'file';
          tx.postMessage({err: new RangeError('r', {cause: 1}), dom: new DOMException('m', 'AbortError'), file,
            blob: new Blob([], {type: 'a/b'}), list: input.files, again: file});"#,
    );
    env.until("out !== null");
    assert_eq!(env.eval("out"), "true|r|1||true|AbortError|m|true|n|5|q|false|a/b|true|true|0");
}

#[test]
fn wire_format_carries_crypto_keys_but_not_untransferred_ports() {
    // (`crypto.subtle` is [SecureContext]: absent over http, as in Chrome.)
    let env = Env::new("https://messaging.test/");
    env.realm.set_exception_reporter(Some(pyro_webapi::lifecycle::report_exception));
    env.eval(
        r#"globalThis.out = null;
          const tx = new BroadcastChannel('keys'), rx = new BroadcastChannel('keys');
          rx.onmessage = async (e) => {
            const {secret, pair, again} = e.data;
            const signed = await crypto.subtle.sign('HMAC', secret, new Uint8Array([1]));
            const ok = await crypto.subtle.verify('HMAC', original, signed, new Uint8Array([1]));
            const sig = await crypto.subtle.sign({name: 'ECDSA', hash: 'SHA-256'}, pair.privateKey, new Uint8Array([2]));
            const ec = await crypto.subtle.verify({name: 'ECDSA', hash: 'SHA-256'}, keys.publicKey, sig, new Uint8Array([2]));
            out = [secret instanceof CryptoKey, secret !== original, secret.extractable, secret.algorithm.hash.name,
              secret.algorithm.length, secret.usages.join('+'), again === secret, ok, pair.privateKey.type,
              pair.publicKey.algorithm.namedCurve, ec].join('|');
          };
          let failed = '';
          try { tx.postMessage(new MessageChannel().port1); } catch (e) { failed = e.name; }
          globalThis.cloneError = failed;
          (async () => {
            globalThis.original = await crypto.subtle.generateKey({name: 'HMAC', hash: 'SHA-384'}, false, ['sign', 'verify']);
            globalThis.keys = await crypto.subtle.generateKey({name: 'ECDSA', namedCurve: 'P-256'}, true, ['sign', 'verify']);
            tx.postMessage({secret: original, pair: keys, again: original});
          })();"#,
    );
    env.until("out !== null");
    assert_eq!(env.eval("cloneError"), "DataCloneError");
    assert_eq!(env.eval("out"), "true|true|false|SHA-384|1024|sign+verify|true|true|private|P-256|true");
}

#[test]
fn streams_transfer_through_structured_clone_and_ports() {
    let env = env();
    env.eval(
        r#"globalThis.out = null;
          (async () => {
            const log = [];
            const err = (f) => { try { f(); return 'ok'; } catch (e) { return e.name; } };
            // ReadableStream: the original is locked, the copy reads its chunks.
            const source = new ReadableStream({start(c) { c.enqueue('a'); c.enqueue({n: 1}); c.close(); }});
            const copy = structuredClone(source, {transfer: [source]});
            log.push(copy instanceof ReadableStream, copy !== source, source.locked);
            const chunks = [];
            for await (const chunk of copy) chunks.push(typeof chunk === 'object' ? chunk.n : chunk);
            log.push(chunks.join('+'));
            // Locked streams and streams listed but not transferred.
            const locked = new ReadableStream(); locked.getReader();
            log.push(err(() => structuredClone(locked, {transfer: [locked]})), err(() => structuredClone(new ReadableStream())));
            // WritableStream: writes reach the original sink, close too.
            const written = [];
            const sink = new WritableStream({write(chunk) { written.push(chunk); }, close() { written.push('closed'); }});
            const remote = structuredClone(sink, {transfer: [sink]});
            log.push(sink.locked);
            const writer = remote.getWriter();
            await writer.write('x'); await writer.write('y'); await writer.close();
            await new Promise((r) => setTimeout(r, 10));
            log.push(written.join('+'));
            // TransformStream, through a MessagePort.
            const upper = new TransformStream({transform(chunk, c) { c.enqueue(chunk.toUpperCase()); }});
            const ch = new MessageChannel();
            const got = new Promise((resolve) => { ch.port2.onmessage = (e) => resolve(e.data); });
            ch.port1.postMessage({t: upper}, [upper]);
            const moved = (await got).t;
            const w = moved.writable.getWriter(); w.write('hi'); w.close();
            const r = moved.readable.getReader();
            log.push(moved instanceof TransformStream, (await r.read()).value, (await r.read()).done);
            // An error from the original side reaches the copy.
            const failing = new ReadableStream({pull(c) { c.error(new RangeError('boom')); }});
            const failingCopy = structuredClone(failing, {transfer: [failing]});
            try { await failingCopy.getReader().read(); } catch (e) { log.push(e.name + ':' + e.message); }
            // Cancelling the copy cancels the original.
            let cancelled;
            const cancellable = new ReadableStream({cancel(reason) { cancelled = reason; }});
            await structuredClone(cancellable, {transfer: [cancellable]}).cancel('why');
            await new Promise((r) => setTimeout(r, 10));
            log.push(cancelled);
            out = log.join('|');
          })().catch((e) => { out = 'threw:' + e; });"#,
    );
    env.until("out !== null");
    assert_eq!(
        env.eval("out"),
        "true|true|true|a+1|DataCloneError|DataCloneError|true|x+y+closed|true|HI|true|RangeError:boom|why"
    );
}

#[test]
fn encoded_chunk_and_image_data_keep_graph_aliases_in_a_message() {
    let env = env();
    env.eval(r#"
        globalThis.received = '';
        const channel = new MessageChannel();
        const image = new ImageData(new Uint8ClampedArray([11,22,33,44]), 1, 1);
        const chunk = new EncodedVideoChunk({type:'key', timestamp:42, data:new Uint8Array([7])});
        const other = new Uint8Array([8]);
        channel.port2.onmessage = ({data}) => {
            received = [data.chunk.timestamp, data.chunk === data.alias, data.image instanceof ImageData,
                data.image.data === data.pixels, data.image.colorSpace, data.pixels.join(','),
                data.other[0], other.byteLength].join('|');
        };
        channel.port1.postMessage({chunk,alias:chunk,image,pixels:image.data,other}, [other.buffer]);
        image.data[0] = 99;
    "#);
    env.until("received !== ''");
    assert_eq!(env.eval("received"), "42|true|true|true|srgb|11,22,33,44|8|0");
}

#[test]
fn audio_data_clone_aliases_close_independently_and_failed_transfers_preserve_inputs() {
    let env = env();
    assert_eq!(env.eval(r#"
        const init = {format:'u8', sampleRate:8000, numberOfFrames:3, numberOfChannels:1,
                      timestamp:42, data:new Uint8Array([4,8,12])};
        const frame = new AudioData(init);
        const cloned = structuredClone({a:frame, b:frame});
        const err = f => { try { f(); return 'none'; } catch (e) { return e.name; } };
        const transferredBuffer = new ArrayBuffer(2);
        const rejected = err(() => structuredClone(Symbol(), {transfer:[frame, transferredBuffer]}));
        const before = [frame.numberOfFrames, transferredBuffer.byteLength];
        const moved = structuredClone(frame, {transfer:[frame]});
        const closedClone = err(() => structuredClone(frame));
        const blocked = err(() => structuredClone(moved, {transfer:[moved, frame]}));
        const out = new Uint8Array(3);
        moved.copyTo(out, {planeIndex:0});
        cloned.a.close();
        [rejected, ...before, closedClone, blocked, moved.numberOfFrames, frame.numberOfFrames,
         cloned.a===cloned.b, cloned.a!==moved, out.join(',')].join('|')
    "#), "DataCloneError|3|2|DataCloneError|DataCloneError|3|0|true|true|4,8,12");
}

#[test]
fn audio_data_wire_message_preserves_pcm_identity_and_checks_recipient_and_storage() {
    let sender = env();
    let same = Env::with_engine("http://messaging.test/", sender.engine.clone());
    let other = Env::with_engine("http://messaging.test/", sender.engine.clone());
    let group = pyro_webapi::AgentClusterGroup::default();
    sender.page.set_window_agent_cluster(group, "http://messaging.test".into());
    same.page.set_window_agent_cluster(group, "http://messaging.test".into());

    sender.eval(r#"
        globalThis.sample = new AudioData({format:'u8', sampleRate:8000, numberOfFrames:2,
                       numberOfChannels:1, timestamp:7, data:new Uint8Array([31,42])})
    "#);
    let s = sender.realm.scope().unwrap();
    let value = s.eval("globalThis.audioGraph = {a:sample,b:sample}", None, 1).unwrap();
    let stored = pyro_webapi::serialize_for_storage(&s, value).err().expect("audio must not be stored");
    assert_eq!(stored.to_value(&s).as_object().unwrap().get_atom("name").unwrap().to_string().unwrap(), "DataCloneError");
    let options = s.eval("({transfer:[sample]})", None, 1).unwrap();
    let wire = pyro_webapi::serialize_message(&s, value, options).unwrap();
    assert_eq!(sender.eval("sample.numberOfFrames"), "0");
    // A resource can appear only in the transfer list. The destination still
    // deserializes its transfer record and the queue must count its PCM bytes.
    let list = s.eval(r#"globalThis.extra = new AudioData({format:'u8', sampleRate:8000,
        numberOfFrames:1024, numberOfChannels:1, timestamp:0, data:new Uint8Array(1024)}); [extra]"#, None, 1).unwrap();
    let unused = pyro_webapi::serialize_message(&s, s.number(1.), list).unwrap();
    assert!(unused.size() >= 1024);
    assert_eq!(sender.eval("extra.numberOfFrames"), "0");
    let rs = other.realm.scope().unwrap();
    for message in [&wire, &unused] {
        let rejected = pyro_webapi::deserialize_message(&rs, message).err().expect("different agent cluster");
        assert_eq!(rejected.to_value(&rs).as_object().unwrap().get_atom("name").unwrap().to_string().unwrap(), "DataCloneError");
    }
    let rs = same.realm.scope().unwrap();
    let received = pyro_webapi::deserialize_message(&rs, &wire).unwrap();
    rs.global().set_atom("receivedSample", received).unwrap();
    assert_eq!(same.eval(r#"
        const out = new Uint8Array(2);
        receivedSample.a.copyTo(out, {planeIndex:0});
        [receivedSample.a instanceof AudioData, receivedSample.a === receivedSample.b,
         receivedSample.a.timestamp, out.join(',')].join('|')
    "#), "true|true|7|31,42");
}

#[test]
fn wasm_module_wire_message_is_deliverable_only_within_its_agent_cluster() {
    let sender = env();
    let same = Env::with_engine("http://messaging.test/", sender.engine.clone());
    let other_origin = Env::with_engine("http://messaging.test/", sender.engine.clone());
    let other_group = Env::with_engine("http://messaging.test/", sender.engine.clone());
    let group = pyro_webapi::AgentClusterGroup::default();
    sender.page.set_window_agent_cluster(group, "http://messaging.test".into());
    same.page.set_window_agent_cluster(group, "http://messaging.test".into());
    other_origin.page.set_window_agent_cluster(group, "http://other.test".into());
    other_group.page.set_window_agent_cluster(pyro_webapi::AgentClusterGroup::default(), "http://messaging.test".into());

    sender.eval("globalThis.module = new WebAssembly.Module(new Uint8Array([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0]))");
    let s = sender.realm.scope().unwrap();
    // A module is never stored (history, IndexedDB, notifications).
    let value = s.eval("globalThis.moduleGraph = {m: module}", None, 1).unwrap();
    let stored = pyro_webapi::serialize_for_storage(&s, value).err().expect("a module must not be stored");
    assert_eq!(stored.to_value(&s).as_object().unwrap().get_atom("name").unwrap().to_string().unwrap(), "DataCloneError");
    let wire = pyro_webapi::serialize_message(&s, value, s.undefined()).unwrap();
    for receiver in [&other_origin, &other_group] {
        let rs = receiver.realm.scope().unwrap();
        let rejected = pyro_webapi::deserialize_message(&rs, &wire).err().expect("different agent cluster");
        assert_eq!(rejected.to_value(&rs).as_object().unwrap().get_atom("name").unwrap().to_string().unwrap(), "DataCloneError");
    }
    let rs = same.realm.scope().unwrap();
    let received = pyro_webapi::deserialize_message(&rs, &wire).unwrap();
    rs.global().set_atom("receivedGraph", received).unwrap();
    assert_eq!(same.eval("[receivedGraph.m instanceof WebAssembly.Module, receivedGraph.m !== globalThis.module].join('|')"), "true|true");
}

/// HTML "message port post message steps": a port whose document is no longer fully active (its frame navigated away,
/// or was removed) receives nothing, and posting to it neither throws nor fires `message`/`messageerror`.
#[test]
fn a_port_of_a_document_that_is_not_fully_active_gets_no_event_and_no_exception() {
    let env = env();
    env.eval(
        r#"globalThis.log = [];
          const {port1, port2} = new MessageChannel();
          port1.onmessage = (e) => log.push('m:' + e.data);
          port1.onmessageerror = () => log.push('err');
          globalThis.sender = port2;
          port2.postMessage('first');"#,
    );
    env.until("log.length >= 1");
    env.page.detach();
    assert_eq!(env.eval("(() => { try { sender.postMessage('second'); return 'ok'; } catch (e) { return e.name; } })()"), "ok");
    env.drain_for(std::time::Duration::from_millis(200));
    assert_eq!(env.eval("log.join()"), "m:first");
}

// ---- a document that is not fully active, and a closing worker ----
//
// Two documents on one engine and one context (so their channels meet), the second with hooks that queue its tasks (the
// bindings' test hooks run them at once) and answer `frame_detached` / `worker_closing` from flags the test flips: "the
// iframe was removed" is `frame_detached` true while `is_detached()` is still false, which is the state between the
// removing statement and the frame being drained.
use pyro_webapi::{NavigationRequest, PageHooks};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

struct FrameHooks {
    gone: Rc<Cell<bool>>,
    closing: Rc<Cell<bool>>,
    queue: Rc<RefCell<VecDeque<Box<dyn FnOnce()>>>>,
}
impl PageHooks for FrameHooks {
    fn post_task(&self, task: Box<dyn FnOnce()>) {
        self.queue.borrow_mut().push_back(task);
    }
    fn navigate(&self, _: NavigationRequest) {}
    fn frame_detached(&self) -> bool {
        self.gone.get()
    }
    fn worker_closing(&self) -> bool {
        self.closing.get()
    }
}

struct Pair {
    parent: Env,
    child: Env,
    gone: Rc<Cell<bool>>,
    closing: Rc<Cell<bool>>,
    queue: Rc<RefCell<VecDeque<Box<dyn FnOnce()>>>>,
}
impl Pair {
    fn new() -> Pair {
        let parent = env();
        let child = Env::with_engine("http://messaging.test/", parent.engine.clone());
        child.realm.set_exception_reporter(Some(pyro_webapi::lifecycle::report_exception));
        child.page.set_context_services(parent.page.context_services());
        let (gone, closing) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
        let queue: Rc<RefCell<VecDeque<Box<dyn FnOnce()>>>> = Rc::default();
        child.page.set_hooks(Some(Rc::new(FrameHooks { gone: gone.clone(), closing: closing.clone(), queue: queue.clone() })));
        for env in [&parent, &child] {
            env.eval("globalThis.log = []; globalThis.bc = new BroadcastChannel('pair'); bc.onmessage = (e) => log.push(String(e.data));");
        }
        Pair { parent, child, gone, closing, queue }
    }
    /// Runs the child's queued tasks (what the browser would run next for that document).
    fn run_child_tasks(&self) {
        loop {
            let task = self.queue.borrow_mut().pop_front();
            let Some(task) = task else { break };
            task();
        }
    }
}

#[test]
fn broadcast_channel_to_an_iframe_removed_in_the_same_task_gets_no_event() {
    let pair = Pair::new();
    // Wired: a message reaches the child while its frame is there.
    pair.parent.eval("bc.postMessage('before')");
    pair.run_child_tasks();
    assert_eq!(pair.child.eval("log.join()"), "before");
    // The frame leaves its page; `is_detached` is not set yet (the frame is drained after the task).
    pair.gone.set(true);
    assert!(!pair.child.page.is_detached() && !pair.child.page.is_fully_active());
    pair.parent.eval("bc.postMessage('after')");
    pair.run_child_tasks();
    assert_eq!(pair.child.eval("log.join()"), "before", "no event in the removed frame");
    // And what the removed frame posts reaches nobody.
    pair.child.eval("bc.postMessage('from-removed')");
    pair.run_child_tasks();
    assert_eq!(pair.parent.eval("log.join()"), "");
}

#[test]
fn a_broadcast_message_queued_before_the_frame_is_removed_is_dropped_when_it_runs() {
    let pair = Pair::new();
    pair.parent.eval("bc.postMessage('queued')");
    assert_eq!(pair.queue.borrow().len(), 1, "the delivery is a task of the child's document");
    pair.gone.set(true);
    // Running it neither throws nor fires.
    pair.run_child_tasks();
    assert_eq!(pair.child.eval("log.join()"), "");
    assert_eq!(pair.parent.eval("log.join()"), "");
}

#[test]
fn a_closing_workers_broadcast_channel_gets_no_event_but_its_message_port_still_does() {
    let pair = Pair::new();
    pair.child.eval(
        "globalThis.mc = new MessageChannel(); mc.port1.onmessage = (e) => log.push('port:' + e.data);",
    );
    pair.closing.set(true);
    pair.parent.eval("bc.postMessage('to-closing')");
    pair.run_child_tasks();
    pair.child.eval("bc.postMessage('from-closing')");
    pair.run_child_tasks();
    assert_eq!(pair.child.eval("log.join()"), "", "no broadcast into a closing worker");
    assert_eq!(pair.parent.eval("log.join()"), "", "no broadcast out of it");
    // The port of the same global keeps delivering (a service worker is stopped by the same flag and its ports answer).
    pair.child.eval("mc.port2.postMessage('still')");
    pair.run_child_tasks();
    assert_eq!(pair.child.eval("log.join()"), "port:still");
}

#[test]
fn a_transfer_to_a_document_that_is_not_fully_active_detaches_the_senders_buffer_and_holds_nothing() {
    let pair = Pair::new();
    pair.child.eval(
        r#"globalThis.mc = new MessageChannel(); globalThis.other = new MessageChannel();
           mc.port1.onmessage = () => log.push('delivered'); mc.port1.onmessageerror = () => log.push('error');
           globalThis.buf = new ArrayBuffer(1 << 20);"#,
    );
    pair.gone.set(true);
    assert_eq!(
        pair.child.eval(
            r#"(() => { try { mc.port2.postMessage({buf}, {transfer: [buf, other.port1]}); return 'ok'; } catch (e) { return e.name; } })()"#
        ),
        "ok",
        "no exception"
    );
    // The transfer still happened in the sender: the buffer is detached, the port is gone from it.
    assert_eq!(pair.child.eval("String(buf.byteLength)"), "0");
    assert_eq!(
        pair.child.eval("(() => { try { structuredClone(other.port1, {transfer: [other.port1]}); return 'ok'; } catch (e) { return e.name; } })()"),
        "DataCloneError"
    );
    // Nothing was queued for the document, and nothing arrives later.
    assert_eq!(pair.queue.borrow().len(), 0, "no delivery task is held for the inactive document");
    pair.run_child_tasks();
    assert_eq!(pair.child.eval("log.join()"), "");
}
