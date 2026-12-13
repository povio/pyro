// WebTransport and its stream, datagram and error classes (https://w3c.github.io/webtransport/), made on a realm's
// first use of one of them. The script evaluates to a function of the engine's helpers (webtransport.rs) that returns
// the module object: { WebTransport, ..., deliver, define }.
//
// The session lives on the network thread; the engine calls `deliver` from a task of this realm's event loop for each
// of its events, in order. Everything here is the API's bookkeeping over the realm's own ReadableStream and
// WritableStream (the same classes `streams.js` makes): which promises settle when, which streams error with what.
// Nothing here decides anything about trust: the URL, the scheme, the policy checks, the forbidden headers and the
// certificate hashes are Rust's (`connect` throws, or the session fails asynchronously).
(native => {
  'use strict';
  const { connect, open, write, finish, reset, stopReceive, pull, priority, sendDatagram, maxDatagramSize, stats,
    close, abort, closeReason, streamConstructors, accepted, acks, flush } = native;
  const exportKeying = native.exportKeyingMaterial;
  const apply = Reflect.apply;
  const define = Object.defineProperty;
  const getOwn = Object.getOwnPropertyDescriptor;
  const getProto = Object.getPrototypeOf;
  const ownKeys = Reflect.ownKeys;
  const toStringTag = Symbol.toStringTag;
  const iterator = Symbol.iterator;
  const U8 = Uint8Array;
  const DV = DataView;
  const P = Promise;
  const pThen = P.prototype.then;
  const pCatch = P.prototype.catch;
  const DOMEx = DOMException;
  const TE = TypeError;
  const RE = RangeError;
  const Str = String;
  const N = Number;
  const floor = Math.floor;
  const trunc = Math.trunc;
  const isFinite_ = Number.isFinite;
  const WM = WeakMap;
  const wmGet = WM.prototype.get;
  const wmSet = WM.prototype.set;
  const wmHas = WM.prototype.has;
  const now = () => performance.now();

  const [Readable, Writable, WritableWriter] = streamConstructors();

  function S(v) {
    if (typeof v === 'symbol') throw new TE('Cannot convert a Symbol value to a string');
    return Str(v);
  }
  function isObject(v) { return v !== null && (typeof v === 'object' || typeof v === 'function'); }
  function noop() {}
  // WebIDL USVString: lone surrogates become U+FFFD.
  function usv(v) {
    const text = S(v);
    return typeof text.toWellFormed === 'function' ? apply(text.toWellFormed, text, []) : text;
  }
  // WebIDL `unsigned long` (modulo 2^32).
  function toULong(v) {
    let x = N(v);
    if (!isFinite_(x)) return 0;
    x = trunc(x) % 4294967296;
    return x < 0 ? x + 4294967296 : x;
  }
  // `incomingMaxBufferedDatagrams` / `outgoingMaxBufferedDatagrams`: an `unsigned long` of at least 1; the getter reports
  // the value that was set (up to 2^32 - 1, as Chrome does), but the queues hold at most 65,536 datagrams: they are in the
  // page's own heap, and a value of 2^32 - 1 would let a server's flood of datagrams grow one by gigabytes.
  const MAX_BUFFERED_DATAGRAMS = 65536;
  function bufferedValue(v) {
    const n = toULong(v);
    return n < 1 ? 1 : n;
  }
  // WebIDL `[Clamp] unsigned long` (round half to even).
  function clampULong(v) {
    let x = N(v);
    if (x !== x) return 0;
    if (x <= 0) return 0;
    if (x >= 4294967295) return 4294967295;
    const f = floor(x);
    const diff = x - f;
    if (diff > 0.5) return f + 1;
    if (diff < 0.5) return f;
    return f % 2 === 0 ? f : f + 1;
  }
  // WebIDL `[EnforceRange] unsigned short`.
  function enforceUShort(v) {
    const x = N(v);
    if (!isFinite_(x)) throw new TE('Value is not of type unsigned short');
    const t = trunc(x);
    if (t < 0 || t > 65535) throw new TE('Value is outside the unsigned short range');
    return t === 0 ? 0 : t;
  }
  // WebIDL `long long` for sendOrder: an integer Number.
  function toLongLong(v) {
    const x = N(v);
    if (!isFinite_(x)) return 0;
    return trunc(x) || 0;
  }

  function deferred() {
    let resolve, reject;
    const promise = new P((ok, fail) => { resolve = ok; reject = fail; });
    return { promise, resolve, reject };
  }
  // A promise that rejects without being observed must not report an unhandled rejection (the spec sets
  // [[PromiseIsHandled]] on `ready` and `closed` of a failed transport).
  function handled(d) { apply(pCatch, d.promise, [noop]); return d; }

  // A BufferSource that is not backed by a SharedArrayBuffer or a resizable ArrayBuffer (neither is [AllowShared] or
  // [AllowResizable] in WebIDL): the bytes' view, or a TypeError.
  let checker;
  function makeChecker() {
    const typedProto = getProto(U8.prototype);
    const viewBuffer = getOwn(typedProto, 'buffer').get;
    const dataViewBuffer = getOwn(DV.prototype, 'buffer').get;
    const isView = ArrayBuffer.isView;
    const byteLength = getOwn(ArrayBuffer.prototype, 'byteLength').get;
    const resizable = getOwn(ArrayBuffer.prototype, 'resizable')?.get;
    return chunk => {
      let buffer = chunk;
      if (isView(chunk)) {
        try { buffer = apply(viewBuffer, chunk, []); } catch (_) { buffer = apply(dataViewBuffer, chunk, []); }
      }
      // ArrayBuffer.prototype.byteLength throws for anything else, including a SharedArrayBuffer.
      try { apply(byteLength, buffer, []); } catch (_) { return false; }
      if (resizable && apply(resizable, buffer, [])) return false;
      return true;
    };
  }
  // A copy of a BufferSource's bytes.
  function copyBytes(v) {
    return ArrayBuffer.isView(v) ? new U8(new U8(v.buffer, v.byteOffset, v.byteLength)) : new U8(new U8(v));
  }
  function isBufferSource(v) { return isObject(v) && (checker ??= makeChecker())(v); }

  // WebTransportError ------------------------------------------------------------------------------------------------

  class WebTransportError extends DOMEx {
    #source;
    #code;
    constructor(messageOrOptions = undefined, maybeOptions = undefined) {
      let text = '';
      let options;
      if (isObject(messageOrOptions) && maybeOptions === undefined) {
        options = messageOrOptions;
        if (options.message !== undefined) text = S(options.message);
      } else {
        text = messageOrOptions === undefined ? '' : S(messageOrOptions);
        options = maybeOptions;
        if (options !== undefined && options !== null && !isObject(options)) throw new TE('Expected a dictionary');
      }
      const source = options?.source === undefined ? 'stream' : S(options.source);
      if (source !== 'stream' && source !== 'session') throw new TE(`'${source}' is not a valid WebTransportErrorSource`);
      const rawCode = options?.streamErrorCode;
      super(text, 'WebTransportError');
      this.#source = source;
      this.#code = rawCode === undefined || rawCode === null ? null : clampULong(rawCode);
    }
    get source() { if (!isObject(this) || !(#source in this)) throw new TE('Illegal invocation'); return this.#source; }
    get streamErrorCode() { if (!isObject(this) || !(#source in this)) throw new TE('Illegal invocation'); return this.#code; }
  }
  function sessionError(message) { return new WebTransportError(message, { source: 'session' }); }
  function streamError(message, code) { return new WebTransportError(message, { source: 'stream', streamErrorCode: code }); }
  // The code a stream is aborted or cancelled with: the reason's streamErrorCode, else 0 (clamped by the engine).
  function codeOf(reason) {
    if (reason instanceof WebTransportError) {
      const code = reason.streamErrorCode;
      if (code !== null) return code;
    }
    return 0;
  }

  const CREATE = Symbol('create');
  const TRANSPORTS = new WM();   // WebTransport -> state
  const SENDS = new WM();        // WebTransportSendStream -> state
  const RECVS = new WM();        // WebTransportReceiveStream -> state
  const GROUPS = new WM();       // WebTransportSendGroup -> transport state
  const DATAGRAMS = new WM();    // WebTransportDatagramDuplexStream -> transport state
  const WRITABLES = new WM();    // WebTransportDatagramsWritable -> its state
  const BIDIS = new WM();        // WebTransportBidirectionalStream -> [readable, writable]
  const GROUP_STATS = new WM();  // WebTransportSendGroup -> { live: Set of send states, done: totals of finished ones }

  function illegal() { return new TE('Illegal constructor'); }

  // Send streams -----------------------------------------------------------------------------------------------------

  const WRITER_TAG = Symbol('wtWriter');
  class WebTransportWriter extends WritableWriter {
    constructor(token, stream) {
      if (token !== CREATE) throw illegal();
      super(stream);
      this[WRITER_TAG] = true;
    }
    atomicWrite(chunk = undefined) {
      if (!isObject(this) || !this[WRITER_TAG]) return P.reject(new TE('Illegal invocation'));
      return this.write(chunk);
    }
    commit() {
      if (!isObject(this) || !this[WRITER_TAG]) throw new TE('Illegal invocation');
    }
  }

  class WebTransportSendStream extends Writable {
    constructor(token, sink, strategy) {
      if (token !== CREATE) throw illegal();
      super(sink, strategy);
    }
    get sendGroup() { return sendOf(this).group; }
    set sendGroup(value) {
      const st = sendOf(this);
      if (value !== null && value !== undefined) {
        if (!GROUPS.has(value) || apply(wmGet, GROUPS, [value]) !== st.t) throw new DOMEx('The send group belongs to another transport.', 'InvalidStateError');
        joinGroup(st, value);
      } else joinGroup(st, null);
    }
    get sendOrder() { return sendOf(this).order; }
    set sendOrder(value) {
      const st = sendOf(this);
      st.order = toLongLong(value);
      if (st.t.state === 'connected') priority(st.t.key, st.id, st.order);
    }
    getStats() {
      let st;
      try { st = sendOf(this); } catch (e) { return P.reject(e); }
      return P.resolve(sendStats(st));
    }
    getWriter() {
      sendOf(this);
      return new WebTransportWriter(CREATE, this);
    }
  }
  function sendOf(stream) {
    const st = isObject(stream) ? apply(wmGet, SENDS, [stream]) : undefined;
    if (!st) throw new TE('Illegal invocation');
    return st;
  }

  // The writable half of internal stream `id` (a send stream of a unidirectional or bidirectional stream).
  function createSendStream(t, id, group, order) {
    const st = { t, id, group: null, order, written: 0, accepted: 0, acked: 0, unacked: [], final: null, controller: null, pending: null, errored: false, done: false };
    if (group) joinGroup(st, group);
    const sink = {
      start(controller) {
        st.controller = controller;
        // Spec: when the stream's abort signal fires while an operation is pending, that operation rejects with the
        // abort reason once the stream's own abort has been run.
        controller.signal.addEventListener('abort', () => {
          const pending = st.pending;
          if (!pending) return;
          st.pending = null;
          finishSend(st);
          if (t.state === 'connected') reset(t.key, id, codeOf(controller.signal.reason));
          pending.reject(controller.signal.reason);
        });
      },
      write(chunk) {
        if (!isBufferSource(chunk)) throw new TE('Failed to execute \'write\' on \'WebTransportSendStream\': the chunk is not a BufferSource.');
        if (st.errored) throw st.errored;
        const bytes = chunk.byteLength;
        if (bytes === 0) return undefined;
        const pending = deferred();
        st.pending = pending;
        write(t.key, id, chunk);
        st.written += bytes;
        return pending.promise;
      },
      close() {
        if (st.errored) throw st.errored;
        const pending = deferred();
        st.pending = pending;
        st.closing = true;
        finish(t.key, id);
        return pending.promise;
      },
      abort(reason) {
        finishSend(st);
        st.pending = null;
        if (t.state === 'connected' && !st.errored) reset(t.key, id, codeOf(reason));
        return undefined;
      },
    };
    const stream = new WebTransportSendStream(CREATE, sink, undefined);
    apply(wmSet, SENDS, [stream, st]);
    t.sendStreams.set(id, st);
    return stream;
  }
  function finishSend(st) {
    st.done = true;
    st.t.sendStreams.delete(st.id);
    finalizeSend(st);
  }
  // Send-stream counters. `bytesWritten`: bytes the page wrote; `bytesSent`: bytes QUIC accepted for sending;
  // `bytesAcknowledged`: bytes the peer has acknowledged. QUIC reports acknowledgements per connection, not per stream
  // (quinn has no per-stream figure), so a chunk counts as acknowledged once the peer has sent an ACK frame after the
  // chunk was accepted and a round trip has passed; a stream whose FIN was acknowledged has everything acknowledged.
  function refreshAcked(st) {
    if (st.unacked.length === 0) return;
    const t = st.t;
    const snap = t.state === 'connected' || t.state === 'draining' ? stats(t.key) : undefined;
    if (!snap) return;
    const at = now();
    while (st.unacked.length > 0) {
      const e = st.unacked[0];
      if (snap.acks > e.mark && at - e.time >= snap.smoothedRtt) { st.acked += e.n; st.unacked.shift(); } else break;
    }
  }
  function sendStats(st) {
    if (st.final) return { bytesWritten: st.final.bytesWritten, bytesSent: st.final.bytesSent, bytesAcknowledged: st.final.bytesAcknowledged };
    refreshAcked(st);
    return { bytesWritten: st.written, bytesSent: st.accepted, bytesAcknowledged: st.acked };
  }
  // The stream is over: its counters stop (they stay readable) and roll into its send group's totals.
  function finalizeSend(st) {
    if (st.final) return;
    const final = sendStats(st);
    st.final = final;
    st.unacked.length = 0;
    if (st.group) {
      const g = apply(wmGet, GROUP_STATS, [st.group]);
      g.live.delete(st);
      g.done.bytesWritten += final.bytesWritten;
      g.done.bytesSent += final.bytesSent;
      g.done.bytesAcknowledged += final.bytesAcknowledged;
    }
  }
  function joinGroup(st, group) {
    if (st.group === group) return;
    // A finished stream's totals were already counted (or not) with the group it had.
    if (st.group && !st.final) apply(wmGet, GROUP_STATS, [st.group]).live.delete(st);
    st.group = group;
    if (group && !st.final) apply(wmGet, GROUP_STATS, [group]).live.add(st);
  }

  // Receive streams ---------------------------------------------------------------------------------------------------

  class WebTransportReceiveStream extends Readable {
    constructor(token, source, strategy) {
      if (token !== CREATE) throw illegal();
      super(source, strategy);
    }
    getStats() {
      let st;
      try { st = recvOf(this); } catch (e) { return P.reject(e); }
      return P.resolve({ bytesReceived: st.received, bytesRead: st.read });
    }
  }
  function recvOf(stream) {
    const st = isObject(stream) ? apply(wmGet, RECVS, [stream]) : undefined;
    if (!st) throw new TE('Illegal invocation');
    return st;
  }

  function createReceiveStream(t, id) {
    const st = { t, id, chunks: [], controller: null, waiting: null, requested: false, ended: false, done: false, received: 0, read: 0 };
    const source = {
      type: 'bytes',
      start(controller) { st.controller = controller; },
      // The spec's "pull bytes": one read request of the stream is served by the bytes that arrive next, written
      // into the read's own view when it is a BYOB read. Bytes that do not fit stay for the next read.
      pull(controller) {
        if (st.chunks.length > 0) { serve(st); return undefined; }
        if (st.ended) { endRecv(st); return undefined; }
        if (!st.requested) {
          st.requested = true;
          const request = controller.byobRequest;
          pull(t.key, id, request ? request.view.byteLength : 0);
        }
        st.waiting = deferred();
        return st.waiting.promise;
      },
      cancel(reason) {
        finishRecv(st);
        if (t.state === 'connected') stopReceive(t.key, id, codeOf(reason));
        return undefined;
      },
    };
    const stream = new WebTransportReceiveStream(CREATE, source, { highWaterMark: 0 });
    apply(wmSet, RECVS, [stream, st]);
    t.recvStreams.set(id, st);
    st.stream = stream;
    return stream;
  }
  function finishRecv(st) {
    st.done = true;
    st.chunks.length = 0;
    st.t.recvStreams.delete(st.id);
    wake(st);
  }
  function wake(st) {
    const waiting = st.waiting;
    if (waiting) { st.waiting = null; waiting.resolve(); }
  }
  // Hands the oldest received chunk to the stream's pending read.
  function serve(st) {
    const c = st.controller;
    const chunk = st.chunks[0];
    const request = c.byobRequest;
    try {
      if (request) {
        const view = request.view;
        const n = chunk.byteLength < view.byteLength ? chunk.byteLength : view.byteLength;
        new U8(view.buffer, view.byteOffset, n).set(n === chunk.byteLength ? chunk : chunk.subarray(0, n));
        if (n === chunk.byteLength) st.chunks.shift(); else st.chunks[0] = chunk.subarray(n);
        st.read += n;
        request.respond(n);
      } else {
        st.chunks.shift();
        st.read += chunk.byteLength;
        c.enqueue(chunk);
      }
    } catch (_) { /* the stream was cancelled or errored meanwhile */ }
    if (st.chunks.length === 0 && st.ended) endRecv(st);
  }
  function endRecv(st) {
    if (st.done) return;
    st.done = true;
    st.t.recvStreams.delete(st.id);
    try {
      st.controller.close();
      const request = st.controller.byobRequest;
      if (request) request.respond(0);
    } catch (_) { /* already closed or errored */ }
    wake(st);
  }
  function errorRecv(st, error) {
    if (st.done) return;
    st.done = true;
    st.chunks.length = 0;
    st.t.recvStreams.delete(st.id);
    try { st.controller.error(error); } catch (_) { /* already errored */ }
    wake(st);
  }

  // Bidirectional streams --------------------------------------------------------------------------------------------

  class WebTransportBidirectionalStream {
    constructor(token, readable, writable) {
      if (token !== CREATE) throw illegal();
      apply(wmSet, BIDIS, [this, [readable, writable]]);
    }
    get readable() { return bidiOf(this)[0]; }
    get writable() { return bidiOf(this)[1]; }
  }
  function bidiOf(o) {
    const pair = isObject(o) ? apply(wmGet, BIDIS, [o]) : undefined;
    if (!pair) throw new TE('Illegal invocation');
    return pair;
  }

  class WebTransportSendGroup {
    constructor(token, t) {
      if (token !== CREATE) throw illegal();
      apply(wmSet, GROUPS, [this, t]);
      apply(wmSet, GROUP_STATS, [this, { live: new Set(), done: { bytesWritten: 0, bytesSent: 0, bytesAcknowledged: 0 } }]);
    }
    getStats() {
      if (!isObject(this) || !apply(wmHas, GROUPS, [this])) return P.reject(new TE('Illegal invocation'));
      const g = apply(wmGet, GROUP_STATS, [this]);
      let { bytesWritten, bytesSent, bytesAcknowledged } = g.done;
      for (const st of g.live) {
        const s = sendStats(st);
        bytesWritten += s.bytesWritten;
        bytesSent += s.bytesSent;
        bytesAcknowledged += s.bytesAcknowledged;
      }
      return P.resolve({ bytesWritten, bytesSent, bytesAcknowledged });
    }
  }

  // Datagrams --------------------------------------------------------------------------------------------------------

  class WebTransportDatagramsWritable extends Writable {
    constructor(token, sink, strategy) {
      if (token !== CREATE) throw illegal();
      super(sink, strategy);
    }
    get sendGroup() { return writableOf(this).group; }
    set sendGroup(value) {
      const st = writableOf(this);
      if (value !== null && value !== undefined) {
        if (!GROUPS.has(value) || apply(wmGet, GROUPS, [value]) !== st.t) throw new DOMEx('The send group belongs to another transport.', 'InvalidStateError');
        st.group = value;
      } else st.group = null;
    }
    get sendOrder() { return writableOf(this).order; }
    set sendOrder(value) { writableOf(this).order = toLongLong(value); }
  }
  function writableOf(o) {
    const st = isObject(o) ? apply(wmGet, WRITABLES, [o]) : undefined;
    if (!st) throw new TE('Illegal invocation');
    return st;
  }

  // The incoming side: a queue of (bytes, time) with the spec's two limits, read by pullDatagrams.
  function pullDatagrams(t) {
    const d = t.datagrams;
    trimIncoming(t);
    if (d.queue.length === 0) {
      if (!d.waiting) d.waiting = deferred();
      return d.waiting.promise;
    }
    const entry = d.queue[0];
    const c = d.controller;
    if (d.bytes) {
      const request = c.byobRequest;
      if (request) {
        if (entry.bytes.byteLength === 0) { d.queue.shift(); return pullDatagrams(t); }
        const view = request.view;
        if (view.byteLength < entry.bytes.byteLength) return P.reject(new RE('The view is too small for the datagram.'));
        if (view.BYTES_PER_ELEMENT !== 1) return P.reject(new TE('The view must have one-byte elements.'));
        d.queue.shift();
        new U8(view.buffer, view.byteOffset, entry.bytes.byteLength).set(entry.bytes);
        request.respond(entry.bytes.byteLength);
        return P.resolve();
      }
    }
    d.queue.shift();
    if (entry.bytes.byteLength === 0 && d.bytes) return pullDatagrams(t);
    c.enqueue(entry.bytes);
    return P.resolve();
  }
  function trimIncoming(t) {
    const d = t.datagrams;
    const over = d.queue.length - d.incomingMax;
    if (over > 0) { d.queue.splice(0, over); d.stats.droppedIncoming += over; }
    const age = d.incomingAge === null ? 60000 : d.incomingAge;
    const cutoff = now() - age;
    let expired = 0;
    while (expired < d.queue.length && d.queue[expired].time < cutoff) expired++;
    if (expired > 0) { d.queue.splice(0, expired); d.stats.expiredIncoming += expired; }
  }

  class WebTransportDatagramDuplexStream {
    constructor(token, t) {
      if (token !== CREATE) throw illegal();
      apply(wmSet, DATAGRAMS, [this, t]);
    }
    createWritable(options = undefined) {
      const t = datagramsOf(this);
      if (options !== undefined && options !== null && !isObject(options)) throw new TE('Expected a dictionary');
      const group = options?.sendGroup ?? null;
      if (group !== null && (!GROUPS.has(group) || apply(wmGet, GROUPS, [group]) !== t)) throw new TE('The send group belongs to another transport.');
      if (t.state === 'closed' || t.state === 'failed') throw new DOMEx('The transport is closed.', 'InvalidStateError');
      const st = { t, group, order: options?.sendOrder === undefined ? 0 : toLongLong(options.sendOrder), controller: null };
      const sink = {
        start(controller) { st.controller = controller; },
        write(chunk) {
          if (!isBufferSource(chunk)) throw new TE('The chunk is not a BufferSource.');
          const bytes = chunk.byteLength;
          if (bytes > datagramSize(t)) return undefined;
          if (t.state !== 'connecting' && t.state !== 'connected' && t.state !== 'draining') return undefined;
          // Spec "writeDatagrams": the datagram joins the outgoing queue, which a task of its own sends (at once when the
          // session is up, else when it comes up); the write settles now while the queue has room below
          // outgoingMaxBufferedDatagrams, else when the datagram has left the queue.
          const d = t.datagrams;
          const copy = new U8(bytes);
          copy.set(new U8(chunk.buffer ?? chunk, chunk.byteOffset ?? 0, bytes));
          const entry = { bytes: copy, time: now(), resolve: null };
          d.outgoing.push(entry);
          let result;
          if (d.outgoing.length < d.outgoingMax) result = undefined;
          else {
            const pending = deferred();
            entry.resolve = pending.resolve;
            result = pending.promise;
          }
          while (d.outgoing.length > d.outgoingMax) {
            const dropped = d.outgoing.shift();
            d.stats.expiredOutgoing++;
            if (dropped.resolve) dropped.resolve();
          }
          if (t.state !== 'connecting' && !d.flushing) { d.flushing = true; flush(t.key); }
          return result;
        },
      };
      const writable = new WebTransportDatagramsWritable(CREATE, sink, undefined);
      apply(wmSet, WRITABLES, [writable, st]);
      t.datagrams.writables.add(writable);
      return writable;
    }
    get readable() { return datagramsOf(this).datagrams.readable; }
    get maxDatagramSize() { return datagramSize(datagramsOf(this)); }
    get incomingMaxAge() { return datagramsOf(this).datagrams.incomingAge; }
    set incomingMaxAge(value) {
      const d = datagramsOf(this).datagrams;
      const v = value === null || value === undefined ? null : N(value);
      if (v !== null && (v < 0 || v !== v)) throw new RE('incomingMaxAge must not be negative or NaN.');
      d.incomingAge = v === 0 ? null : v;
    }
    get outgoingMaxAge() { return datagramsOf(this).datagrams.outgoingAge; }
    set outgoingMaxAge(value) {
      const d = datagramsOf(this).datagrams;
      const v = value === null || value === undefined ? null : N(value);
      if (v !== null && (v < 0 || v !== v)) throw new RE('outgoingMaxAge must not be negative or NaN.');
      d.outgoingAge = v === 0 ? null : v;
    }
    get incomingMaxBufferedDatagrams() { return datagramsOf(this).datagrams.incomingSet; }
    set incomingMaxBufferedDatagrams(value) {
      const d = datagramsOf(this).datagrams;
      d.incomingSet = bufferedValue(value);
      d.incomingMax = d.incomingSet > MAX_BUFFERED_DATAGRAMS ? MAX_BUFFERED_DATAGRAMS : d.incomingSet;
    }
    get outgoingMaxBufferedDatagrams() { return datagramsOf(this).datagrams.outgoingSet; }
    set outgoingMaxBufferedDatagrams(value) {
      const d = datagramsOf(this).datagrams;
      d.outgoingSet = bufferedValue(value);
      d.outgoingMax = d.outgoingSet > MAX_BUFFERED_DATAGRAMS ? MAX_BUFFERED_DATAGRAMS : d.outgoingSet;
    }
  }
  function datagramsOf(o) {
    const t = isObject(o) ? apply(wmGet, DATAGRAMS, [o]) : undefined;
    if (!t) throw new TE('Illegal invocation');
    return t;
  }
  // The outgoing datagram queue's turn (a task of the session): the datagrams still young enough are sent, every write
  // waiting on the queue settles.
  function flushOutgoing(t) {
    const d = t.datagrams;
    d.flushing = false;
    if (t.state !== 'connected' && t.state !== 'draining') return;
    const queue = d.outgoing;
    d.outgoing = [];
    const cutoff = d.outgoingAge === null ? -Infinity : now() - d.outgoingAge;
    for (const entry of queue) {
      if (entry.time < cutoff) d.stats.expiredOutgoing++;
      else sendDatagram(t.key, entry.bytes);
      if (entry.resolve) entry.resolve();
    }
  }
  // Initial value before a connection: a conservative single-packet payload.
  function datagramSize(t) {
    if (t.state === 'connected' || t.state === 'draining') {
      const n = maxDatagramSize(t.key);
      if (n >= 0) return n;
    }
    return 1000;
  }

  // WebTransport -----------------------------------------------------------------------------------------------------

  const CONGESTION = ['default', 'throughput', 'low-latency'];

  // The WebTransportOptions dictionary, converted in WebIDL's (alphabetical) member order, for the engine.
  function convertOptions(options) {
    if (options !== undefined && options !== null && !isObject(options)) throw new TE('The options are not a dictionary.');
    const o = options ?? {};
    const out = { allowPooling: !!o.allowPooling };
    const wantBidi = o.anticipatedConcurrentIncomingBidirectionalStreams;
    const wantUni = o.anticipatedConcurrentIncomingUnidirectionalStreams;
    out.anticipatedBidi = wantBidi === undefined || wantBidi === null ? null : enforceUShort(wantBidi);
    out.anticipatedUni = wantUni === undefined || wantUni === null ? null : enforceUShort(wantUni);
    const congestion = o.congestionControl === undefined ? 'default' : S(o.congestionControl);
    if (!CONGESTION.includes(congestion)) throw new TE(`'${congestion}' is not a valid WebTransportCongestionControl`);
    out.congestionControl = congestion;
    const readableType = o.datagramsReadableType;
    if (readableType !== undefined && S(readableType) !== 'bytes') throw new TE(`'${S(readableType)}' is not a valid ReadableStreamType`);
    out.bytes = readableType !== undefined;
    out.headers = o.headers;
    const protocols = [];
    if (o.protocols !== undefined) {
      if (!isObject(o.protocols) || typeof o.protocols[iterator] !== 'function') throw new TE('protocols is not a sequence.');
      for (const p of o.protocols) protocols[protocols.length] = S(p);
    }
    out.protocols = protocols;
    out.requireUnreliable = !!o.requireUnreliable;
    const hashes = [];
    if (o.serverCertificateHashes !== undefined) {
      if (!isObject(o.serverCertificateHashes) || typeof o.serverCertificateHashes[iterator] !== 'function') throw new TE('serverCertificateHashes is not a sequence.');
      for (const h of o.serverCertificateHashes) {
        if (!isObject(h)) throw new TE('A WebTransportHash is not a dictionary.');
        if (h.algorithm === undefined) throw new TE("A WebTransportHash needs an 'algorithm'.");
        const algorithm = S(h.algorithm);
        if (h.value === undefined) throw new TE("A WebTransportHash needs a 'value'.");
        if (!isBufferSource(h.value)) throw new TE("A WebTransportHash 'value' must be a BufferSource that is not shared or resizable.");
        hashes[hashes.length] = { algorithm, value: h.value };
      }
    }
    out.hashes = hashes;
    return out;
  }

  class WebTransport {
    constructor(url, options = undefined) {
      if (arguments.length < 1) throw new TE("Failed to construct 'WebTransport': 1 argument required, but only 0 present.");
      const href = usv(url);
      const dict = convertOptions(options);
      const t = {
        wt: undefined, key: 0, url: '', state: 'connecting', reliability: 'pending', protocol: '', headers: null,
        congestion: 'default', anticipatedUni: dict.anticipatedUni, anticipatedBidi: dict.anticipatedBidi,
        ready: handled(deferred()), closed: handled(deferred()), draining: deferred(),
        sendStreams: new Map(), recvStreams: new Map(), opens: new Map(), nextId: 1,
        incomingBidi: { queue: [], waiting: null, controller: null }, incomingUni: { queue: [], waiting: null, controller: null },
        incomingBidiStream: undefined, incomingUniStream: undefined, datagrams: undefined, datagramsObject: undefined, statsWaiters: [],
        lastStats: undefined,
      };
      const result = connect(this, href, dict);
      t.key = result[0];
      t.url = result[1];
      t.wt = this;
      t.incomingBidiStream = new Readable({
        start(controller) { t.incomingBidi.controller = controller; },
        pull() { return pullIncoming(t, t.incomingBidi); },
      }, { highWaterMark: 0 });
      t.incomingUniStream = new Readable({
        start(controller) { t.incomingUni.controller = controller; },
        pull() { return pullIncoming(t, t.incomingUni); },
      }, { highWaterMark: 0 });
      const d = {
        queue: [], waiting: null, controller: null, bytes: dict.bytes, readable: undefined, writables: new Set(), outgoing: [], flushing: false,
        incomingAge: null, outgoingAge: null, incomingMax: 100, outgoingMax: 100, incomingSet: 100, outgoingSet: 100,
        stats: { droppedIncoming: 0, expiredIncoming: 0, expiredOutgoing: 0 },
      };
      t.datagrams = d;
      const source = {
        start(controller) { d.controller = controller; },
        pull() { return pullDatagrams(t); },
      };
      if (dict.bytes) source.type = 'bytes';
      d.readable = new Readable(source, { highWaterMark: 0 });
      t.datagramsObject = new WebTransportDatagramDuplexStream(CREATE, t);
      apply(wmSet, TRANSPORTS, [this, t]);
    }

    get ready() { try { return transportOf(this).ready.promise; } catch (e) { return P.reject(e); } }
    get closed() { try { return transportOf(this).closed.promise; } catch (e) { return P.reject(e); } }
    get draining() { try { return transportOf(this).draining.promise; } catch (e) { return P.reject(e); } }
    get reliability() { return transportOf(this).reliability; }
    get congestionControl() { return transportOf(this).congestion; }
    get anticipatedConcurrentIncomingUnidirectionalStreams() { return transportOf(this).anticipatedUni; }
    set anticipatedConcurrentIncomingUnidirectionalStreams(v) {
      const t = transportOf(this);
      t.anticipatedUni = v === null || v === undefined ? null : enforceUShort(v);
    }
    get anticipatedConcurrentIncomingBidirectionalStreams() { return transportOf(this).anticipatedBidi; }
    set anticipatedConcurrentIncomingBidirectionalStreams(v) {
      const t = transportOf(this);
      t.anticipatedBidi = v === null || v === undefined ? null : enforceUShort(v);
    }
    get responseHeaders() { return transportOf(this).headers; }
    get protocol() { return transportOf(this).protocol; }
    get datagrams() { return transportOf(this).datagramsObject; }
    get incomingBidirectionalStreams() { return transportOf(this).incomingBidiStream; }
    get incomingUnidirectionalStreams() { return transportOf(this).incomingUniStream; }
    static get supportsReliableOnly() { return false; }

    close(closeInfo = undefined) {
      const t = transportOf(this);
      if (closeInfo !== undefined && closeInfo !== null && !isObject(closeInfo)) throw new TE('The close info is not a dictionary.');
      const info = {
        closeCode: closeInfo?.closeCode === undefined ? 0 : toULong(closeInfo.closeCode),
        reason: closeInfo?.reason === undefined ? '' : usv(closeInfo.reason),
      };
      if (t.state === 'closed' || t.state === 'failed') return;
      if (t.state === 'connecting') {
        abort(t.key);
        cleanup(t, sessionError('The WebTransport was closed before it connected.'), undefined);
        return;
      }
      close(t.key, info.closeCode, closeReason(info.reason));
      cleanup(t, new DOMEx('The WebTransport was closed.', 'AbortError'), info);
    }

    getStats() {
      let t;
      try { t = transportOf(this); } catch (e) { return P.reject(e); }
      if (t.state === 'failed') return P.reject(new DOMEx('The transport failed.', 'InvalidStateError'));
      const p = deferred();
      t.statsWaiters.push(p);
      if (t.state !== 'connecting') settleStats(t);
      return p.promise;
    }

    exportKeyingMaterial(label, context, outputLength) {
      let t;
      try { t = transportOf(this); } catch (e) { return P.reject(e); }
      if (arguments.length < 3) {
        return P.reject(new TE(`Failed to execute 'exportKeyingMaterial' on 'WebTransport': 3 arguments required, but only ${arguments.length} present.`));
      }
      if (!isBufferSource(label) || !isBufferSource(context)) {
        return P.reject(new TE("Failed to execute 'exportKeyingMaterial' on 'WebTransport': parameter is not of type 'BufferSource'."));
      }
      const len = toULong(outputLength);
      if (len === 0 || len > 4096) return P.reject(new RE('The output length must be from 1 to 4096 bytes.'));
      if (label.byteLength > 255 || context.byteLength > 255) {
        return P.reject(new RE('The label and the context must be at most 255 bytes long.'));
      }
      if (t.state === 'closed' || t.state === 'failed') {
        return P.reject(new DOMEx('The WebTransport is closed.', 'InvalidStateError'));
      }
      // The inputs are copied now: the page may change the buffers while the session is still connecting.
      const labelBytes = copyBytes(label);
      const contextBytes = copyBytes(context);
      const derive = () => {
        const out = t.state === 'connected' || t.state === 'draining' ? exportKeying(t.key, labelBytes, contextBytes, len) : undefined;
        if (!out) throw new DOMEx('The WebTransport is closed.', 'InvalidStateError');
        return out;
      };
      if (t.state === 'connecting') return apply(pThen, t.ready.promise, [derive]);
      try { return P.resolve(derive()); } catch (e) { return P.reject(e); }
    }

    createBidirectionalStream(options = undefined) { return createOutgoing(this, true, options); }
    createUnidirectionalStream(options = undefined) { return createOutgoing(this, false, options); }

    createSendGroup() {
      const t = transportOf(this);
      if (t.state === 'closed' || t.state === 'failed') throw new DOMEx('The transport is closed.', 'InvalidStateError');
      return new WebTransportSendGroup(CREATE, t);
    }
  }
  function transportOf(wt) {
    const t = isObject(wt) ? apply(wmGet, TRANSPORTS, [wt]) : undefined;
    if (!t) throw new TE('Illegal invocation');
    return t;
  }

  function settleStats(t) {
    const waiters = t.statsWaiters;
    t.statsWaiters = [];
    if (t.state === 'failed') {
      for (const w of waiters) w.reject(new DOMEx('The transport failed.', 'InvalidStateError'));
      return;
    }
    // A closed session reports the numbers it had when it ended.
    const live = t.state === 'connected' || t.state === 'draining' ? stats(t.key) : undefined;
    if (live) t.lastStats = live;
    const snapshot = live ?? t.lastStats;
    for (const w of waiters) {
      const s = snapshot ?? {};
      w.resolve({
        bytesSent: s.bytesSent ?? 0, packetsSent: s.packetsSent ?? 0, packetsLost: s.packetsLost ?? 0,
        bytesReceived: s.bytesReceived ?? 0, smoothedRtt: s.smoothedRtt ?? 0, minRtt: s.minRtt ?? 0,
        estimatedSendRate: null,
        datagrams: {
          droppedIncoming: t.datagrams.stats.droppedIncoming, expiredIncoming: t.datagrams.stats.expiredIncoming,
          expiredOutgoing: t.datagrams.stats.expiredOutgoing,
        },
      });
    }
  }

  // pullBidirectionalStream / pullUnidirectionalStream: wait for the session, then for the next incoming stream.
  function pullIncoming(t, side) {
    if (t.state === 'connecting') {
      return apply(pThen, t.ready.promise, [() => pullIncoming(t, side)]);
    }
    if (t.state !== 'connected' && t.state !== 'draining') return P.reject(new DOMEx('The transport is not connected.', 'InvalidStateError'));
    if (side.queue.length > 0) {
      const next = side.queue.shift();
      // The stream leaves the queue the engine bounds (a peer that opens and resets streams cannot grow it).
      accepted(t.key, next.id);
      side.controller.enqueue(next.stream);
      return undefined;
    }
    side.waiting = deferred();
    return side.waiting.promise;
  }

  function createOutgoing(wt, bidi, options) {
    let t;
    try { t = transportOf(wt); } catch (e) { return P.reject(e); }
    try {
      if (options !== undefined && options !== null && !isObject(options)) throw new TE('The options are not a dictionary.');
      const group = options?.sendGroup ?? null;
      const order = options?.sendOrder === undefined ? 0 : toLongLong(options.sendOrder);
      const waitUntilAvailable = !!options?.waitUntilAvailable;
      void waitUntilAvailable;
      if (group !== null && (!GROUPS.has(group) || apply(wmGet, GROUPS, [group]) !== t)) return P.reject(new TE('The send group belongs to another transport.'));
      if (t.state === 'closed' || t.state === 'failed') return P.reject(new DOMEx('The transport is closed.', 'InvalidStateError'));
      const p = deferred();
      const request = { p, bidi, group, order };
      if (t.state === 'connecting') {
        // The session does not exist yet: the stream is opened when it does.
        apply(pThen, t.ready.promise, [() => startOpen(t, request),
          () => request.p.reject(new DOMEx('The transport is closed.', 'InvalidStateError'))]);
      } else startOpen(t, request);
      return p.promise;
    } catch (e) { return P.reject(e); }
  }
  function startOpen(t, request) {
    if (t.state !== 'connected' && t.state !== 'draining') { request.p.reject(new DOMEx('The transport is closed.', 'InvalidStateError')); return; }
    const id = t.nextId++;
    t.opens.set(id, request);
    open(t.key, request.bidi, id);
  }

  // The close of a transport (spec "cleanup a WebTransport transport"): every stream and promise gets its outcome.
  function cleanup(t, error, closeInfo) {
    if (t.state === 'closed' || t.state === 'failed') return;
    const sends = [...t.sendStreams.values()];
    const recvs = [...t.recvStreams.values()];
    const writables = [...t.datagrams.writables];
    // The counters as they stand while the session still answers.
    if (t.state === 'connected' || t.state === 'draining') {
      const snap = stats(t.key);
      if (snap) t.lastStats = snap;
    }
    for (const st of sends) finalizeSend(st);
    t.sendStreams.clear();
    t.recvStreams.clear();
    t.datagrams.writables.clear();
    t.datagrams.queue.length = 0;
    // A write that waits for the queue settles (an erroring stream waits for its in-flight write).
    for (const entry of t.datagrams.outgoing) if (entry.resolve) entry.resolve();
    t.datagrams.outgoing.length = 0;
    t.state = closeInfo ? 'closed' : 'failed';
    for (const st of sends) {
      st.done = true;
      st.errored = error;
      const pending = st.pending;
      st.pending = null;
      if (pending) pending.reject(error);
      try { st.controller.error(error); } catch (_) { /* already errored */ }
    }
    for (const st of recvs) errorRecv(st, error);
    for (const st of writables) { try { writableOfController(st, error); } catch (_) { /* already errored */ } }
    for (const request of t.opens.values()) request.p.reject(new DOMEx('The transport is closed.', 'InvalidStateError'));
    t.opens.clear();
    if (t.datagrams.waiting) { const w = t.datagrams.waiting; t.datagrams.waiting = null; w.resolve(); }
    for (const side of [t.incomingBidi, t.incomingUni]) {
      if (side.waiting) { const w = side.waiting; side.waiting = null; w.resolve(); }
    }
    if (closeInfo) {
      t.closed.resolve(closeInfo);
      for (const side of [t.incomingBidi, t.incomingUni]) { try { side.controller.close(); } catch (_) { /* errored */ } }
      try { t.datagrams.controller.close(); } catch (_) { /* errored */ }
    } else {
      t.closed.reject(error);
      t.ready.reject(error);
      for (const side of [t.incomingBidi, t.incomingUni]) { try { side.controller.error(error); } catch (_) { /* errored */ } }
      try { t.datagrams.controller.error(error); } catch (_) { /* errored */ }
    }
    settleStats(t);
  }
  function writableOfController(writable, error) {
    const st = apply(wmGet, WRITABLES, [writable]);
    if (st && st.controller) st.controller.error(error);
  }

  // The engine's events ----------------------------------------------------------------------------------------------

  function deliver(wt, kind, a, b, c, d) {
    const t = apply(wmGet, TRANSPORTS, [wt]);
    if (!t) return;
    switch (kind) {
      case 'ready': {
        if (t.state !== 'connecting') return;
        t.state = 'connected';
        t.protocol = a;
        t.headers = b;
        t.reliability = 'supports-unreliable';
        flushOutgoing(t);
        t.ready.resolve(undefined);
        settleStats(t);
        break;
      }
      case 'failed':
        cleanup(t, sessionError(a), undefined);
        break;
      case 'closed': {
        if (t.state === 'closed' || t.state === 'failed') return;
        if (b !== undefined && a) cleanup(t, sessionError('The WebTransport session was closed by the server.'), { closeCode: b, reason: c });
        else cleanup(t, sessionError('The WebTransport connection was lost.'), undefined);
        break;
      }
      case 'flush':
        flushOutgoing(t);
        break;
      case 'drain':
        if (t.state === 'connected') { t.state = 'draining'; t.draining.resolve(undefined); }
        break;
      case 'incoming': {
        if (t.state !== 'connected' && t.state !== 'draining') return;
        const id = a;
        if (b) {
          const readable = createReceiveStream(t, id);
          const writable = createSendStream(t, id, null, 0);
          enqueueIncoming(t, t.incomingBidi, new WebTransportBidirectionalStream(CREATE, readable, writable), id);
        } else {
          enqueueIncoming(t, t.incomingUni, createReceiveStream(t, id), id);
        }
        break;
      }
      case 'opened': {
        const request = t.opens.get(a);
        if (!request) return;
        t.opens.delete(a);
        if (t.state !== 'connected' && t.state !== 'draining') { request.p.reject(new DOMEx('The transport is closed.', 'InvalidStateError')); return; }
        const writable = createSendStream(t, a, request.group, request.order);
        if (request.order !== 0) priority(t.key, a, request.order);
        if (request.bidi) request.p.resolve(new WebTransportBidirectionalStream(CREATE, createReceiveStream(t, a), writable));
        else request.p.resolve(writable);
        break;
      }
      case 'openFailed': {
        const request = t.opens.get(a);
        t.opens.delete(a);
        if (request) request.p.reject(new DOMEx('The stream could not be opened.', 'InvalidStateError'));
        break;
      }
      case 'data': {
        const st = t.recvStreams.get(a);
        if (!st) return;
        st.requested = false;
        st.received += b.byteLength;
        st.chunks.push(b);
        if (st.waiting) { serve(st); wake(st); }
        break;
      }
      case 'fin': {
        const st = t.recvStreams.get(a);
        if (!st) return;
        st.requested = false;
        st.ended = true;
        if (st.chunks.length === 0) endRecv(st);
        else if (st.waiting) { serve(st); wake(st); }
        break;
      }
      case 'recvReset': {
        const st = t.recvStreams.get(a);
        if (st) errorRecv(st, streamError('The stream was reset by the server.', b));
        break;
      }
      case 'sent': {
        const st = t.sendStreams.get(a);
        if (!st) return;
        st.accepted += b;
        // Acknowledgement is inferred from the peer's next ACK frame (see sendStats); the list is kept short.
        const mark = acks(t.key);
        const last = st.unacked[st.unacked.length - 1];
        if (last && last.mark === mark) { last.n += b; last.time = now(); }
        else {
          if (st.unacked.length >= 256) refreshAcked(st);
          st.unacked.push({ n: b, mark, time: now() });
        }
        const pending = st.pending;
        if (pending && !st.closing) { st.pending = null; pending.resolve(); }
        break;
      }
      case 'finished': {
        const st = t.sendStreams.get(a);
        if (!st) return;
        // The FIN was acknowledged, and with it every byte before it.
        st.acked = st.accepted;
        st.unacked.length = 0;
        finishSend(st);
        const pending = st.pending;
        st.pending = null;
        if (pending) pending.resolve();
        break;
      }
      case 'sendStopped': {
        const st = t.sendStreams.get(a);
        if (!st || st.errored) return;
        const error = streamError('The stream was stopped by the server.', b);
        st.errored = error;
        finishSend(st);
        const pending = st.pending;
        st.pending = null;
        if (pending) pending.reject(error);
        try { st.controller.error(error); } catch (_) { /* already errored */ }
        break;
      }
      case 'datagram': {
        if (t.state !== 'connected' && t.state !== 'draining') return;
        const dg = t.datagrams;
        dg.queue.push({ bytes: a, time: now() });
        trimIncoming(t);
        const waiting = dg.waiting;
        if (waiting && dg.queue.length > 0) {
          dg.waiting = null;
          const served = pullDatagrams(t);
          apply(pThen, served, [waiting.resolve, waiting.reject]);
        }
        break;
      }
    }
  }
  function enqueueIncoming(t, side, stream, id) {
    if (side.waiting) {
      const w = side.waiting;
      side.waiting = null;
      accepted(t.key, id);
      try { side.controller.enqueue(stream); } catch (_) { /* closed */ }
      w.resolve();
    } else side.queue.push({ stream, id });
  }

  // WebIDL shapes: enumerable members, @@toStringTag, constructor.length.
  function idl(C, name, len = 0) {
    const proto = C.prototype;
    for (const key of ownKeys(proto)) {
      if (key === 'constructor') continue;
      const d = getOwn(proto, key);
      d.enumerable = true;
      define(proto, key, d);
    }
    define(proto, toStringTag, { value: name, configurable: true });
    define(C, 'length', { value: len, configurable: true });
  }
  idl(WebTransport, 'WebTransport', 1);
  idl(WebTransportError, 'WebTransportError');
  idl(WebTransportBidirectionalStream, 'WebTransportBidirectionalStream');
  idl(WebTransportSendStream, 'WebTransportSendStream');
  idl(WebTransportReceiveStream, 'WebTransportReceiveStream');
  idl(WebTransportSendGroup, 'WebTransportSendGroup');
  idl(WebTransportDatagramDuplexStream, 'WebTransportDatagramDuplexStream');
  idl(WebTransportDatagramsWritable, 'WebTransportDatagramsWritable');
  idl(WebTransportWriter, 'WebTransportWriter');
  define(WebTransport, 'supportsReliableOnly', { enumerable: true, configurable: true, get: getOwn(WebTransport, 'supportsReliableOnly').get });

  return {
    WebTransport,
    WebTransportError,
    WebTransportBidirectionalStream,
    WebTransportSendStream,
    WebTransportReceiveStream,
    WebTransportSendGroup,
    WebTransportDatagramDuplexStream,
    WebTransportDatagramsWritable,
    WebTransportWriter,
    deliver,
    define(target, name, value) {
      define(target, name, { value, writable: true, enumerable: false, configurable: true });
    },
  };
})
