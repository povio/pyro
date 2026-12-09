// Direct Sockets (`TCPSocket`, `UDPSocket`, `TCPServerSocket`, `MulticastController`),
// made on a realm's first use over the realm's own ReadableStream and WritableStream.
(native => {
  'use strict';
  const {
    openTcp, openTcpServer, acceptTcp, openUdp, write, joinGroup, leaveGroup,
    closeRead, closeSocket, streamConstructors, multicastAllowed,
  } = native;
  const define = Object.defineProperty;
  const freeze = Object.freeze;
  const toStringTag = Symbol.toStringTag;
  const U8 = Uint8Array;
  const AB = ArrayBuffer;
  const isView = ArrayBuffer.isView;
  const P = Promise;
  const DOMEx = DOMException;
  const TE = TypeError;
  const RE = RangeError;
  const Str = String;
  const N = Number;
  const trunc = Math.trunc;
  const isFinite_ = Number.isFinite;
  const WM = WeakMap;
  const wmGet = WM.prototype.get;
  const wmSet = WM.prototype.set;

  const [Readable, Writable] = streamConstructors();
  const internalToken = {};

  function deferred() {
    let resolve, reject;
    const promise = new P((ok, fail) => { resolve = ok; reject = fail; });
    return { promise, resolve, reject };
  }

  function enforceUShort(v, name) {
    const x = N(v);
    if (!isFinite_(x)) throw new TE(`${name} is not of type unsigned short`);
    const t = trunc(x);
    if (t < 0 || t > 65535) throw new RE(`${name} is outside the unsigned short range`);
    return t === 0 ? 0 : t;
  }

  function enforceOctet(v, name) {
    const x = N(v);
    if (!isFinite_(x)) throw new TE(`${name} is not of type octet`);
    const t = trunc(x);
    if (t < 0 || t > 255) throw new RE(`${name} is outside the octet range`);
    return t === 0 ? 0 : t;
  }

  function toBytes(chunk) {
    if (chunk instanceof U8) {
      return new U8(chunk.buffer, chunk.byteOffset, chunk.byteLength);
    }
    if (isView(chunk)) {
      return new U8(chunk.buffer, chunk.byteOffset, chunk.byteLength);
    }
    if (chunk instanceof AB) {
      return new U8(chunk);
    }
    throw new TE('Expected BufferSource');
  }

  function tag(ctor, name) {
    define(ctor.prototype, toStringTag, { value: name, configurable: true });
  }

  const stateMap = new WM();
  const mcMap = new WM();

  function getState(self, ctorName) {
    const st = wmGet.call(stateMap, self);
    if (!st) throw new TE(`Illegal invocation on ${ctorName}`);
    return st;
  }

  function settlePendingWrites(st, err) {
    for (const [, p] of st.writes) {
      p.reject(err);
    }
    st.writes.clear();
  }

  function makeReadable(st) {
    return new Readable({
      start(controller) {
        st.readController = controller;
      },
      cancel() {
        st.readClosed = true;
        closeRead(st.id);
      },
    });
  }

  function makeTcpWritable(st) {
    return new Writable({
      write(chunk) {
        if (st.closedDone) return P.reject(new DOMEx('Socket is closed', 'NetworkError'));
        const bytes = toBytes(chunk);
        const wid = st.nextWriteId++;
        const d = deferred();
        st.writes.set(wid, d);
        write(st.id, wid, bytes, undefined, undefined);
        return d.promise;
      },
      close() {
        return st.doClose();
      },
      abort() {
        return st.doClose();
      },
    });
  }

  function makeUdpWritable(st) {
    return new Writable({
      write(chunk) {
        if (st.closedDone) return P.reject(new DOMEx('Socket is closed', 'NetworkError'));
        if (chunk === null || typeof chunk !== 'object') {
          throw new TE('UDPMessage must be a dictionary');
        }
        if (chunk.data === undefined) {
          throw new TE('UDPMessage.data is required');
        }
        const bytes = toBytes(chunk.data);
        const remoteAddress = chunk.remoteAddress === undefined ? undefined : Str(chunk.remoteAddress);
        const remotePort = chunk.remotePort === undefined ? undefined : enforceUShort(chunk.remotePort, 'remotePort');
        const wid = st.nextWriteId++;
        const d = deferred();
        st.writes.set(wid, d);
        write(st.id, wid, bytes, remoteAddress, remotePort);
        return d.promise;
      },
      close() {
        return st.doClose();
      },
      abort() {
        return st.doClose();
      },
    });
  }

  class MulticastController {
    constructor(token, socketId) {
      if (token !== internalToken) throw new TE('Illegal constructor');
      wmSet.call(mcMap, this, {
        socketId,
        groups: [],
        nextOpId: 1,
        ops: new Map(),
      });
    }

    get joinedGroups() {
      const st = wmGet.call(mcMap, this);
      if (!st) throw new TE('Illegal invocation');
      return freeze(st.groups.slice());
    }

    joinGroup(multicastAddress) {
      const st = wmGet.call(mcMap, this);
      if (!st) return P.reject(new TE('Illegal invocation'));
      if (arguments.length < 1) return P.reject(new TE('1 argument required'));
      const addr = Str(multicastAddress);
      const opId = st.nextOpId++;
      const d = deferred();
      st.ops.set(opId, { kind: 'join', addr, d });
      try {
        joinGroup(st.socketId, opId, addr);
      } catch (e) {
        st.ops.delete(opId);
        return P.reject(e);
      }
      return d.promise;
    }

    leaveGroup(multicastAddress) {
      const st = wmGet.call(mcMap, this);
      if (!st) return P.reject(new TE('Illegal invocation'));
      if (arguments.length < 1) return P.reject(new TE('1 argument required'));
      const addr = Str(multicastAddress);
      const opId = st.nextOpId++;
      const d = deferred();
      st.ops.set(opId, { kind: 'leave', addr, d });
      try {
        leaveGroup(st.socketId, opId, addr);
      } catch (e) {
        st.ops.delete(opId);
        return P.reject(e);
      }
      return d.promise;
    }
  }
  tag(MulticastController, 'MulticastController');

  class TCPSocket {
    constructor(remoteAddress, remotePort, options) {
      if (!(this instanceof TCPSocket)) throw new TE("Failed to construct 'TCPSocket': Please use the 'new' operator.");
      const opened = deferred();
      const closed = deferred();
      const st = {
        kind: 'tcp',
        id: 0,
        opened,
        closed,
        readController: null,
        readClosed: false,
        closedDone: false,
        nextWriteId: 1,
        writes: new Map(),
        readable: null,
        writable: null,
        doClose() {
          if (!st.closedDone && st.id) {
            closeSocket(st.id);
          }
          return st.closed.promise;
        },
      };
      st.readable = makeReadable(st);
      st.writable = makeTcpWritable(st);
      wmSet.call(stateMap, this, st);

      if (remoteAddress === internalToken) {
        st.id = acceptTcp(this, remotePort);
      } else {
        if (arguments.length < 2) throw new TE("Failed to construct 'TCPSocket': 2 arguments required.");
        const addr = Str(remoteAddress);
        const port = enforceUShort(remotePort, 'remotePort');
        const opts = options === undefined ? {} : options;
        if (opts === null || typeof opts !== 'object') throw new TE('options must be a dictionary');
        st.id = openTcp(this, addr, port, JSON.stringify({
          noDelay: Boolean(opts.noDelay),
          sendBufferSize: opts.sendBufferSize,
          receiveBufferSize: opts.receiveBufferSize,
        }));
      }
    }

    get opened() {
      return getState(this, 'TCPSocket').opened.promise;
    }

    get closed() {
      return getState(this, 'TCPSocket').closed.promise;
    }

    close() {
      return getState(this, 'TCPSocket').doClose();
    }
  }
  tag(TCPSocket, 'TCPSocket');

  class TCPServerSocket {
    constructor(localAddress, options) {
      if (!(this instanceof TCPServerSocket)) throw new TE("Failed to construct 'TCPServerSocket': Please use the 'new' operator.");
      if (arguments.length < 1) throw new TE("Failed to construct 'TCPServerSocket': 1 argument required.");
      const addr = Str(localAddress);
      const opts = options === undefined ? {} : options;
      if (opts === null || typeof opts !== 'object') throw new TE('options must be a dictionary');
      const localPort = opts.localPort === undefined ? undefined : enforceUShort(opts.localPort, 'localPort');

      const opened = deferred();
      const closed = deferred();
      const st = {
        kind: 'tcp-server',
        id: 0,
        opened,
        closed,
        readController: null,
        readClosed: false,
        closedDone: false,
        writes: new Map(),
        readable: null,
        doClose() {
          if (!st.closedDone && st.id) {
            closeSocket(st.id);
          }
          return st.closed.promise;
        },
      };
      st.readable = makeReadable(st);
      wmSet.call(stateMap, this, st);
      st.id = openTcpServer(this, addr, JSON.stringify({
        localPort,
        backlog: opts.backlog,
        ipv6Only: opts.ipv6Only,
      }));
    }

    get opened() {
      return getState(this, 'TCPServerSocket').opened.promise;
    }

    get closed() {
      return getState(this, 'TCPServerSocket').closed.promise;
    }

    close() {
      return getState(this, 'TCPServerSocket').doClose();
    }
  }
  tag(TCPServerSocket, 'TCPServerSocket');

  class UDPSocket {
    constructor(options) {
      if (!(this instanceof UDPSocket)) throw new TE("Failed to construct 'UDPSocket': Please use the 'new' operator.");
      const opts = options === undefined ? {} : options;
      if (opts === null || typeof opts !== 'object') throw new TE('options must be a dictionary');
      const remoteAddress = opts.remoteAddress === undefined ? undefined : Str(opts.remoteAddress);
      const remotePort = opts.remotePort === undefined ? undefined : enforceUShort(opts.remotePort, 'remotePort');
      const localAddress = opts.localAddress === undefined ? undefined : Str(opts.localAddress);
      const localPort = opts.localPort === undefined ? undefined : enforceUShort(opts.localPort, 'localPort');
      const multicastTimeToLive = opts.multicastTimeToLive === undefined ? undefined : enforceOctet(opts.multicastTimeToLive, 'multicastTimeToLive');
      const multicastLoopback = opts.multicastLoopback === undefined ? undefined : Boolean(opts.multicastLoopback);
      const multicastAllowAddressSharing = opts.multicastAllowAddressSharing === undefined ? undefined : Boolean(opts.multicastAllowAddressSharing);

      const opened = deferred();
      const closed = deferred();
      const st = {
        kind: 'udp',
        id: 0,
        opened,
        closed,
        readController: null,
        readClosed: false,
        closedDone: false,
        nextWriteId: 1,
        writes: new Map(),
        readable: null,
        writable: null,
        mc: null,
        doClose() {
          if (!st.closedDone && st.id) {
            closeSocket(st.id);
          }
          return st.closed.promise;
        },
      };
      st.readable = makeReadable(st);
      st.writable = makeUdpWritable(st);
      wmSet.call(stateMap, this, st);
      st.id = openUdp(this, JSON.stringify({
        remoteAddress,
        remotePort,
        localAddress,
        localPort,
        ipv6Only: opts.ipv6Only,
        sendBufferSize: opts.sendBufferSize,
        receiveBufferSize: opts.receiveBufferSize,
        multicastTimeToLive,
        multicastLoopback,
        multicastAllowAddressSharing,
      }));
    }

    get opened() {
      return getState(this, 'UDPSocket').opened.promise;
    }

    get closed() {
      return getState(this, 'UDPSocket').closed.promise;
    }

    close() {
      return getState(this, 'UDPSocket').doClose();
    }
  }
  tag(UDPSocket, 'UDPSocket');

  function deliver(target, kind, a, b, c, d) {
    const st = wmGet.call(stateMap, target);
    if (!st) return;
    switch (kind) {
      case 'tcpOpened':
        st.opened.resolve({
          readable: st.readable,
          writable: st.writable,
          localAddress: a,
          localPort: b,
          remoteAddress: c,
          remotePort: d,
        });
        break;
      case 'tcpServerOpened':
        st.opened.resolve({
          readable: st.readable,
          localAddress: a,
          localPort: b,
        });
        break;
      case 'tcpServerAccepted':
        if (st.readController && !st.readClosed) {
          st.readController.enqueue(new TCPSocket(internalToken, a));
        }
        break;
      case 'udpOpened': {
        const info = {
          readable: st.readable,
          writable: st.writable,
          localAddress: a,
          localPort: b,
        };
        if (c !== null && c !== undefined) {
          info.remoteAddress = c;
          info.remotePort = d;
        } else if (multicastAllowed()) {
          st.mc = new MulticastController(internalToken, st.id);
          info.multicastController = st.mc;
        }
        st.opened.resolve(info);
        break;
      }
      case 'openFailed': {
        const err = new DOMEx(a || 'Failed to open socket', 'NetworkError');
        st.opened.reject(err);
        st.closedDone = true;
        st.closed.reject(err);
        break;
      }
      case 'data':
        if (st.readController && !st.readClosed) {
          if (st.kind === 'udp') {
            const msg = { data: a };
            if (b !== null && b !== undefined) {
              msg.remoteAddress = b;
              msg.remotePort = c;
            }
            st.readController.enqueue(msg);
          } else {
            st.readController.enqueue(a);
          }
        }
        break;
      case 'readClosed':
        if (st.readController && !st.readClosed) {
          st.readClosed = true;
          try { st.readController.close(); } catch (_) {}
        }
        break;
      case 'readError':
        if (st.readController && !st.readClosed) {
          st.readClosed = true;
          try { st.readController.error(new DOMEx(a || 'Read error', 'NetworkError')); } catch (_) {}
        }
        break;
      case 'writeAck': {
        const p = st.writes.get(a);
        if (p) {
          st.writes.delete(a);
          p.resolve(undefined);
        }
        break;
      }
      case 'writeError': {
        const p = st.writes.get(a);
        if (p) {
          st.writes.delete(a);
          p.reject(new DOMEx(b || 'Write error', 'NetworkError'));
        }
        break;
      }
      case 'multicastAck': {
        if (!st.mc) break;
        const mcSt = wmGet.call(mcMap, st.mc);
        if (!mcSt) break;
        const op = mcSt.ops.get(a);
        if (!op) break;
        mcSt.ops.delete(a);
        if (b) {
          if (op.kind === 'join') {
            if (!mcSt.groups.includes(op.addr)) mcSt.groups.push(op.addr);
          } else {
            const idx = mcSt.groups.indexOf(op.addr);
            if (idx >= 0) mcSt.groups.splice(idx, 1);
          }
          op.d.resolve(undefined);
        } else {
          op.d.reject(new DOMEx(c || 'Multicast operation failed', 'NetworkError'));
        }
        break;
      }
      case 'closed':
        st.closedDone = true;
        if (st.readController && !st.readClosed) {
          st.readClosed = true;
          try { st.readController.close(); } catch (_) {}
        }
        settlePendingWrites(st, new DOMEx('Socket closed', 'NetworkError'));
        st.closed.resolve(undefined);
        break;
    }
  }

  return { TCPSocket, UDPSocket, TCPServerSocket, MulticastController, deliver, define };
})
