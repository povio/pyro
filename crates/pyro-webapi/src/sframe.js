// WebRTC Encoded Transform SFrame (RFC 9605 + WebIDL surface) for Window and DedicatedWorker realms.
// Converted module: takes all language globals and prototype methods from `I` (install.js `intrinsics`).
((N, I) => {
  'use strict';
  const {
    apply, Uint8Array: Uint8ArrayC, ArrayBuffer: ArrayBufferC, Promise: PromiseC,
    TypeError: TypeErrorC, RangeError: RangeErrorC, String: StringC, Number: NumberC,
    BigInt: BigIntC, Map: MapC, isFinite: isFiniteC, mathTrunc, domException,
    defineProperty, getOwnPropertyDescriptor: ownDescriptor, getOwnPropertyNames,
    create, isView, abLength, abSlice, viewBuffer, viewOffset, viewLength,
    dvBuffer, dvOffset, dvLength, u8Set, promiseResolve, promiseReject,
    newWeakMap, weakMapGet, weakMapSet, symbolToStringTag,
    Event: EventC, EventTarget: EventTargetC, dispatchEvent, global,
  } = I;

  const TransformStreamC = global.TransformStream;
  const MessageChannelC = global.MessageChannel;
  const cryptoObj = global.crypto;
  const objectTag = global.Object && global.Object.prototype && global.Object.prototype.toString;
  const isBufferObj = (v) => {
    try { apply(abLength, v, []); return true; } catch (_) { return false; }
  };

  const SUITES = {
    __proto__: null,
    AES_128_CTR_HMAC_SHA256_80: { id: 1, mode: 'ctr', keyLen: 16, saltLen: 12, hash: 'SHA-256', hmacLen: 32, tagLen: 10 },
    AES_128_CTR_HMAC_SHA256_64: { id: 2, mode: 'ctr', keyLen: 16, saltLen: 12, hash: 'SHA-256', hmacLen: 32, tagLen: 8 },
    AES_128_CTR_HMAC_SHA256_32: { id: 3, mode: 'ctr', keyLen: 16, saltLen: 12, hash: 'SHA-256', hmacLen: 32, tagLen: 4 },
    AES_128_GCM_SHA256_128: { id: 4, mode: 'gcm', keyLen: 16, saltLen: 12, hash: 'SHA-256', hmacLen: 0, tagLen: 16 },
    AES_256_GCM_SHA512_128: { id: 5, mode: 'gcm', keyLen: 32, saltLen: 12, hash: 'SHA-512', hmacLen: 0, tagLen: 16 },
    AES_256_CTR_HMAC_SHA512_80: { id: 6, mode: 'ctr', keyLen: 32, saltLen: 12, hash: 'SHA-512', hmacLen: 64, tagLen: 10 },
    AES_256_CTR_HMAC_SHA512_64: { id: 7, mode: 'ctr', keyLen: 32, saltLen: 12, hash: 'SHA-512', hmacLen: 64, tagLen: 8 },
    AES_256_CTR_HMAC_SHA512_32: { id: 8, mode: 'ctr', keyLen: 32, saltLen: 12, hash: 'SHA-512', hmacLen: 64, tagLen: 4 },
  };
  const SFRAME_TYPES = { __proto__: null, 'per-frame': true, 'per-packet': true };
  const ERR_TYPES = { __proto__: null, authentication: true, keyID: true, syntax: true };
  const isObj = (v) => v !== null && (typeof v === 'object' || typeof v === 'function');
  const named = (fn, name) => (defineProperty(fn, 'name', { __proto__: null, value: name, configurable: true }), fn);

  const idl = (cls, tag) => {
    const names = getOwnPropertyNames(cls.prototype);
    for (let i = 0; i < names.length; i++) {
      const k = names[i];
      if (k === 'constructor') continue;
      const d = ownDescriptor(cls.prototype, k);
      d.enumerable = true;
      defineProperty(cls.prototype, k, d);
    }
    defineProperty(cls.prototype, symbolToStringTag, { value: tag, configurable: true });
  };

  const handlerState = newWeakMap();
  const registerHandler = (cls, type, check) => {
    const get = named(function () {
      check(this, 'on' + type);
      const h = weakMapGet(handlerState, this);
      return (h && h[type] && h[type].cb) || null;
    }, 'get on' + type);
    const set = named(function (f) {
      check(this, 'on' + type);
      let all = weakMapGet(handlerState, this);
      if (!all) {
        all = { __proto__: null };
        weakMapSet(handlerState, this, all);
      }
      if (all[type]) {
        this.removeEventListener(type, all[type].fn);
        all[type] = null;
      }
      if (typeof f === 'function' || isObj(f)) {
        const fn = (ev) => {
          if (typeof f === 'function') apply(f, this, [ev]);
        };
        all[type] = { cb: f, fn };
        this.addEventListener(type, fn);
      }
    }, 'set on' + type);
    defineProperty(cls.prototype, 'on' + type, { get, set, enumerable: true, configurable: true });
  };

  const parseOptions = (what, options, allowType) => {
    if (!isObj(options)) throw new TypeErrorC(`${what}: parameter 1 is not of type 'SFrameTransformOptions'.`);
    const rawSuite = options.cipherSuite;
    if (rawSuite === undefined) throw new TypeErrorC(`${what}: Failed to read the 'cipherSuite' property: Required member is undefined.`);
    const suiteKey = StringC(rawSuite);
    const suite = SUITES[suiteKey];
    if (!suite) throw new TypeErrorC(`${what}: The provided value '${suiteKey}' is not a valid enum value of type SFrameCipherSuite.`);
    let sframeType = 'per-frame';
    if (allowType && options.type !== undefined) {
      sframeType = StringC(options.type);
      if (!SFRAME_TYPES[sframeType]) {
        throw new TypeErrorC(`${what}: The provided value '${sframeType}' is not a valid enum value of type SFrameType.`);
      }
    }
    return { suite, cipherSuite: suiteKey, type: sframeType };
  };

  const MAX_U64 = 18446744073709551615n;
  const parseKeyId = (keyId) => {
    if (keyId === undefined) return 0n;
    if (typeof keyId === 'bigint') {
      if (keyId < 0n || keyId > MAX_U64) throw new RangeErrorC('Not a 64 bits integer');
      return keyId;
    }
    if (typeof keyId === 'symbol') throw new TypeErrorC('Cannot convert a Symbol value to a number');
    const n = NumberC(keyId);
    if (!isFiniteC(n)) throw new RangeErrorC('Value is outside the range of an unsigned long long.');
    const t = mathTrunc(n);
    if (t < 0 || t > 18446744073709551615) throw new RangeErrorC('Value is outside the range of an unsigned long long.');
    return BigIntC(t);
  };

  const encodeU64Compact = (val) => {
    if (val === 0n) return new Uint8ArrayC(0);
    const tmp = new Uint8ArrayC(8);
    let len = 0;
    let v = val;
    while (v > 0n) {
      tmp[7 - len] = NumberC(v & 0xffn);
      v >>= 8n;
      len++;
    }
    return apply(I.u8Slice, tmp, [8 - len]);
  };

  const buildHeader = (kid, ctr) => {
    const kidBytes = encodeU64Compact(kid);
    const ctrBytes = encodeU64Compact(ctr);
    let b0 = 0;
    let kBits = 0;
    if (kid <= 7n) {
      kBits = NumberC(kid);
    } else {
      b0 |= 0x80;
      kBits = kidBytes.length - 1;
    }
    let cBits = 0;
    if (ctr <= 7n) {
      cBits = NumberC(ctr);
    } else {
      b0 |= 0x08;
      cBits = ctrBytes.length - 1;
    }
    b0 |= (kBits << 4) | cBits;
    const out = new Uint8ArrayC(1 + (kid > 7n ? kidBytes.length : 0) + (ctr > 7n ? ctrBytes.length : 0));
    out[0] = b0;
    let off = 1;
    if (kid > 7n) {
      apply(u8Set, out, [kidBytes, off]);
      off += kidBytes.length;
    }
    if (ctr > 7n) {
      apply(u8Set, out, [ctrBytes, off]);
    }
    return out;
  };

  const parseHeader = (bytes) => {
    if (bytes.length < 1) return null;
    const b0 = bytes[0];
    const x = (b0 >> 7) & 1;
    const k = (b0 >> 4) & 7;
    const y = (b0 >> 3) & 1;
    const c = b0 & 7;
    let off = 1;
    let kid = 0n;
    if (x === 0) {
      kid = BigIntC(k);
    } else {
      const kLen = k + 1;
      if (off + kLen > bytes.length) return null;
      for (let i = 0; i < kLen; i++) kid = (kid << 8n) | BigIntC(bytes[off + i]);
      off += kLen;
    }
    let ctr = 0n;
    if (y === 0) {
      ctr = BigIntC(c);
    } else {
      const cLen = c + 1;
      if (off + cLen > bytes.length) return null;
      for (let i = 0; i < cLen; i++) ctr = (ctr << 8n) | BigIntC(bytes[off + i]);
      off += cLen;
    }
    return { kid, ctr, headerLen: off };
  };

  const deriveSuiteMaterial = async (suite, baseKey, kid) => {
    const subtle = cryptoObj && cryptoObj.subtle;
    if (!subtle) throw new TypeErrorC('WebCrypto subtle is unavailable.');
    const info = new Uint8ArrayC(18);
    // "SFrame 1.0 secret " style label with suite id + kid
    info[0] = 0x53; info[1] = 0x46; info[2] = 0x72; info[3] = 0x61; info[4] = 0x6d; info[5] = 0x65;
    info[6] = suite.id;
    info[7] = suite.mode === 'gcm' ? 1 : 0;
    let k = kid;
    for (let i = 15; i >= 8; i--) { info[i] = NumberC(k & 0xffn); k >>= 8n; }
    const totalBits = (suite.keyLen + suite.saltLen + suite.hmacLen) * 8;
    let derivedBytes;
    const algoName = baseKey && baseKey.algorithm && baseKey.algorithm.name;
    if (algoName === 'HKDF') {
      const bits = await subtle.deriveBits({ name: 'HKDF', hash: suite.hash, salt: new Uint8ArrayC(0), info }, baseKey, totalBits);
      derivedBytes = new Uint8ArrayC(bits);
    } else {
      const raw = await subtle.exportKey('raw', baseKey);
      const hkdfKey = await subtle.importKey('raw', raw, 'HKDF', false, ['deriveBits']);
      const bits = await subtle.deriveBits({ name: 'HKDF', hash: suite.hash, salt: new Uint8ArrayC(0), info }, hkdfKey, totalBits);
      derivedBytes = new Uint8ArrayC(bits);
    }
    const encRaw = apply(I.u8Slice, derivedBytes, [0, suite.keyLen]);
    const salt = apply(I.u8Slice, derivedBytes, [suite.keyLen, suite.keyLen + suite.saltLen]);
    if (suite.mode === 'gcm') {
      const encKey = await subtle.importKey('raw', encRaw, { name: 'AES-GCM' }, false, ['encrypt', 'decrypt']);
      return { encKey, salt, authKey: null };
    }
    const hmacRaw = apply(I.u8Slice, derivedBytes, [suite.keyLen + suite.saltLen, suite.keyLen + suite.saltLen + suite.hmacLen]);
    const encKey = await subtle.importKey('raw', encRaw, { name: 'AES-CTR' }, false, ['encrypt', 'decrypt']);
    const authKey = await subtle.importKey('raw', hmacRaw, { name: 'HMAC', hash: suite.hash }, false, ['sign', 'verify']);
    return { encKey, salt, authKey };
  };

  const makeNonce = (salt, ctr) => {
    const nonce = new Uint8ArrayC(12);
    apply(u8Set, nonce, [salt, 0]);
    let c = ctr;
    for (let i = 11; i >= 4 && c > 0n; i--) {
      nonce[i] ^= NumberC(c & 0xffn);
      c >>= 8n;
    }
    return nonce;
  };

  const encryptBytes = async (state, plainBytes) => {
    if (!state.active) throw domException('InvalidStateError', 'Encryption key has not been set.');
    const subtle = cryptoObj.subtle;
    const { suite } = state;
    const { kid, material } = state.active;
    const ctr = state.counter++;
    const header = buildHeader(kid, ctr);
    const nonce = makeNonce(material.salt, ctr);
    if (suite.mode === 'gcm') {
      const ctBuf = await subtle.encrypt({ name: 'AES-GCM', iv: nonce, additionalData: header, tagLength: suite.tagLen * 8 }, material.encKey, plainBytes);
      const ct = new Uint8ArrayC(ctBuf);
      const out = new Uint8ArrayC(header.length + ct.length);
      apply(u8Set, out, [header, 0]);
      apply(u8Set, out, [ct, header.length]);
      return out.buffer;
    }
    const counterBlock = new Uint8ArrayC(16);
    apply(u8Set, counterBlock, [nonce, 0]);
    const ctBuf = await subtle.encrypt({ name: 'AES-CTR', counter: counterBlock, length: 32 }, material.encKey, plainBytes);
    const ct = new Uint8ArrayC(ctBuf);
    const aadCt = new Uint8ArrayC(header.length + ct.length);
    apply(u8Set, aadCt, [header, 0]);
    apply(u8Set, aadCt, [ct, header.length]);
    const macBuf = await subtle.sign('HMAC', material.authKey, aadCt);
    const tag = apply(I.u8Slice, new Uint8ArrayC(macBuf), [0, suite.tagLen]);
    const out = new Uint8ArrayC(aadCt.length + tag.length);
    apply(u8Set, out, [aadCt, 0]);
    apply(u8Set, out, [tag, aadCt.length]);
    return out.buffer;
  };

  const decryptBytes = async (state, encBytes) => {
    const parsed = parseHeader(encBytes);
    if (!parsed) return { errorType: 'syntax', keyID: null };
    const { kid, ctr, headerLen } = parsed;
    const { suite } = state;
    if (encBytes.length < headerLen + suite.tagLen) {
      return { errorType: 'syntax', keyID: kid <= 9007199254740991n ? NumberC(kid) : kid };
    }
    const material = state.keys.get(kid);
    if (!material) {
      return { errorType: 'keyID', keyID: kid <= 9007199254740991n ? NumberC(kid) : kid };
    }
    const subtle = cryptoObj.subtle;
    const header = apply(I.u8Slice, encBytes, [0, headerLen]);
    const nonce = makeNonce(material.salt, ctr);
    try {
      if (suite.mode === 'gcm') {
        const ct = apply(I.u8Slice, encBytes, [headerLen]);
        const ptBuf = await subtle.decrypt({ name: 'AES-GCM', iv: nonce, additionalData: header, tagLength: suite.tagLen * 8 }, material.encKey, ct);
        return { buffer: ptBuf };
      }
      const tagStart = encBytes.length - suite.tagLen;
      const aadCt = apply(I.u8Slice, encBytes, [0, tagStart]);
      const macBuf = await subtle.sign('HMAC', material.authKey, aadCt);
      const mac = new Uint8ArrayC(macBuf);
      for (let i = 0; i < suite.tagLen; i++) {
        if (mac[i] !== encBytes[tagStart + i]) {
          return { errorType: 'authentication', keyID: kid <= 9007199254740991n ? NumberC(kid) : kid };
        }
      }
      const ct = apply(I.u8Slice, encBytes, [headerLen, tagStart]);
      const counterBlock = new Uint8ArrayC(16);
      apply(u8Set, counterBlock, [nonce, 0]);
      const ptBuf = await subtle.decrypt({ name: 'AES-CTR', counter: counterBlock, length: 32 }, material.encKey, ct);
      return { buffer: ptBuf };
    } catch (_) {
      return { errorType: 'authentication', keyID: kid <= 9007199254740991n ? NumberC(kid) : kid };
    }
  };

  const extractInputBytes = (chunk) => {
    if (isBufferObj(chunk)) {
      return { kind: 'buffer', bytes: new Uint8ArrayC(apply(abSlice, chunk, [0])) };
    }
    if (isView(chunk)) {
      try {
        const buf = apply(dvBuffer, chunk, []);
        const off = apply(dvOffset, chunk, []);
        const len = apply(dvLength, chunk, []);
        return { kind: 'buffer', bytes: new Uint8ArrayC(apply(abSlice, buf, [off, off + len])) };
      } catch (_) {
        const buf = apply(viewBuffer, chunk, []);
        const off = apply(viewOffset, chunk, []);
        const len = apply(viewLength, chunk, []);
        return { kind: 'buffer', bytes: new Uint8ArrayC(apply(abSlice, buf, [off, off + len])) };
      }
    }
    if (isObj(chunk) && objectTag) {
      const tag = apply(objectTag, chunk, []);
      if (tag === '[object RTCEncodedVideoFrame]' || tag === '[object RTCEncodedAudioFrame]') {
        const buf = chunk.data;
        if (!isBufferObj(buf)) throw new TypeErrorC('Encoded frame data is missing.');
        return { kind: 'frame', frame: chunk, bytes: new Uint8ArrayC(apply(abSlice, buf, [0])) };
      }
    }
    throw new TypeErrorC('Expected ArrayBuffer, ArrayBufferView, RTCEncodedVideoFrame, or RTCEncodedAudioFrame.');
  };

  const errorEvents = newWeakMap();
  class SFrameTransformErrorEvent extends EventC {
    constructor(type, eventInitDict) {
      if (arguments.length < 2) throw new TypeErrorC("Failed to construct 'SFrameTransformErrorEvent': 2 arguments required.");
      if (!isObj(eventInitDict)) throw new TypeErrorC("Failed to construct 'SFrameTransformErrorEvent': parameter 2 is not of type 'SFrameTransformErrorEventInit'.");
      const rawErr = eventInitDict.errorType;
      if (rawErr === undefined) throw new TypeErrorC("Failed to construct 'SFrameTransformErrorEvent': Failed to read 'errorType': Required member is undefined.");
      const errorType = StringC(rawErr);
      if (!ERR_TYPES[errorType]) throw new TypeErrorC(`Invalid SFrameTransformErrorEventType '${errorType}'.`);
      if (eventInitDict.frame === undefined) throw new TypeErrorC("Failed to construct 'SFrameTransformErrorEvent': Failed to read 'frame': Required member is undefined.");
      super(type, eventInitDict);
      weakMapSet(errorEvents, this, {
        errorType,
        keyID: eventInitDict.keyID === undefined ? null : eventInitDict.keyID,
        frame: eventInitDict.frame,
      });
    }
    get errorType() { const s = weakMapGet(errorEvents, this); if (!s) throw new TypeErrorC('Illegal invocation'); return s.errorType; }
    get keyID() { const s = weakMapGet(errorEvents, this); if (!s) throw new TypeErrorC('Illegal invocation'); return s.keyID; }
    get frame() { const s = weakMapGet(errorEvents, this); if (!s) throw new TypeErrorC('Illegal invocation'); return s.frame; }
  }
  idl(SFrameTransformErrorEvent, 'SFrameTransformErrorEvent');

  const encStreams = newWeakMap();
  const checkEncStream = (o, what) => {
    const s = weakMapGet(encStreams, o);
    if (!s) throw new TypeErrorC(`Failed to execute '${what}' on 'SFrameEncryptorStream': Illegal invocation`);
    return s;
  };
  class SFrameEncryptorStream {
    constructor(options) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'SFrameEncryptorStream': 1 argument required.");
      const parsed = parseOptions("Failed to construct 'SFrameEncryptorStream'", options, false);
      const state = { suite: parsed.suite, active: null, counter: 1n, pending: null };
      const ts = new TransformStreamC({
        async transform(chunk, controller) {
          const inp = extractInputBytes(chunk);
          if (state.pending) await state.pending;
          const outBuf = await encryptBytes(state, inp.bytes);
          if (inp.kind === 'frame') {
            inp.frame.data = outBuf;
            controller.enqueue(inp.frame);
          } else {
            controller.enqueue(outBuf);
          }
        },
      }, undefined, { highWaterMark: 1 });
      weakMapSet(encStreams, this, { state, readable: ts.readable, writable: ts.writable });
    }
    get readable() {
      const s = checkEncStream(this, 'readable');
      if (N.active && !N.active()) throw domException('InvalidStateError', 'The document is not fully active.');
      return s.readable;
    }
    get writable() {
      const s = checkEncStream(this, 'writable');
      if (N.active && !N.active()) throw domException('InvalidStateError', 'The document is not fully active.');
      return s.writable;
    }
    setEncryptionKey(key, keyId) {
      let s, kid;
      try {
        s = checkEncStream(this, 'setEncryptionKey');
        if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'setEncryptionKey' on 'SFrameEncryptorStream': 1 argument required.");
        kid = parseKeyId(keyId);
      } catch (e) {
        return promiseReject(e);
      }
      const prev = s.state.pending;
      const run = () => deriveSuiteMaterial(s.state.suite, key, kid).then((material) => {
        s.state.active = { kid, material };
        s.state.counter = 1n;
      });
      const work = prev ? prev.then(run) : run();
      s.state.pending = work.catch(() => {});
      return work;
    }
  }
  idl(SFrameEncryptorStream, 'SFrameEncryptorStream');

  const decStreams = newWeakMap();
  const checkDecStream = (o, what) => {
    const s = weakMapGet(decStreams, o);
    if (!s) throw new TypeErrorC(`Failed to execute '${what}' on 'SFrameDecryptorStream': Illegal invocation`);
    return s;
  };
  class SFrameDecryptorStream extends EventTargetC {
    constructor(options) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'SFrameDecryptorStream': 1 argument required.");
      const parsed = parseOptions("Failed to construct 'SFrameDecryptorStream'", options, false);
      super();
      const self = this;
      const state = { suite: parsed.suite, keys: new MapC(), pending: null };
      const ts = new TransformStreamC({
        async transform(chunk, controller) {
          const inp = extractInputBytes(chunk);
          if (state.pending) await state.pending;
          const res = await decryptBytes(state, inp.bytes);
          if (res.buffer) {
            if (inp.kind === 'frame') {
              inp.frame.data = res.buffer;
              controller.enqueue(inp.frame);
            } else {
              controller.enqueue(res.buffer);
            }
          } else {
            const errFrame = inp.kind === 'frame' ? inp.frame : new ArrayBufferC(0);
            try {
              const ev = new SFrameTransformErrorEvent('error', { errorType: res.errorType, keyID: res.keyID, frame: errFrame });
              if (dispatchEvent) apply(dispatchEvent, self, [ev]);
              else self.dispatchEvent(ev);
            } catch (_) {}
            if (inp.kind === 'frame') {
              inp.frame.data = new ArrayBufferC(0);
              controller.enqueue(inp.frame);
            } else {
              controller.enqueue(new ArrayBufferC(0));
            }
          }
        },
      }, undefined, { highWaterMark: 1 });
      weakMapSet(decStreams, this, { state, readable: ts.readable, writable: ts.writable });
    }
    get readable() {
      const s = checkDecStream(this, 'readable');
      if (N.active && !N.active()) throw domException('InvalidStateError', 'The document is not fully active.');
      return s.readable;
    }
    get writable() {
      const s = checkDecStream(this, 'writable');
      if (N.active && !N.active()) throw domException('InvalidStateError', 'The document is not fully active.');
      return s.writable;
    }
    addDecryptionKey(key, keyId) {
      let s, kid;
      try {
        s = checkDecStream(this, 'addDecryptionKey');
        if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'addDecryptionKey' on 'SFrameDecryptorStream': 1 argument required.");
        kid = parseKeyId(keyId);
      } catch (e) {
        return promiseReject(e);
      }
      const prev = s.state.pending;
      const run = () => deriveSuiteMaterial(s.state.suite, key, kid).then((material) => {
        s.state.keys.set(kid, material);
      });
      const work = prev ? prev.then(run) : run();
      s.state.pending = work.catch(() => {});
      return work;
    }
    removeDecryptionKey(keyId) {
      let s, kid;
      try {
        s = checkDecStream(this, 'removeDecryptionKey');
        if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'removeDecryptionKey' on 'SFrameDecryptorStream': 1 argument required.");
        kid = parseKeyId(keyId);
      } catch (e) {
        return promiseReject(e);
      }
      if (s.state.pending) {
        const work = s.state.pending.then(() => { s.state.keys.delete(kid); });
        s.state.pending = work.catch(() => {});
        return work;
      }
      s.state.keys.delete(kid);
      return promiseResolve(undefined);
    }
  }
  registerHandler(SFrameDecryptorStream, 'error', checkDecStream);
  idl(SFrameDecryptorStream, 'SFrameDecryptorStream');

  const rtpEncryptors = newWeakMap();
  const checkRtpEnc = (o, what) => {
    const s = weakMapGet(rtpEncryptors, o);
    if (!s) throw new TypeErrorC(`Failed to execute '${what}' on 'RTCRtpSFrameEncryptor': Illegal invocation`);
    return s;
  };
  class RTCRtpSFrameEncryptor {
    constructor(options) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'RTCRtpSFrameEncryptor': 1 argument required.");
      const parsed = parseOptions("Failed to construct 'RTCRtpSFrameEncryptor'", options, true);
      const mc = new MessageChannelC();
      const state = { suite: parsed.suite, type: parsed.type, active: null, counter: 1n, pendingKey: promiseResolve(undefined), port: mc.port2, attached: false };
      mc.port1.onmessage = (ev) => {
        const m = ev.data;
        if (!m || typeof m !== 'object') return;
        if (m.__kind === 'frame' && m.frame) {
          const frame = m.frame;
          const bytes = new Uint8ArrayC(apply(abSlice, frame.data, [0]));
          state.pendingKey.then(() => {
            if (!state.active) return;
            return encryptBytes(state, bytes).then((outBuf) => {
              frame.data = outBuf;
              mc.port1.postMessage({ __kind: 'frame', frame });
            });
          });
        }
      };
      mc.port1.start();
      weakMapSet(rtpEncryptors, this, state);
    }
    setEncryptionKey(key, keyId) {
      let s, kid;
      try {
        s = checkRtpEnc(this, 'setEncryptionKey');
        if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'setEncryptionKey' on 'RTCRtpSFrameEncryptor': 1 argument required.");
        kid = parseKeyId(keyId);
      } catch (e) {
        return promiseReject(e);
      }
      const p = deriveSuiteMaterial(s.suite, key, kid).then((material) => {
        s.active = { kid, material };
        s.counter = 1n;
      });
      s.pendingKey = p.catch(() => {});
      return p;
    }
  }
  idl(RTCRtpSFrameEncryptor, 'RTCRtpSFrameEncryptor');

  const rtpDecryptors = newWeakMap();
  const checkRtpDec = (o, what) => {
    const s = weakMapGet(rtpDecryptors, o);
    if (!s) throw new TypeErrorC(`Failed to execute '${what}' on 'RTCRtpSFrameDecryptor': Illegal invocation`);
    return s;
  };
  class RTCRtpSFrameDecryptor extends EventTargetC {
    constructor(options) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'RTCRtpSFrameDecryptor': 1 argument required.");
      const parsed = parseOptions("Failed to construct 'RTCRtpSFrameDecryptor'", options, false);
      super();
      const self = this;
      const mc = new MessageChannelC();
      const state = { suite: parsed.suite, keys: new MapC(), pendingKeys: promiseResolve(undefined), port: mc.port2, attached: false };
      mc.port1.onmessage = (ev) => {
        const m = ev.data;
        if (!m || typeof m !== 'object') return;
        if (m.__kind === 'frame' && m.frame) {
          const frame = m.frame;
          const bytes = new Uint8ArrayC(apply(abSlice, frame.data, [0]));
          state.pendingKeys.then(() => decryptBytes(state, bytes)).then((res) => {
            if (res.buffer) {
              frame.data = res.buffer;
              mc.port1.postMessage({ __kind: 'frame', frame });
            } else {
              try {
                const errEv = new SFrameTransformErrorEvent('error', { errorType: res.errorType, keyID: res.keyID, frame });
                if (dispatchEvent) apply(dispatchEvent, self, [errEv]);
                else self.dispatchEvent(errEv);
              } catch (_) {}
            }
          });
        }
      };
      mc.port1.start();
      weakMapSet(rtpDecryptors, this, state);
    }
    addDecryptionKey(key, keyId) {
      let s, kid;
      try {
        s = checkRtpDec(this, 'addDecryptionKey');
        if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'addDecryptionKey' on 'RTCRtpSFrameDecryptor': 1 argument required.");
        kid = parseKeyId(keyId);
      } catch (e) {
        return promiseReject(e);
      }
      const p = deriveSuiteMaterial(s.suite, key, kid).then((material) => {
        s.keys.set(kid, material);
      });
      s.pendingKeys = p.catch(() => {});
      return p;
    }
    removeDecryptionKey(keyId) {
      let s, kid;
      try {
        s = checkRtpDec(this, 'removeDecryptionKey');
        if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'removeDecryptionKey' on 'RTCRtpSFrameDecryptor': 1 argument required.");
        kid = parseKeyId(keyId);
      } catch (e) {
        return promiseReject(e);
      }
      s.keys.delete(kid);
      return promiseResolve(undefined);
    }
  }
  registerHandler(RTCRtpSFrameDecryptor, 'error', checkRtpDec);
  idl(RTCRtpSFrameDecryptor, 'RTCRtpSFrameDecryptor');

  const transformBridge = (v, role) => {
    const entry = role === 'sender' ? weakMapGet(rtpEncryptors, v) : weakMapGet(rtpDecryptors, v);
    if (!entry) return null;
    return entry;
  };

  return {
    RTCRtpSFrameEncryptor,
    RTCRtpSFrameDecryptor,
    RTCRtpSFrameEncrypter: RTCRtpSFrameEncryptor,
    RTCRtpSFrameDecrypter: RTCRtpSFrameDecryptor,
    SFrameEncryptorStream,
    SFrameDecryptorStream,
    SFrameEncrypterStream: SFrameEncryptorStream,
    SFrameDecrypterStream: SFrameDecryptorStream,
    SFrameTransformErrorEvent,
    transformBridge,
  };
})
