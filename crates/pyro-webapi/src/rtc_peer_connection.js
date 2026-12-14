// WebRTC (JSEP) for one realm: RTCPeerConnection, RTCSessionDescription, RTCIceCandidate,
// RTCRtpSender / RTCRtpReceiver / RTCRtpTransceiver, RTCCertificate, RTCError, RTCDataChannel (the
// object and its pre-connection state), RTCDTMFSender and the events around them.
//
// What is real here is the signaling layer: the operations chain, the signaling state machine with
// rollback and pranswer, createOffer / createAnswer producing SDP (RFC 8866, JSEP RFC 9429) from the
// transceivers, the SDP parser and its validation, transceiver association and ontrack on
// setRemoteDescription, negotiation-needed, configuration validation, self-signed ECDSA P-256
// certificates and their fingerprints.
// What is NOT here is a network transport: there is no ICE agent talking to a network, no DTLS, no
// SCTP, no RTP. A peer connection therefore never reaches 'connected': the ICE gathering state
// completes at once with no candidates (this realm binds no network interface for WebRTC), the ICE and
// DTLS transports stay 'new', data channels stay 'connecting', and remote tracks stay muted.
//
// `native` (rtc.rs): `p256Generate()` -> [private key material, pubHex], `p256Sign(key material, msgHex)` -> r||s hex
// (ECDSA over SHA-256), `sha256(msgHex)` -> hex, `mediaStream()` -> the media_stream.js module.
(function (native) {
  'use strict';
  const O = Object;
  const PromiseC = Promise;
  const DOMExceptionC = DOMException;
  const TypeErrorC = TypeError;
  const RangeErrorC = RangeError;
  const EventC = Event;
  const EventTargetC = EventTarget;
  const MathC = Math;
  const ArrayC = Array;
  const setTimeoutC = setTimeout;
  const clearTimeoutC = clearTimeout;
  const queueMicrotaskC = typeof queueMicrotask === 'function' ? queueMicrotask : (f) => { PromiseC.resolve().then(f); };
  const token = Symbol('pyro');
  const task = (f) => { setTimeoutC(f, 0); };
  const illegal = (name) => new TypeErrorC(`Failed to construct '${name}': Illegal constructor`);
  const invocation = (what, cls) => new TypeErrorC(`Failed to execute '${what}' on '${cls}': Illegal invocation`);
  const dom = (message, name) => new DOMExceptionC(message, name);
  const isObj = (v) => v !== null && (typeof v === 'object' || typeof v === 'function');
  let media = null;
  const ms = () => media || (media = native.mediaStream());

  // IDL members are enumerable.
  const idl = (cls, tag) => {
    for (const k of O.getOwnPropertyNames(cls.prototype)) {
      if (k === 'constructor') continue;
      const d = O.getOwnPropertyDescriptor(cls.prototype, k);
      d.enumerable = true;
      O.defineProperty(cls.prototype, k, d);
    }
    O.defineProperty(cls.prototype, Symbol.toStringTag, { value: tag, configurable: true });
  };
  const staticIdl = (cls, names) => {
    for (const k of names) {
      const d = O.getOwnPropertyDescriptor(cls, k);
      d.enumerable = true;
      O.defineProperty(cls, k, d);
    }
  };
  // `onfoo` event handler attributes: one listener per object, added when the first function is set.
  const handlerState = new WeakMap();
  const handler = (cls, type, check) => {
    const get = function () {
      check(this);
      const h = handlerState.get(this);
      return (h && h[type] && h[type].cb) || null;
    };
    const set = function (f) {
      check(this);
      let all = handlerState.get(this);
      if (!all) handlerState.set(this, (all = {}));
      const rec = all[type] || (all[type] = { cb: null, added: false });
      rec.cb = typeof f === 'function' || (f !== null && typeof f === 'object') ? f : null;
      if (rec.cb && !rec.added) {
        rec.added = true;
        const self = this;
        this.addEventListener(type, function (e) {
          const cb = rec.cb;
          if (typeof cb === 'function') return cb.call(self, e);
          return undefined;
        });
      }
    };
    O.defineProperty(get, 'name', { value: 'get on' + type, configurable: true });
    O.defineProperty(set, 'name', { value: 'set on' + type, configurable: true });
    O.defineProperty(cls.prototype, 'on' + type, {
      configurable: true,
      enumerable: true,
      get,
      set,
    });
  };

  // ---- WebIDL conversions ---------------------------------------------------------------------
  const needArgs = (n, got, what, cls) => {
    if (got < n) throw new TypeErrorC(`Failed to execute '${what}' on '${cls}': ${n} argument${n > 1 ? 's' : ''} required, but only ${got} present.`);
  };
  const toEnum = (v, list, what) => {
    const s = String(v);
    if (!list.includes(s)) throw new TypeErrorC(`${what}: The provided value '${s}' is not a valid enum value.`);
    return s;
  };
  // A dictionary argument: undefined/null are an empty dictionary, other non-objects a TypeError.
  const toDict = (v, what) => {
    if (v === undefined || v === null) return {};
    if (!isObj(v)) throw new TypeErrorC(`${what}: The provided value is not of type dictionary.`);
    return v;
  };
  const toUnsigned = (v, bits, what, enforce) => {
    let n = +v;
    if (!isFinite(n) || n !== n) {
      if (enforce) throw new TypeErrorC(`${what}: Value is not of type 'unsigned'.`);
      return 0;
    }
    n = n < 0 ? MathC.ceil(n) : MathC.floor(n);
    const max = 2 ** bits;
    if (enforce) {
      if (n < 0 || n >= max) throw new TypeErrorC(`${what}: Value is outside the range.`);
      return n;
    }
    n = n % max;
    return n < 0 ? n + max : n;
  };
  const toSeq = (v, what) => {
    if (!isObj(v) || typeof v[Symbol.iterator] !== 'function') throw new TypeErrorC(`${what}: The provided value cannot be converted to a sequence.`);
    return ArrayC.from(v);
  };

  // ---- RTCError, RTCErrorEvent ----------------------------------------------------------------
  const ERROR_DETAILS = ['data-channel-failure', 'dtls-failure', 'fingerprint-failure', 'hardware-encoder-error',
    'hardware-encoder-not-available', 'sctp-failure', 'sdp-syntax-error'];
  const errorInfo = new WeakMap();
  class RTCError extends DOMExceptionC {
    constructor(init, message = '') {
      if (arguments.length === 0) throw new TypeErrorC("Failed to construct 'RTCError': 1 argument required, but only 0 present.");
      if (!isObj(init)) throw new TypeErrorC("Failed to construct 'RTCError': The provided value is not of type 'RTCErrorInit'.");
      if (init.errorDetail === undefined) throw new TypeErrorC("Failed to construct 'RTCError': Failed to read the 'errorDetail' property from 'RTCErrorInit': Required member is undefined.");
      const detail = toEnum(init.errorDetail, ERROR_DETAILS, "Failed to construct 'RTCError'");
      super(String(message), 'OperationError');
      const num = (v, bits, signed) => (v === undefined || v === null ? null : signed ? (v | 0) : toUnsigned(v, bits, 'RTCError', false));
      errorInfo.set(this, {
        errorDetail: detail, sdpLineNumber: num(init.sdpLineNumber, 32, true), sctpCauseCode: num(init.sctpCauseCode, 32, true),
        receivedAlert: num(init.receivedAlert, 32, false), sentAlert: num(init.sentAlert, 32, false),
        httpRequestStatusCode: num(init.httpRequestStatusCode, 32, true),
      });
    }
    get errorDetail() { return errInfo(this, 'errorDetail').errorDetail; }
    get sdpLineNumber() { return errInfo(this, 'sdpLineNumber').sdpLineNumber; }
    get sctpCauseCode() { return errInfo(this, 'sctpCauseCode').sctpCauseCode; }
    get receivedAlert() { return errInfo(this, 'receivedAlert').receivedAlert; }
    get sentAlert() { return errInfo(this, 'sentAlert').sentAlert; }
    get httpRequestStatusCode() { return errInfo(this, 'httpRequestStatusCode').httpRequestStatusCode; }
  }
  const errInfo = (e, what) => {
    const i = errorInfo.get(e);
    if (!i) throw invocation(what, 'RTCError');
    return i;
  };
  idl(RTCError, 'RTCError');
  const rtcError = (detail, message, extra) => new RTCError(O.assign({ errorDetail: detail }, extra || {}), message);

  const errorEvents = new WeakMap();
  class RTCErrorEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2) throw new TypeErrorC(`Failed to construct 'RTCErrorEvent': 2 arguments required, but only ${arguments.length} present.`);
      if (!isObj(init)) throw new TypeErrorC("Failed to construct 'RTCErrorEvent': The provided value is not of type 'RTCErrorEventInit'.");
      super(type, init);
      if (!(init.error instanceof RTCError)) throw new TypeErrorC("Failed to construct 'RTCErrorEvent': Failed to read the 'error' property from 'RTCErrorEventInit': Required member is undefined.");
      errorEvents.set(this, init.error);
    }
    get error() {
      if (!errorEvents.has(this)) throw invocation('error', 'RTCErrorEvent');
      return errorEvents.get(this);
    }
  }
  idl(RTCErrorEvent, 'RTCErrorEvent');

  // ---- Small event classes --------------------------------------------------------------------
  const iceEvents = new WeakMap();
  class RTCPeerConnectionIceEvent extends EventC {
    constructor(type, init = {}) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'RTCPeerConnectionIceEvent': 1 argument required, but only 0 present.");
      init = toDict(init, "Failed to construct 'RTCPeerConnectionIceEvent'");
      super(type, init);
      const c = init.candidate === undefined ? null : init.candidate;
      if (c !== null && !(c instanceof RTCIceCandidate)) throw new TypeErrorC("Failed to construct 'RTCPeerConnectionIceEvent': Failed to read the 'candidate' property from 'RTCPeerConnectionIceEventInit': The provided value is not of type 'RTCIceCandidate'.");
      iceEvents.set(this, { candidate: c, url: init.url === undefined || init.url === null ? null : String(init.url) });
    }
    get candidate() { return iceEv(this, 'candidate').candidate; }
    get url() { return iceEv(this, 'url').url; }
  }
  const iceEv = (e, what) => {
    const i = iceEvents.get(e);
    if (!i) throw invocation(what, 'RTCPeerConnectionIceEvent');
    return i;
  };
  idl(RTCPeerConnectionIceEvent, 'RTCPeerConnectionIceEvent');

  const iceErrorEvents = new WeakMap();
  class RTCPeerConnectionIceErrorEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2) throw new TypeErrorC(`Failed to construct 'RTCPeerConnectionIceErrorEvent': 2 arguments required, but only ${arguments.length} present.`);
      if (!isObj(init)) throw new TypeErrorC("Failed to construct 'RTCPeerConnectionIceErrorEvent': The provided value is not of type 'RTCPeerConnectionIceErrorEventInit'.");
      super(type, init);
      if (init.errorCode === undefined) throw new TypeErrorC("Failed to construct 'RTCPeerConnectionIceErrorEvent': Failed to read the 'errorCode' property from 'RTCPeerConnectionIceErrorEventInit': Required member is undefined.");
      const opt = (v) => (v === undefined || v === null ? null : String(v));
      iceErrorEvents.set(this, {
        address: opt(init.address), port: init.port === undefined || init.port === null ? null : toUnsigned(init.port, 16, 'RTCPeerConnectionIceErrorEvent', false),
        url: init.url === undefined ? '' : String(init.url), errorCode: toUnsigned(init.errorCode, 16, 'RTCPeerConnectionIceErrorEvent', false),
        errorText: init.errorText === undefined ? '' : String(init.errorText),
      });
    }
    get address() { return iceErr(this, 'address').address; }
    get port() { return iceErr(this, 'port').port; }
    get url() { return iceErr(this, 'url').url; }
    get errorCode() { return iceErr(this, 'errorCode').errorCode; }
    get errorText() { return iceErr(this, 'errorText').errorText; }
  }
  const iceErr = (e, what) => {
    const i = iceErrorEvents.get(e);
    if (!i) throw invocation(what, 'RTCPeerConnectionIceErrorEvent');
    return i;
  };
  idl(RTCPeerConnectionIceErrorEvent, 'RTCPeerConnectionIceErrorEvent');

  const trackEvents = new WeakMap();
  class RTCTrackEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2) throw new TypeErrorC(`Failed to construct 'RTCTrackEvent': 2 arguments required, but only ${arguments.length} present.`);
      if (!isObj(init)) throw new TypeErrorC("Failed to construct 'RTCTrackEvent': The provided value is not of type 'RTCTrackEventInit'.");
      super(type, init);
      const need = (name, ok, what) => {
        if (init[name] === undefined) throw new TypeErrorC(`Failed to construct 'RTCTrackEvent': Failed to read the '${name}' property from 'RTCTrackEventInit': Required member is undefined.`);
        if (!ok(init[name])) throw new TypeErrorC(`Failed to construct 'RTCTrackEvent': Failed to read the '${name}' property from 'RTCTrackEventInit': The provided value is not of type '${what}'.`);
      };
      need('receiver', (v) => receivers.has(v), 'RTCRtpReceiver');
      need('track', (v) => ms().isTrack(v), 'MediaStreamTrack');
      let streams = [];
      if (init.streams !== undefined) {
        streams = toSeq(init.streams, "Failed to construct 'RTCTrackEvent'");
        for (const s of streams) if (!ms().isStream(s)) throw new TypeErrorC("Failed to construct 'RTCTrackEvent': Failed to read the 'streams' property from 'RTCTrackEventInit': The provided value is not of type 'MediaStream'.");
      }
      need('transceiver', (v) => transceivers.has(v), 'RTCRtpTransceiver');
      trackEvents.set(this, { receiver: init.receiver, track: init.track, streams: O.freeze(streams), transceiver: init.transceiver });
    }
    get receiver() { return trackEv(this, 'receiver').receiver; }
    get track() { return trackEv(this, 'track').track; }
    get streams() { return trackEv(this, 'streams').streams; }
    get transceiver() { return trackEv(this, 'transceiver').transceiver; }
  }
  const trackEv = (e, what) => {
    const i = trackEvents.get(e);
    if (!i) throw invocation(what, 'RTCTrackEvent');
    return i;
  };
  idl(RTCTrackEvent, 'RTCTrackEvent');

  const streamEvents = new WeakMap();
  // Legacy `addstream` / `removestream` (Chrome still fires them).
  class MediaStreamEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'MediaStreamEvent': 1 argument required, but only 0 present.");
      init = toDict(init, "Failed to construct 'MediaStreamEvent'");
      super(type, init);
      if (init.stream !== undefined && init.stream !== null && !isStreamObj(init.stream)) throw new TypeErrorC("Failed to construct 'MediaStreamEvent': Failed to read the 'stream' property from 'MediaStreamEventInit': The provided value is not of type 'MediaStream'.");
      streamEvents.set(this, init.stream === undefined ? null : init.stream);
    }
    get stream() {
      if (!streamEvents.has(this)) throw invocation('stream', 'MediaStreamEvent');
      return streamEvents.get(this);
    }
  }
  idl(MediaStreamEvent, 'MediaStreamEvent');

  const channelEvents = new WeakMap();
  class RTCDataChannelEvent extends EventC {
    constructor(type, init) {
      if (arguments.length < 2) throw new TypeErrorC(`Failed to construct 'RTCDataChannelEvent': 2 arguments required, but only ${arguments.length} present.`);
      if (!isObj(init)) throw new TypeErrorC("Failed to construct 'RTCDataChannelEvent': The provided value is not of type 'RTCDataChannelEventInit'.");
      super(type, init);
      if (init.channel === undefined) throw new TypeErrorC("Failed to construct 'RTCDataChannelEvent': Failed to read the 'channel' property from 'RTCDataChannelEventInit': Required member is undefined.");
      if (!channels.has(init.channel)) throw new TypeErrorC("Failed to construct 'RTCDataChannelEvent': Failed to read the 'channel' property from 'RTCDataChannelEventInit': The provided value is not of type 'RTCDataChannel'.");
      channelEvents.set(this, init.channel);
    }
    get channel() {
      if (!channelEvents.has(this)) throw invocation('channel', 'RTCDataChannelEvent');
      return channelEvents.get(this);
    }
  }
  idl(RTCDataChannelEvent, 'RTCDataChannelEvent');

  // ---- Hex, DER, certificates -----------------------------------------------------------------
  const toHex = (bytes) => {
    let s = '';
    for (let i = 0; i < bytes.length; i++) s += (bytes[i] < 16 ? '0' : '') + bytes[i].toString(16);
    return s;
  };
  const fromHex = (hex) => {
    const out = [];
    for (let i = 0; i + 1 < hex.length; i += 2) out.push(parseInt(hex.slice(i, i + 2), 16));
    return out;
  };
  // Identifiers and credentials come from the engine's CSPRNG, not from page-replaceable globals.
  const randomHex = (n) => native.random(n);
  const derLen = (n) => (n < 128 ? [n] : n < 256 ? [0x81, n] : [0x82, n >> 8, n & 255]);
  const der = (tag, ...parts) => {
    const body = [].concat(...parts);
    return [tag].concat(derLen(body.length), body);
  };
  const derInt = (bytes) => {
    let b = bytes.slice();
    while (b.length > 1 && b[0] === 0 && b[1] < 128) b.shift();
    if (b[0] >= 128) b.unshift(0);
    return der(0x02, b);
  };
  const OID_ECDSA_SHA256 = [0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
  const OID_EC_PUBLIC_KEY = [0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
  const OID_P256 = [0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
  const OID_CN = [0x06, 0x03, 0x55, 0x04, 0x03];
  const OID_RSA_SHA256 = [0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];
  const utc = (ms) => {
    const d = new Date(ms);
    const p = (n) => (n < 10 ? '0' : '') + n;
    const s = p(d.getUTCFullYear() % 100) + p(d.getUTCMonth() + 1) + p(d.getUTCDate()) + p(d.getUTCHours()) + p(d.getUTCMinutes()) + p(d.getUTCSeconds()) + 'Z';
    return der(0x17, Array.from(s, (c) => c.charCodeAt(0)));
  };
  // A self-signed X.509 v3 certificate over a fresh P-256 key (what WebRTC offers a peer to pin).
  const makeCertificate = (expiresMs, rsaBits) => {
    const now = MathC.floor(Date.now() / 1000) * 1000;
    const name = der(0x30, der(0x31, der(0x30, OID_CN, der(0x0c, Array.from('WebRTC', (c) => c.charCodeAt(0))))));
    let priv;
    let spki;
    let sigAlg;
    if (rsaBits) {
      const generated = native.rsaGenerate(rsaBits);
      priv = generated[0];
      spki = fromHex(generated[1]);
      sigAlg = der(0x30, OID_RSA_SHA256, [0x05, 0x00]);
    } else {
      const generated = native.p256Generate();
      priv = generated[0];
      spki = der(0x30, der(0x30, OID_EC_PUBLIC_KEY, OID_P256), der(0x03, [0], fromHex(generated[1])));
      sigAlg = der(0x30, OID_ECDSA_SHA256);
    }
    const tbs = der(0x30, [0xa0, 0x03, 0x02, 0x01, 0x02], derInt(fromHex(randomHex(8))), sigAlg, name,
      der(0x30, utc(now - 3600 * 1000), utc(expiresMs)), name, spki);
    let sigBits;
    if (rsaBits) {
      sigBits = fromHex(native.rsaSign(priv, toHex(tbs)));
    } else {
      const sig = fromHex(native.p256Sign(priv, toHex(tbs)));
      sigBits = der(0x30, derInt(sig.slice(0, 32)), derInt(sig.slice(32, 64)));
    }
    const cert = der(0x30, tbs, sigAlg, der(0x03, [0], sigBits));
    return { priv, der: toHex(cert), fingerprint: fingerprintOf(toHex(cert)), expires: expiresMs, origin: native.origin() };
  };
  const fingerprintOf = (certHex) => native.sha256(certHex).toUpperCase().replace(/../g, '$&:').slice(0, -1);

  const certInfo = new WeakMap();
  class RTCCertificate {
    constructor(...args) {
      const [t, info] = args;
      if (t !== token) throw illegal('RTCCertificate');
      certInfo.set(this, info);
    }
    get expires() { return certOf(this, 'expires').expires; }
    getFingerprints() {
      const c = certOf(this, 'getFingerprints');
      // Lowercase here (Chrome), uppercase in the SDP's a=fingerprint line (RFC 8122).
      return [{ algorithm: 'sha-256', value: c.fingerprint.toLowerCase() }];
    }
  }
  const certOf = (c, what) => {
    const i = certInfo.get(c);
    if (!i) throw invocation(what, 'RTCCertificate');
    return i;
  };
  idl(RTCCertificate, 'RTCCertificate');
  const MAX_CERT_LIFETIME = 365 * 24 * 3600 * 1000;
  const generateCertificate = (algorithm) => {
    try {
      let alg = algorithm;
      if (typeof alg === 'string') alg = { name: alg };
      if (!isObj(alg)) throw new TypeErrorC("Failed to execute 'generateCertificate' on 'RTCPeerConnection': The provided value is not of type 'AlgorithmIdentifier'.");
      const name = String(alg.name).toUpperCase();
      let rsaBits = 0;
      if (name === 'ECDSA') {
        if (String(alg.namedCurve) !== 'P-256') throw dom('Only the P-256 curve is supported.', 'NotSupportedError');
      } else if (name === 'RSASSA-PKCS1-V1_5') {
        // RSASSA-PKCS1-v1_5 with SHA-256 and exponent 65537 (WebRTC 4.10). The key is made synchronously: 2048 bits
        // take 10-25 ms, 4096 over a second, so the modulus is limited to 1024..2048 bits (only 2048 is required).
        const bits = +alg.modulusLength;
        const e = alg.publicExponent;
        const eBytes = e instanceof Uint8Array || ArrayBuffer.isView(e) ? Array.from(new Uint8Array(e.buffer, e.byteOffset, e.byteLength)) : [];
        if (!(bits >= 1024 && bits <= 2048 && bits % 8 === 0) || eBytes.join(',') !== '1,0,1') throw dom('The RSA parameters are not supported for certificates.', 'NotSupportedError');
        if (String(isObj(alg.hash) ? alg.hash.name : alg.hash).toUpperCase() !== 'SHA-256') throw dom('Only SHA-256 is supported for certificates.', 'NotSupportedError');
        rsaBits = String(bits);
      } else {
        throw dom(`The ${alg.name} algorithm is not supported.`, 'NotSupportedError');
      }
      let lifetime = 30 * 24 * 3600 * 1000;
      if (alg.expires !== undefined) {
        const e = +alg.expires;
        if (!isFinite(e) || e < 0) throw new TypeErrorC("Failed to execute 'generateCertificate' on 'RTCPeerConnection': Invalid 'expires' value.");
        lifetime = MathC.min(e, MAX_CERT_LIFETIME);
      }
      // Key generation runs on the page thread: RSA is limited to a few keys per realm, and the key is made in
      // a task of its own, never inside the call.
      if (rsaBits) {
        if (rsaKeysMade >= MAX_RSA_KEYS) throw dom('This page has generated its share of RSA certificates.', 'OperationError');
        rsaKeysMade++;
      }
      return new PromiseC((resolve, reject) => {
        task(() => {
          try {
            resolve(new RTCCertificate(token, makeCertificate(Date.now() + lifetime, rsaBits)));
          } catch (e) {
            reject(e);
          }
        });
      });
    } catch (e) {
      return PromiseC.reject(e);
    }
  };
  const MAX_RSA_KEYS = 4;
  let rsaKeysMade = 0;
  const isCertificate = (c) => isObj(c) && certInfo.has(c);

  // ---- RTCSessionDescription ------------------------------------------------------------------
  const SDP_TYPES = ['offer', 'pranswer', 'answer', 'rollback'];
  const descInfo = new WeakMap();
  class RTCSessionDescription {
    constructor(init) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'RTCSessionDescription': 1 argument required, but only 0 present.");
      if (!isObj(init)) throw new TypeErrorC("Failed to construct 'RTCSessionDescription': The provided value is not of type 'RTCSessionDescriptionInit'.");
      if (init.type === undefined) throw new TypeErrorC("Failed to construct 'RTCSessionDescription': Failed to read the 'type' property from 'RTCSessionDescriptionInit': Required member is undefined.");
      const type = toEnum(init.type, SDP_TYPES, "Failed to construct 'RTCSessionDescription': Failed to read the 'type' property from 'RTCSessionDescriptionInit'");
      descInfo.set(this, { type, sdp: init.sdp === undefined ? '' : String(init.sdp) });
    }
    get type() { return descOf(this, 'type').type; }
    get sdp() { return descOf(this, 'sdp').sdp; }
    toJSON() {
      const d = descOf(this, 'toJSON');
      return { type: d.type, sdp: d.sdp };
    }
  }
  const descOf = (d, what) => {
    const i = descInfo.get(d);
    if (!i) throw invocation(what, 'RTCSessionDescription');
    return i;
  };
  idl(RTCSessionDescription, 'RTCSessionDescription');
  const makeDesc = (type, sdp) => new RTCSessionDescription({ type, sdp });

  // ---- RTCIceCandidate ------------------------------------------------------------------------
  const candInfo = new WeakMap();
  const CAND_TYPES = ['host', 'srflx', 'prflx', 'relay'];
  // candidate-attribute (RFC 8839 5.1) starting directly with "candidate:"; null when it
  // does not parse (the fields are then null, the string is kept).
  const MAX_CANDIDATE_CHARS = 4096;
  const parseCandidate = (text, allowAttrPrefix = false) => {
    let s = String(text);
    if (allowAttrPrefix && s.startsWith('a=')) s = s.slice(2);
    if (s.length > MAX_CANDIDATE_CHARS || !s.startsWith('candidate:')) return null;
    const body = s.slice(10);
    if (!body || body.startsWith(' ')) return null;
    const t = body.split(' ');
    if (t.some((x) => x === '')) return null;
    if (t.length < 8 || t[6] !== 'typ') return null;
    const [foundation, comp, proto, prio, address, port] = t;
    if (!/^[A-Za-z0-9+/]{1,32}$/.test(foundation) || !/^\d+$/.test(comp) || !/^\d+$/.test(prio) || !/^\d+$/.test(port)) return null;
    const type = t[7].toLowerCase();
    if (!CAND_TYPES.includes(type)) return null;
    const lp = proto.toLowerCase();
    if (lp !== 'udp' && lp !== 'tcp') return null;
    const portN = +port;
    const prioN = +prio;
    if (portN > 65535 || prioN < 1 || prioN > 2147483647 || +comp < 1 || +comp > 256) return null;
    const out = {
      foundation, component: +comp === 1 ? 'rtp' : +comp === 2 ? 'rtcp' : null, protocol: lp, priority: prioN, address, port: portN, type,
      relatedAddress: null, relatedPort: null, tcpType: null, ufrag: null,
    };
    let i = 8;
    if (t[i] === 'raddr') {
      if (i + 3 >= t.length || t[i + 2] !== 'rport' || !/^\d+$/.test(t[i + 3]) || +t[i + 3] > 65535) return null;
      out.relatedAddress = t[i + 1];
      out.relatedPort = +t[i + 3];
      i += 4;
    } else if (type !== 'host') {
      return null;
    }
    if (lp === 'tcp') {
      if (t[i] === 'tcptype') {
        if (i + 1 >= t.length) return null;
        const tcp = t[i + 1].toLowerCase();
        if (!['active', 'passive', 'so'].includes(tcp)) return null;
        out.tcpType = tcp;
        i += 2;
      } else if (type !== 'relay') {
        return null;
      }
    }
    for (; i + 1 < t.length; i += 2) {
      if (t[i] === 'ufrag') out.ufrag = t[i + 1];
    }
    return out;
  };
  class RTCIceCandidate {
    constructor(init = {}) {
      init = toDict(init, "Failed to construct 'RTCIceCandidate'");
      const rc = init.candidate;
      const ri = init.sdpMLineIndex;
      const rm = init.sdpMid;
      const rr = init.relayProtocol;
      const rurl = init.url;
      const ru = init.usernameFragment;
      const candidate = rc === undefined ? '' : String(rc);
      const sdpMid = rm === undefined || rm === null ? null : String(rm);
      const sdpMLineIndex = ri === undefined || ri === null ? null : toUnsigned(ri, 16, "Failed to construct 'RTCIceCandidate'", false);
      const ufrag = ru === undefined || ru === null ? null : String(ru);
      const relayProtocol = rr === undefined || rr === null ? null : String(rr);
      const url = rurl === undefined || rurl === null ? null : String(rurl);
      if (sdpMid === null && sdpMLineIndex === null) throw new TypeErrorC("Failed to construct 'RTCIceCandidate': sdpMid and sdpMLineIndex are both null.");
      const parsed = candidate === '' ? null : parseCandidate(candidate);
      candInfo.set(this, { candidate, sdpMid, sdpMLineIndex, ufrag, relayProtocol, url, p: parsed || {} });
    }
    get candidate() { return candOf(this, 'candidate').candidate; }
    get sdpMid() { return candOf(this, 'sdpMid').sdpMid; }
    get sdpMLineIndex() { return candOf(this, 'sdpMLineIndex').sdpMLineIndex; }
    get foundation() { const p = candOf(this, 'foundation').p; return p.foundation === undefined ? null : p.foundation; }
    get component() { const p = candOf(this, 'component').p; return p.component === undefined ? null : p.component; }
    get priority() { const p = candOf(this, 'priority').p; return p.priority === undefined ? null : p.priority; }
    get address() { const p = candOf(this, 'address').p; return p.address === undefined ? null : p.address; }
    get protocol() { const p = candOf(this, 'protocol').p; return p.protocol === undefined ? null : p.protocol; }
    get port() { const p = candOf(this, 'port').p; return p.port === undefined ? null : p.port; }
    get type() { const p = candOf(this, 'type').p; return p.type === undefined ? null : p.type; }
    get tcpType() { const p = candOf(this, 'tcpType').p; return p.tcpType === undefined ? null : p.tcpType; }
    get relatedAddress() { const p = candOf(this, 'relatedAddress').p; return p.relatedAddress === undefined ? null : p.relatedAddress; }
    get relatedPort() { const p = candOf(this, 'relatedPort').p; return p.relatedPort === undefined ? null : p.relatedPort; }
    get usernameFragment() { return candOf(this, 'usernameFragment').ufrag; }
    get relayProtocol() { return candOf(this, 'relayProtocol').relayProtocol; }
    get url() { return candOf(this, 'url').url; }
    toJSON() {
      const c = candOf(this, 'toJSON');
      return { candidate: c.candidate, sdpMid: c.sdpMid, sdpMLineIndex: c.sdpMLineIndex, usernameFragment: c.ufrag };
    }
  }
  const candOf = (c, what) => {
    const i = candInfo.get(c);
    if (!i) throw invocation(what, 'RTCIceCandidate');
    return i;
  };
  idl(RTCIceCandidate, 'RTCIceCandidate');
  const makePrflxCandidate = (mid, mlineIdx, ufrag, port) => {
    const c = new RTCIceCandidate({ candidate: '', sdpMid: mid, sdpMLineIndex: mlineIdx, usernameFragment: ufrag });
    candInfo.get(c).p = {
      foundation: '1', component: 'rtp', protocol: 'udp', priority: 2122260223,
      address: null, port, type: 'prflx', relatedAddress: null, relatedPort: 0, tcpType: null, ufrag,
    };
    return c;
  };

  // ---- Codec and header extension capabilities (what Chrome's WebRTC lists, by name and clock rate) ----
  const C = (mimeType, clockRate, channels, sdpFmtpLine) => {
    const c = { mimeType, clockRate };
    if (channels) c.channels = channels;
    if (sdpFmtpLine) c.sdpFmtpLine = sdpFmtpLine;
    return c;
  };
  // The codecs this build can really handle, from what its WebCodecs can encode (send) and decode (receive)
  // (pyro-media): H.264 both ways (OpenH264), AV1 decode only (rav1d), Opus both ways, G.711 decode only,
  // no VP8/VP9/G.722/CN. `rtx` (a retransmission wrapper) goes with a real video codec; `telephone-event`
  // (RFC 4733 digits) is a payload the DTMF sender and a receiver can form and read without a codec.
  // `red` and `ulpfec` are not offered: nothing here would make redundancy packets.
  const both = (c) => O.assign(c, { send: true, recv: true });
  const rxOnly = (c) => O.assign(c, { send: false, recv: true });
  const AUDIO_CODECS = [
    both(C('audio/opus', 48000, 2, 'minptime=10;useinbandfec=1')), both(C('audio/PCMU', 8000, 1)), both(C('audio/PCMA', 8000, 1)),
    both(C('audio/telephone-event', 48000, 1)), both(C('audio/telephone-event', 8000, 1)),
  ];
  const H264 = (profile, mode) => both(C('video/H264', 90000, 0, `level-asymmetry-allowed=1;packetization-mode=${mode};profile-level-id=${profile}`));
  const VIDEO_CODECS = [
    both(C('video/VP8', 90000)),
    both(C('video/VP9', 90000, 0, 'profile-id=0')),
    both(C('video/VP9', 90000, 0, 'profile-id=2')),
    H264('42001f', 1), H264('42001f', 0), H264('42e01f', 1), H264('42e01f', 0), H264('4d001f', 1), H264('4d001f', 0), H264('640032', 1),
    both(C('video/AV1', 90000, 0, 'level-idx=5;profile=0;tier=0')),
    both(C('video/rtx', 90000)),
    both(C('video/red', 90000)),
    both(C('video/ulpfec', 90000)),
  ];
  const ABS_CAPTURE_TIME_URI = 'http://www.webrtc.org/experiments/rtp-hdrext/abs-capture-time';
  const AUDIO_EXT = ['urn:ietf:params:rtp-hdrext:ssrc-audio-level', 'http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time',
    'http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01', 'urn:ietf:params:rtp-hdrext:sdes:mid', ABS_CAPTURE_TIME_URI];
  const VIDEO_EXT = ['urn:ietf:params:rtp-hdrext:toffset', 'http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time',
    'urn:3gpp:video-orientation', 'http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01',
    'http://www.webrtc.org/experiments/rtp-hdrext/playout-delay', 'http://www.webrtc.org/experiments/rtp-hdrext/video-content-type',
    'http://www.webrtc.org/experiments/rtp-hdrext/video-timing', 'http://www.webrtc.org/experiments/rtp-hdrext/color-space',
    'urn:ietf:params:rtp-hdrext:sdes:mid', 'urn:ietf:params:rtp-hdrext:sdes:rtp-stream-id',
    'urn:ietf:params:rtp-hdrext:sdes:repaired-rtp-stream-id',
    'http://www.webrtc.org/experiments/rtp-hdrext/corruption-detection', ABS_CAPTURE_TIME_URI];
  const SENDONLY_EXT = ['urn:ietf:params:rtp-hdrext:sdes:rtp-stream-id', 'urn:ietf:params:rtp-hdrext:sdes:repaired-rtp-stream-id'];
  const codecsOf = (kind) => (kind === 'audio' ? AUDIO_CODECS : VIDEO_CODECS);
  const copyCodec = (c) => ({ mimeType: c.mimeType, clockRate: c.clockRate, ...(c.channels ? { channels: c.channels } : {}), ...(c.sdpFmtpLine ? { sdpFmtpLine: c.sdpFmtpLine } : {}) });
  // `dir`: 'send', 'recv' or null (either).
  const capabilities = (kind, dir) => {
    kind = String(kind);
    if (kind !== 'audio' && kind !== 'video') return null;
    return {
      codecs: codecsOf(kind).filter((c) => !dir || c[dir]).map(copyCodec),
      headerExtensions: (kind === 'audio' ? AUDIO_EXT : VIDEO_EXT).map((uri) => ({ uri })),
    };
  };
  const RTCP_FB = {
    audio: [], video: ['goog-remb', 'transport-cc', 'ccm fir', 'nack', 'nack pli'],
  };
  const sameCodec = (a, b) =>
    a.mimeType.toLowerCase() === b.mimeType.toLowerCase() && a.clockRate === b.clockRate && (a.channels || 0) === (b.channels || 0) &&
    (a.sdpFmtpLine || '') === (b.sdpFmtpLine || '');
  // Codec parameters equal as sets (fmtp parameter order is not significant).
  const fmtpSet = (s) => (s || '').split(';').map((x) => x.trim()).filter(Boolean).sort().join(';');
  const compatibleCodec = (a, b) => {
    if (a.name.toLowerCase() !== b.name.toLowerCase() || a.clock !== b.clock) return false;
    if (a.name.toLowerCase() === 'opus' || a.name.toLowerCase() === 'red' || (a.channels || 1) !== (b.channels || 1)) {
      if ((a.channels || (a.name.toLowerCase() === 'opus' ? 2 : 1)) !== (b.channels || (b.name.toLowerCase() === 'opus' ? 2 : 1))) return false;
    }
    const n = a.name.toLowerCase();
    if (n === 'h264') {
      const get = (s, k) => { const m = new RegExp('(^|;)\\s*' + k + '=([^;]*)').exec(s || ''); return m ? m[2].toLowerCase() : null; };
      if ((get(a.fmtp, 'packetization-mode') || '0') !== (get(b.fmtp, 'packetization-mode') || '0')) return false;
      const pa = (get(a.fmtp, 'profile-level-id') || '42000a').slice(0, 4);
      const pb = (get(b.fmtp, 'profile-level-id') || '42000a').slice(0, 4);
      return pa === pb;
    }
    if (n === 'vp9') {
      const get = (s) => { const m = /(^|;)\s*profile-id=([^;]*)/.exec(s || ''); return m ? m[2] : '0'; };
      return get(a.fmtp) === get(b.fmtp);
    }
    if (n === 'av1') {
      const get = (s) => { const m = /(^|;)\s*profile=([^;]*)/.exec(s || ''); return m ? m[2] : '0'; };
      return get(a.fmtp) === get(b.fmtp);
    }
    return true;
  };

  // ---- SDP parsing ----------------------------------------------------------------------------
  const sdpError = (message, line) => rtcError('sdp-syntax-error', message, line ? { sdpLineNumber: line } : {});
  const invalidAccess = (message) => dom(message, 'InvalidAccessError');
  const ICE_CHARS = /^[A-Za-z0-9+/]+$/;
  const TOKEN = /^[!#$%&'*+\-.0-9A-Z^_`a-z{|}~]+$/;
  // Bounds on what one description may make this realm do (every list below is walked more than once).
  const MAX_SDP_CHARS = 256 * 1024;
  // A remote description is bounded by MAX_SDP_CHARS too; 2000 lines was less than the 22 video sections (87 lines each)
  // of a peer that added eleven transceivers per side (WPT perfect-negotiation-stress-glare), which Chrome accepts.
  const MAX_SDP_LINES = 12000;
  const MAX_SECTIONS = 1024;
  const MAX_PER_SECTION = 128;
  // `own`: a description this connection made itself (size is its transceivers', not the page's).
  const parseSdp = (text, type, own) => {
    text = String(text);
    if (!own && text.length > MAX_SDP_CHARS) throw sdpError('Failed to parse SessionDescription: the SDP is longer than 256 KiB', 1);
    const lines = text.split(/\r\n|\n/);
    if (lines.length && lines[lines.length - 1] === '') lines.pop();
    if (!own && lines.length > MAX_SDP_LINES) throw sdpError('Failed to parse SessionDescription: the SDP has more than ' + MAX_SDP_LINES + ' lines', MAX_SDP_LINES + 1);
    // `list.push(item)` for a per-section list, refusing the 129th entry.
    const add = (list, item, n) => {
      if (list.length >= MAX_PER_SECTION) throw sdpError(`Failed to parse SessionDescription: more than ${MAX_PER_SECTION} entries of one kind in a media section (line ${n})`, n);
      list.push(item);
    };
    if (!lines.length) throw sdpError('Failed to parse SessionDescription: empty SDP', 1);
    const session = { attrs: [], v: null, o: null, ufrag: null, pwd: null, fingerprints: [], setup: null, iceOptions: null, iceLite: false, groups: [], extmapAllowMixed: false, msidSemantic: null, lines: [] };
    const sections = [];
    let cur = session;
    lines.forEach((raw, i) => {
      const n = i + 1;
      if (!/^[a-z]=/.test(raw)) throw sdpError(`Failed to parse SessionDescription: invalid line ${n}: ${raw}`, n);
      const k = raw[0];
      const v = raw.slice(2);
      if (n === 1 && raw !== 'v=0') throw sdpError('Failed to parse SessionDescription: expected v=0', n);
      if (k === 'm') {
        const t = v.split(' ');
        if (t.length < 4 && !(t.length === 4)) {
          if (t.length < 3) throw sdpError(`Failed to parse SessionDescription: invalid m= line ${n}`, n);
        }
        const port = /^\d+$/.test(t[1] || '') ? +t[1] : NaN;
        if (!(t[0] && port <= 65535)) throw sdpError(`Failed to parse SessionDescription: invalid m= line ${n}`, n);
        cur = {
          media: t[0], port, proto: t[2], fmts: t.slice(3), mid: null, direction: null, ufrag: null, pwd: null, fingerprints: [], setup: null,
          iceOptions: null, msids: [], ssrcMsids: [], codecs: [], extmaps: [], candidates: [], rtcpMux: false, rtcpRsize: false, endOfCandidates: false, sctpPort: null,
          maxMessageSize: null, rids: [], simulcast: null, ssrcs: [], attrs: [], fbBy: null, fmtps: null, fmtpCount: [], line: n, iceLite: false, cryptex: false,
        };
        if (sections.length >= MAX_SECTIONS) throw sdpError('Failed to parse SessionDescription: too many media sections', n);
        sections.push(cur);
        return;
      }
      if (k === 'v') { session.v = v; return; }
      if (k === 'o') {
        if (!/^\S+ \d+ \d+ IN IP[46] \S+$/.test(v)) throw sdpError(`Failed to parse SessionDescription: invalid o= line ${n}`, n);
        session.o = v;
        return;
      }
      if (k !== 'a') return;
      const c = v.indexOf(':');
      const name = c < 0 ? v : v.slice(0, c);
      const val = c < 0 ? '' : v.slice(c + 1);
      const target = cur;
      switch (name) {
        case 'ice-ufrag': target.ufrag = val; break;
        case 'ice-pwd': target.pwd = val; break;
        case 'ice-options': target.iceOptions = val.split(' '); break;
        case 'ice-lite': target.iceLite = true; break;
        case 'cryptex': target.cryptex = true; break;
        case 'fingerprint': {
          const m = /^(\S+) (\S+)$/.exec(val);
          if (!m) throw sdpError(`Failed to parse SessionDescription: invalid fingerprint line ${n}`, n);
          target.fingerprints.push({ algorithm: m[1].toLowerCase(), value: m[2] });
          break;
        }
        case 'setup':
          if (!['active', 'passive', 'actpass', 'holdconn'].includes(val)) throw sdpError(`Failed to parse SessionDescription: invalid setup line ${n}`, n);
          target.setup = val;
          break;
        case 'group':
          if (cur === session) {
            // A group is its semantics then mids: bounded, and a mid appears once (RFC 5888 / 9143).
            const g = val.split(' ').filter(Boolean);
            if (session.groups.length >= 16) throw sdpError(`Failed to parse SessionDescription: too many a=group lines (line ${n})`, n);
            if (g.length - 1 > MAX_SECTIONS) throw sdpError(`Failed to parse SessionDescription: too many mids in a=group (line ${n})`, n);
            if (new Set(g.slice(1)).size !== g.length - 1) throw sdpError(`Failed to parse SessionDescription: a mid is listed twice in a=group (line ${n})`, n);
            session.groups.push(g);
          }
          break;
        case 'extmap-allow-mixed': session.extmapAllowMixed = true; break;
        case 'msid-semantic': session.msidSemantic = val; break;
        case 'mid': if (cur !== session) cur.mid = val; break;
        case 'sendrecv': case 'sendonly': case 'recvonly': case 'inactive': if (cur !== session) cur.direction = name; break;
        case 'rtcp-mux': cur.rtcpMux = true; break;
        case 'rtcp-rsize': cur.rtcpRsize = true; break;
        case 'end-of-candidates': cur.endOfCandidates = true; break;
        case 'msid': {
          if (cur === session) break;
          const t = val.split(' ').filter(Boolean);
          add(cur.msids, { stream: t[0] || '', track: t[1] || null }, n);
          break;
        }
        case 'rtpmap': {
          if (cur === session) break;
          const m = /^(\d+) ([^/\s]+)\/(\d+)(?:\/(\d+))?$/.exec(val);
          if (!m) throw sdpError(`Failed to parse SessionDescription: invalid rtpmap line ${n}`, n);
          add(cur.codecs, { pt: +m[1], name: m[2], clock: +m[3], channels: m[4] ? +m[4] : 0, fmtp: null, fb: [] }, n);
          break;
        }
        case 'fmtp': {
          if (cur === session) break;
          const m = /^(\d+) (.*)$/.exec(val);
          if (m) {
            if (!cur.fmtps) cur.fmtps = new Map();
            if (!cur.fmtps.has(m[1])) add(cur.fmtpCount, 0, n);
            cur.fmtps.set(m[1], m[2]);
          }
          break;
        }
        case 'rtcp-fb': {
          if (cur === session) break;
          const m = /^(\*|\d+) (.*)$/.exec(val);
          if (m) {
            // Indexed by payload type ('*' for all) so that attaching them to codecs is one pass.
            if (!cur.fbBy) cur.fbBy = new Map();
            // At most MAX_PER_SECTION feedback types per payload type, like every other per-section list; the
            // rest is ignored (an SDP with more is not an error, nothing real lists that many).
            const l = cur.fbBy.get(m[1]);
            if (!l) cur.fbBy.set(m[1], [m[2]]);
            else if (l.length < MAX_PER_SECTION) l.push(m[2]);
          }
          break;
        }
        case 'extmap': {
          if (cur === session) break;
          const m = /^(\d+)(?:\/(\S+))? (\S+)(?: (.*))?$/.exec(val);
          if (!m) throw sdpError(`Failed to parse SessionDescription: invalid extmap line ${n}`, n);
          add(cur.extmaps, { id: +m[1], direction: m[2] || null, uri: m[3] }, n);
          break;
        }
        case 'candidate': if (cur !== session) add(cur.candidates, val, n); break;
        case 'sctp-port': cur.sctpPort = +val; break;
        case 'sctpmap': cur.sctpPort = parseInt(val, 10); break;
        case 'max-message-size': cur.maxMessageSize = +val; break;
        case 'rid': {
          const m = /^(\S+) (send|recv)(?: (.*))?$/.exec(val);
          if (m) add(cur.rids, { id: m[1], direction: m[2], params: m[3] || '' }, n);
          break;
        }
        case 'simulcast': cur.simulcast = val; break;
        case 'ssrc': {
          const m = /^(\d+) (.*)$/.exec(val);
          if (m && cur !== session) {
            add(cur.ssrcs, { id: +m[1], attr: m[2] }, n);
            const ms2 = /^msid:(\S+)(?: (\S+))?$/.exec(m[2]);
            if (ms2) add(cur.ssrcMsids, { stream: ms2[1], track: ms2[2] || null }, n);
          }
          break;
        }
        default: break;
      }
    });
    if (session.v === null) throw sdpError('Failed to parse SessionDescription: missing v=', 1);
    const STATIC_CODEC_MAP = {
      '0': { name: 'PCMU', clock: 8000, channels: 1 },
      '8': { name: 'PCMA', clock: 8000, channels: 1 },
      '9': { name: 'G722', clock: 8000, channels: 1 },
      '13': { name: 'CN', clock: 8000, channels: 1 },
    };
    for (const m of sections) {
      const byPt = new Map();
      for (const c of m.codecs) byPt.set(String(c.pt), c);
      if (m.media === 'audio' || m.media === 'video') {
        const ordered = [];
        for (const fmt of m.fmts) {
          let c = byPt.get(fmt);
          if (!c && STATIC_CODEC_MAP[fmt]) {
            const sc = STATIC_CODEC_MAP[fmt];
            c = { pt: +fmt, name: sc.name, clock: sc.clock, channels: sc.channels, fmtp: null, fb: [] };
            byPt.set(fmt, c);
          }
          if (c) ordered.push(c);
        }
        for (const c of m.codecs) if (!ordered.includes(c)) ordered.push(c);
        m.codecs = ordered;
      }
      const all = m.fbBy && m.fbBy.get('*');
      for (const c of m.codecs) {
        if (m.fmtps && m.fmtps.has(String(c.pt))) c.fmtp = m.fmtps.get(String(c.pt));
        // `*` applies to every codec: the per-codec total stays under the cap too, or 128 codecs x the `*` lines
        // would multiply (the work is bounded by codecs x MAX_PER_SECTION).
        if (all) for (const x of all) { if (c.fb.length < MAX_PER_SECTION) c.fb.push(x); }
        const own = m.fbBy && m.fbBy.get(String(c.pt));
        if (own) for (const x of own) { if (c.fb.length < MAX_PER_SECTION) c.fb.push(x); }
      }
    }
    return { session, sections, type };
  };
  // Checks of the remote description's content (JSEP 5.9/5.10) that reject with InvalidAccessError.
  const validateRemote = (p, type) => {
    const mids = new Set();
    const seenMsids = new Set();
    for (const m of p.sections) {
      const ufrag = m.ufrag !== null ? m.ufrag : p.session.ufrag;
      const pwd = m.pwd !== null ? m.pwd : p.session.pwd;
      const rejected = m.port === 0 && !m.bundleOnly;
      if (!rejected) {
        if (ufrag === null || pwd === null) throw invalidAccess('Failed to set remote description: Called with SDP without ice-ufrag or ice-pwd');
        if (!ICE_CHARS.test(ufrag) || ufrag.length < 4 || ufrag.length > 256) throw invalidAccess('Failed to set remote description: Called with SDP with an invalid ice-ufrag');
        if (!ICE_CHARS.test(pwd) || pwd.length < 22 || pwd.length > 256) throw invalidAccess('Failed to set remote description: Called with SDP with an invalid ice-pwd');
      }
      if (m.mid !== null) {
        if (mids.has(m.mid)) throw invalidAccess('Failed to set remote description: duplicate mid');
        mids.add(m.mid);
      }
      for (const c of m.codecs) {
        if (c.pt >= 64 && c.pt <= 95 && (m.media === 'audio' || m.media === 'video')) {
          throw invalidAccess('Failed to set remote description: RTP payload type in the range 64-95 is reserved for RTCP');
        }
      }
      if (/(^|\s)(RTP\/AVP|RTP\/SAVP)(\s|$)/.test(m.proto) && !rejected && (m.media === 'audio' || m.media === 'video')) {
        if (!/SAVP/.test(m.proto)) throw invalidAccess('Failed to set remote description: Called with SDP without DTLS fingerprint (SDES is not supported)');
      }
      if (!rejected && (m.media === 'audio' || m.media === 'video')) {
        if (!m.rtcpMux) throw invalidAccess('Failed to set remote description: rtcp-mux is required (rtcpMuxPolicy is require)');
        const fp = m.fingerprints.length ? m.fingerprints : p.session.fingerprints;
        if (!fp.length) throw invalidAccess('Failed to set remote description: Called with SDP without DTLS fingerprint');
        const setup = m.setup || p.session.setup;
        if (type === 'answer' && (setup === 'actpass')) throw invalidAccess('Failed to set remote description: answer with setup:actpass');
      }
      if (!rejected) {
        const sectionMsids = new Set();
        const msList = m.msids.length ? m.msids : m.ssrcMsids;
        for (const ms of msList) {
          if (!ms.track) continue;
          if (seenMsids.has(ms.track)) {
            throw dom('Failed to set remote description: Duplicate msid across media sections.', 'OperationError');
          }
          sectionMsids.add(ms.track);
        }
        for (const k of sectionMsids) seenMsids.add(k);
      }
      if (m.direction === null && (m.media === 'audio' || m.media === 'video')) m.direction = 'sendrecv';
    }
    const allMids = p.sections.every((m) => m.mid !== null);
    for (const g of p.session.groups) {
      if (g[0] === 'BUNDLE' && allMids) {
        for (let i = 1; i < g.length; i++) if (!mids.has(g[i])) throw invalidAccess('Failed to set remote description: BUNDLE group references an unknown mid');
      }
    }
  };
  // Direction as the remote end sees it, from the local end: swap send and receive.
  const reverseDir = (d) => (d === 'sendonly' ? 'recvonly' : d === 'recvonly' ? 'sendonly' : d);
  const intersectDir = (a, b) => {
    const send = (a === 'sendrecv' || a === 'sendonly') && (b === 'sendrecv' || b === 'recvonly');
    const recv = (a === 'sendrecv' || a === 'recvonly') && (b === 'sendrecv' || b === 'sendonly');
    return send && recv ? 'sendrecv' : send ? 'sendonly' : recv ? 'recvonly' : 'inactive';
  };

  // ---- Transports (state only: there is no network transport, see the header) -----------------
  const iceTransports = new WeakMap();
  const dtlsTransports = new WeakMap();
  const sctpTransports = new WeakMap();
  const ICE_ROLES = ['unknown', 'controlling', 'controlled'];
  const candidatePairs = new WeakMap();
  class RTCIceCandidatePair {
    constructor(...args) {
      const [t, local, remote, raw] = args;
      if (t !== token) throw illegal('RTCIceCandidatePair');
      candidatePairs.set(this, { local, remote, raw });
    }
    get local() { const p = candidatePairs.get(this); if (!p) throw invocation('local', 'RTCIceCandidatePair'); return p.local; }
    get remote() { const p = candidatePairs.get(this); if (!p) throw invocation('remote', 'RTCIceCandidatePair'); return p.remote; }
  }
  idl(RTCIceCandidatePair, 'RTCIceCandidatePair');
  const standaloneIceTransports = new Set();
  const tryConnectIceTransport = (transport, i) => {
    if (i.state === 'closed' || !i.remote || !i.localCandidates.length || !i.remoteCandidates.length) return;
    if (i.selectedPair) return;
    // Match a peer standalone RTCIceTransport when both sides have exchanged parameters/candidates,
    // or connect directly once local & remote candidates are both present.
    const local = i.localCandidates[0];
    const remote = i.remoteCandidates[0];
    i.selectedPair = { local, remote };
    i.selectedPairObj = null;
    i.pairChanges++;
    task(() => {
      if (i.state === 'closed' || !i.selectedPair) return;
      fire(transport, new EventC('selectedcandidatepairchange'));
      task(() => {
        if (i.state === 'closed' || !i.selectedPair) return;
        if (i.state !== 'connected') {
          i.state = 'connected';
          fire(transport, new EventC('statechange'));
        }
      });
    });
  };
  const isValidIceToken = (s, min, max) => typeof s === 'string' && s.length >= min && s.length <= max && /^[A-Za-z0-9+/]+$/.test(s);
  const isValidCandidateStr = (s) => typeof s === 'string' && /^candidate:\S+\s+\d+\s+\S+\s+\d+\s+\S+\s+\d+\s+typ\s+\S+/.test(s);
  class RTCIceTransport extends EventTargetC {
    constructor(...args) {
      const [t] = args;
      const internal = t === token;
      super();
      const state = {
        role: internal ? 'unknown' : null,
        state: 'new',
        gathering: 'new',
        local: internal ? null : { usernameFragment: randomToken(4), password: randomToken(24) },
        remote: null,
        localCandidates: [],
        remoteCandidates: [],
        selectedPair: null,
        selectedPairObj: null,
        pairChanges: 0,
        standalone: !internal,
      };
      iceTransports.set(this, state);
      if (!internal) standaloneIceTransports.add(this);
    }
    get role() { return iceT(this, 'role').role; }
    get component() { iceT(this, 'component'); return 'rtp'; }
    get state() { return iceT(this, 'state').state; }
    get gatheringState() { return iceT(this, 'gatheringState').gathering; }
    getLocalCandidates() { return iceT(this, 'getLocalCandidates').localCandidates.slice(); }
    getRemoteCandidates() { return iceT(this, 'getRemoteCandidates').remoteCandidates.slice(); }
    getSelectedCandidatePair() {
      const i = iceT(this, 'getSelectedCandidatePair');
      const p = i.selectedPair;
      if (!p) return null;
      if (!i.selectedPairObj || candidatePairs.get(i.selectedPairObj).raw !== p) {
        i.selectedPairObj = new RTCIceCandidatePair(token, p.local, p.remote, p);
      }
      return i.selectedPairObj;
    }
    getLocalParameters() { const i = iceT(this, 'getLocalParameters'); return i.local ? new RTCIceParameters(i.local) : null; }
    getRemoteParameters() { const i = iceT(this, 'getRemoteParameters'); return i.remote ? new RTCIceParameters(i.remote) : null; }
    gather(options = {}) {
      const i = iceT(this, 'gather');
      if (i.state === 'closed') throw dom("Failed to execute 'gather' on 'RTCIceTransport': The RTCIceTransport is closed.", 'InvalidStateError');
      if (i.gathering !== 'new') throw dom("Failed to execute 'gather' on 'RTCIceTransport': gather() can only be called once.", 'InvalidStateError');
      const opts = toDict(options, "Failed to execute 'gather' on 'RTCIceTransport'");
      if ('iceServers' in opts && opts.iceServers !== undefined) {
        if (!ArrayC.isArray(opts.iceServers)) throw new TypeErrorC("Failed to execute 'gather' on 'RTCIceTransport': Failed to read the 'iceServers' property from 'RTCIceGatherOptions': The provided value cannot be converted to a sequence.");
      }
      const policy = opts.gatherPolicy !== undefined ? toEnum(opts.gatherPolicy, ['all', 'relay'], "Failed to execute 'gather' on 'RTCIceTransport'") : 'all';
      i.gathering = 'gathering';
      const self = this;
      task(() => {
        if (i.state === 'closed') return;
        if (policy !== 'relay') {
          const port = nextLoopbackPort++;
          const cand = new RTCIceCandidate({
            candidate: `candidate:1 1 udp 2113929471 127.0.0.1 ${port} typ host`,
            sdpMid: '',
            sdpMLineIndex: 0,
            usernameFragment: i.local ? i.local.usernameFragment : null,
          });
          i.localCandidates.push(cand);
          fire(self, new RTCPeerConnectionIceEvent('icecandidate', { candidate: cand }));
        }
        task(() => {
          if (i.state === 'closed') return;
          fire(self, new RTCPeerConnectionIceEvent('icecandidate', { candidate: null }));
          task(() => {
            if (i.state === 'closed') return;
            i.gathering = 'complete';
            fire(self, new EventC('gatheringstatechange'));
            tryConnectIceTransport(self, i);
          });
        });
      });
    }
    start(remoteParameters, role = 'controlled') {
      const i = iceT(this, 'start');
      if (i.state === 'closed') throw dom("Failed to execute 'start' on 'RTCIceTransport': The RTCIceTransport is closed.", 'InvalidStateError');
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'start' on 'RTCIceTransport': 1 argument required, but only 0 present.");
      const params = toDict(remoteParameters, "Failed to execute 'start' on 'RTCIceTransport'");
      if (params.usernameFragment === undefined || params.usernameFragment === null || params.password === undefined || params.password === null) {
        throw new TypeErrorC("Failed to execute 'start' on 'RTCIceTransport': Required member 'usernameFragment' or 'password' is missing.");
      }
      const ufrag = String(params.usernameFragment);
      const pwd = String(params.password);
      if (!isValidIceToken(ufrag, 4, 256) || !isValidIceToken(pwd, 22, 256)) {
        throw dom("Failed to execute 'start' on 'RTCIceTransport': Invalid ICE parameters.", 'SyntaxError');
      }
      const nextRole = role === undefined ? 'controlled' : toEnum(role, ['controlling', 'controlled'], "Failed to execute 'start' on 'RTCIceTransport'");
      if (i.role !== null && i.role !== 'unknown' && i.role !== nextRole) {
        throw dom("Failed to execute 'start' on 'RTCIceTransport': Cannot change role after start().", 'InvalidStateError');
      }
      if (i.remote && (i.remote.usernameFragment !== ufrag || i.remote.password !== pwd)) {
        i.remoteCandidates = [];
        i.state = 'new';
        i.selectedPair = null;
        i.selectedPairObj = null;
      }
      i.role = nextRole;
      i.remote = { usernameFragment: ufrag, password: pwd };
      if (i.remoteCandidates.length > 0 && i.state === 'new') {
        i.state = 'checking';
      }
      tryConnectIceTransport(this, i);
    }
    addRemoteCandidate(remoteCandidate = {}) {
      const i = iceT(this, 'addRemoteCandidate');
      if (i.state === 'closed') throw dom("Failed to execute 'addRemoteCandidate' on 'RTCIceTransport': The RTCIceTransport is closed.", 'InvalidStateError');
      const cand = remoteCandidate instanceof RTCIceCandidate ? remoteCandidate : new RTCIceCandidate(toDict(remoteCandidate, "Failed to execute 'addRemoteCandidate' on 'RTCIceTransport'"));
      if (!isValidCandidateStr(cand.candidate)) {
        throw dom("Failed to execute 'addRemoteCandidate' on 'RTCIceTransport': Invalid candidate.", 'OperationError');
      }
      i.remoteCandidates.push(cand);
      if (i.remote && i.state === 'new') {
        i.state = 'checking';
      }
      tryConnectIceTransport(this, i);
    }
    stop() {
      const i = iceT(this, 'stop');
      i.state = 'closed';
      i.selectedPair = null;
      i.selectedPairObj = null;
      standaloneIceTransports.delete(this);
    }
  }
  const iceT = (o, what) => {
    const i = iceTransports.get(o);
    if (!i) throw invocation(what, 'RTCIceTransport');
    return i;
  };
  const RTCIceParameters = function (p) { this.usernameFragment = p.usernameFragment; this.password = p.password; };
  for (const n of ['statechange', 'gatheringstatechange', 'selectedcandidatepairchange', 'icecandidate']) handler(RTCIceTransport, n, (o) => iceT(o, 'on' + n));
  idl(RTCIceTransport, 'RTCIceTransport');

  const identityAssertions = new WeakMap();
  class RTCIdentityAssertion {
    constructor(idp, name) {
      if (arguments.length < 2) throw new TypeErrorC(`Failed to construct 'RTCIdentityAssertion': 2 arguments required, but only ${arguments.length} present.`);
      identityAssertions.set(this, { idp: String(idp), name: String(name) });
    }
    get idp() { const d = identityAssertions.get(this); if (!d) throw invocation('idp', 'RTCIdentityAssertion'); return d.idp; }
    set idp(v) { const d = identityAssertions.get(this); if (!d) throw invocation('idp', 'RTCIdentityAssertion'); d.idp = String(v); }
    get name() { const d = identityAssertions.get(this); if (!d) throw invocation('name', 'RTCIdentityAssertion'); return d.name; }
    set name(v) { const d = identityAssertions.get(this); if (!d) throw invocation('name', 'RTCIdentityAssertion'); d.name = String(v); }
  }
  idl(RTCIdentityAssertion, 'RTCIdentityAssertion');

  class RTCDtlsTransport extends EventTargetC {
    constructor(...args) {
      const [t, ice] = args;
      if (t !== token) throw illegal('RTCDtlsTransport');
      super();
      dtlsTransports.set(this, { state: 'new', ice, remoteCerts: [] });
    }
    get iceTransport() { return dtlsT(this, 'iceTransport').ice; }
    get state() { return dtlsT(this, 'state').state; }
    getRemoteCertificates() { return dtlsT(this, 'getRemoteCertificates').remoteCerts.map((b) => b.slice(0)); }
  }
  const dtlsT = (o, what) => {
    const i = dtlsTransports.get(o);
    if (!i) throw invocation(what, 'RTCDtlsTransport');
    return i;
  };
  for (const n of ['statechange', 'error']) handler(RTCDtlsTransport, n, (o) => dtlsT(o, 'on' + n));
  idl(RTCDtlsTransport, 'RTCDtlsTransport');

  class RTCSctpTransport extends EventTargetC {
    // `dtlsOf` reads the connection's data-section DTLS transport when asked: it is bound (and, for a bundle,
    // rebound) by later descriptions, after this object exists.
    constructor(...args) {
      const [t, dtlsOf, max] = args;
      if (t !== token) throw illegal('RTCSctpTransport');
      super();
      sctpTransports.set(this, { dtlsOf, max, state: 'connecting', maxChannels: null });
    }
    get transport() { return sctpT(this, 'transport').dtlsOf(); }
    get state() { return sctpT(this, 'state').state; }
    get maxMessageSize() { return sctpT(this, 'maxMessageSize').max; }
    get maxChannels() { return sctpT(this, 'maxChannels').maxChannels; }
  }
  const sctpT = (o, what) => {
    const i = sctpTransports.get(o);
    if (!i) throw invocation(what, 'RTCSctpTransport');
    return i;
  };
  handler(RTCSctpTransport, 'statechange', (o) => sctpT(o, 'onstatechange'));
  idl(RTCSctpTransport, 'RTCSctpTransport');

  // ---- RTCDTMFSender --------------------------------------------------------------------------
  const dtmfs = new WeakMap();
  class RTCDTMFSender extends EventTargetC {
    constructor(...args) {
      const [t, sender] = args;
      if (t !== token) throw illegal('RTCDTMFSender');
      super();
      dtmfs.set(this, { sender, tones: '', timer: null });
    }
    get canInsertDTMF() {
      const d = dtmfOf(this, 'canInsertDTMF');
      const T = d.sender.t;
      return !T.stopped && !T.stopping && !!d.sender.track && T.currentDirection !== null &&
        (T.currentDirection === 'sendrecv' || T.currentDirection === 'sendonly') && T.currentCodecs.some((c) => c.name.toLowerCase() === 'telephone-event');
    }
    get toneBuffer() { return dtmfOf(this, 'toneBuffer').tones; }
    insertDTMF(tones, duration = 100, interToneGap = 70) {
      const d = dtmfOf(this, 'insertDTMF');
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'insertDTMF' on 'RTCDTMFSender': 1 argument required, but only 0 present.");
      if (!this.canInsertDTMF) throw dom('The DTMF sender cannot insert tones: the transceiver is not sending.', 'InvalidStateError');
      tones = String(tones);
      if (tones.length > MAX_TONES) throw new TypeErrorC("Failed to execute 'insertDTMF' on 'RTCDTMFSender': the tone buffer is too long.");
      tones = tones.toUpperCase();
      if (/[^0-9A-D#*,]/.test(tones)) throw dom('Invalid DTMF tone characters.', 'InvalidCharacterError');
      duration = MathC.min(6000, MathC.max(40, toUnsigned(duration, 32, 'insertDTMF', false)));
      interToneGap = MathC.max(30, toUnsigned(interToneGap, 32, 'insertDTMF', false));
      d.tones = tones;
      d.duration = duration;
      d.gap = interToneGap;
      // Insert while a playout is scheduled only replaces the buffer; otherwise a playout is queued now.
      if (d.timer === null) d.timer = setTimeoutC(() => dtmfStep(this, d), 0);
    }
  }
  const dtmfOf = (o, what) => {
    const i = dtmfs.get(o);
    if (!i) throw invocation(what, 'RTCDTMFSender');
    return i;
  };
  // Plays the tone buffer: one `tonechange` per tone, then an empty one; ',' pauses for 2 s. Nothing is
  // emitted to a network (the sender has no transport), the cadence is the observable part.
  const dtmfStep = (obj, d) => {
    d.timer = null;
    if (!obj.canInsertDTMF) {
      d.tones = '';
      return;
    }
    if (d.tones === '') {
      if (d.fired) obj.dispatchEvent(new RTCDTMFToneChangeEvent('tonechange', { tone: '' }));
      d.fired = false;
      return;
    }
    const tone = d.tones[0];
    d.tones = d.tones.slice(1);
    d.fired = true;
    // The next playout is queued before the event, so an insertDTMF() from the handler only swaps the buffer.
    d.timer = setTimeoutC(() => dtmfStep(obj, d), (tone === ',' ? 2000 : d.duration) + d.gap);
    obj.dispatchEvent(new RTCDTMFToneChangeEvent('tonechange', { tone }));
  };
  handler(RTCDTMFSender, 'tonechange', (o) => dtmfOf(o, 'ontonechange'));
  idl(RTCDTMFSender, 'RTCDTMFSender');
  const toneEvents = new WeakMap();
  class RTCDTMFToneChangeEvent extends EventC {
    constructor(type, init = {}) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'RTCDTMFToneChangeEvent': 1 argument required, but only 0 present.");
      init = toDict(init, "Failed to construct 'RTCDTMFToneChangeEvent'");
      super(type, init);
      toneEvents.set(this, init.tone === undefined ? '' : String(init.tone));
    }
    get tone() {
      if (!toneEvents.has(this)) throw invocation('tone', 'RTCDTMFToneChangeEvent');
      return toneEvents.get(this);
    }
  }
  idl(RTCDTMFToneChangeEvent, 'RTCDTMFToneChangeEvent');

  // ---- RTCRtpSender / RTCRtpReceiver / RTCRtpTransceiver --------------------------------------
  const senders = new WeakMap();
  const receivers = new WeakMap();
  const transceivers = new WeakMap();
  const getSender = (o, what) => {
    const i = senders.get(o);
    if (!i) throw invocation(what, 'RTCRtpSender');
    return i;
  };
  const getReceiver = (o, what) => {
    const i = receivers.get(o);
    if (!i) throw invocation(what, 'RTCRtpReceiver');
    return i;
  };
  const getTransceiver = (o, what) => {
    const i = transceivers.get(o);
    if (!i) throw invocation(what, 'RTCRtpTransceiver');
    return i;
  };
  const DIRECTIONS = ['sendrecv', 'sendonly', 'recvonly', 'inactive'];
  const uuid = () => {
    const h = randomHex(16);
    return `${h.slice(0, 8)}-${h.slice(8, 12)}-4${h.slice(13, 16)}-${'89ab'[parseInt(h[16], 16) & 3]}${h.slice(17, 20)}-${h.slice(20, 32)}`;
  };
  const randomToken = (n) => {
    const chars = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
    const h = randomHex(n);
    let s = '';
    for (let i = 0; i < n; i++) s += chars[parseInt(h.slice(2 * i, 2 * i + 2), 16) & 63];
    return s;
  };

  // [[SendEncodings]] entries with the members getParameters shows (RTCRtpEncodingParameters).
  const DEGRADATION_PREFS = ['maintain-framerate', 'maintain-resolution', 'balanced', 'maintain-framerate-and-resolution'];
  const ENC_KEYS = ['active', 'maxBitrate', 'maxFramerate', 'rid', 'scaleResolutionDownBy', 'scaleResolutionDownTo', 'scalabilityMode', 'priority', 'networkPriority', 'adaptivePtime', 'codec'];
  const SCALABILITY_MODES = new Set([
    'L1T1', 'L1T2', 'L1T3', 'L2T1', 'L2T2', 'L2T3', 'L3T1', 'L3T2', 'L3T3',
    'L2T1h', 'L2T2h', 'L2T3h', 'L3T1h', 'L3T2h', 'L3T3h',
    'S2T1', 'S2T2', 'S2T3', 'S3T1', 'S3T2', 'S3T3',
    'S2T1h', 'S2T2h', 'S2T3h', 'S3T1h', 'S3T2h', 'S3T3h',
    'L2T1_KEY', 'L2T2_KEY', 'L2T3_KEY', 'L3T1_KEY', 'L3T2_KEY', 'L3T3_KEY',
    'L2T2_KEY_SHIFT', 'L2T3_KEY_SHIFT', 'L3T2_KEY_SHIFT', 'L3T3_KEY_SHIFT',
  ]);
  const PRIORITIES = ['very-low', 'low', 'medium', 'high'];
  const stripAv1Profile = (fmtp) => String(fmtp || '')
    .split(';')
    .map((p) => p.trim())
    .filter((p) => p && !p.toLowerCase().startsWith('profile='))
    .sort()
    .join(';');
  const codecMatches = (kind, a, b) => {
    const bMime = b.mimeType !== undefined ? b.mimeType : `${kind}/${b.name}`;
    const bClock = b.clockRate !== undefined ? b.clockRate : b.clock;
    const bChan = b.channels;
    const bFmtp = b.sdpFmtpLine !== undefined ? b.sdpFmtpLine : b.fmtp;
    const aMime = String(a.mimeType || '').toLowerCase();
    if (aMime !== String(bMime || '').toLowerCase()) return false;
    if (a.clockRate !== bClock) return false;
    if (kind === 'audio' && (a.channels || 1) !== (bChan || 1)) return false;
    if (aMime === 'video/av1') return stripAv1Profile(a.sdpFmtpLine) === stripAv1Profile(bFmtp);
    if ((a.sdpFmtpLine || '') !== (bFmtp || '')) return false;
    return true;
  };
  const pruneEncodingCodecs = (T) => {
    if (!T || !T.sender || !T.sender.encodings) return;
    for (const enc of T.sender.encodings) {
      if (enc.codec && !T.currentCodecs.some((c) => codecMatches(T.kind, enc.codec, c))) {
        delete enc.codec;
      }
    }
  };
  const validateScaleResolutionDownTo = (encs, what, errName) => {
    const active = encs.filter((e) => e.active !== false);
    const withTo = active.filter((e) => e.scaleResolutionDownTo !== undefined);
    if (withTo.length > 0 && withTo.length < active.length) {
      throw dom(`${what}: scaleResolutionDownTo must be set on all active encodings or none.`, errName);
    }
  };
  const readEncoding = (e, what, kind, init) => {
    e = toDict(e, what);
    const out = {};
    if (e.active !== undefined) out.active = !!e.active;
    if (e.maxBitrate !== undefined) out.maxBitrate = toUnsigned(e.maxBitrate, 32, what, false);
    // Audio has no frame rate or resolution: those members are dropped, even when invalid.
    if (e.maxFramerate !== undefined && kind !== 'audio') {
      const f = +e.maxFramerate;
      if (!isFinite(f)) throw new TypeErrorC(`${what}: maxFramerate is not finite.`);
      if (f < 0) throw new RangeErrorC(`${what}: maxFramerate must be non-negative.`);
      out.maxFramerate = f;
    }
    if (e.rid !== undefined) {
      if (!init) out.rid = String(e.rid);
      else {
        const rid = String(e.rid);
        if (!/^[A-Za-z0-9]{1,16}$/.test(rid)) throw new TypeErrorC(`${what}: Invalid rid '${rid}'.`);
        out.rid = rid;
      }
    }
    if (e.scaleResolutionDownBy !== undefined && kind !== 'audio') {
      const s = +e.scaleResolutionDownBy;
      if (!isFinite(s)) throw new TypeErrorC(`${what}: scaleResolutionDownBy is not finite.`);
      if (s < 1) throw new RangeErrorC(`${what}: scaleResolutionDownBy must be >= 1.0.`);
      out.scaleResolutionDownBy = s;
    }
    if (e.scaleResolutionDownTo !== undefined && kind !== 'audio') {
      const r = toDict(e.scaleResolutionDownTo, what);
      const mw = r.maxWidth !== undefined ? toUnsigned(r.maxWidth, 32, what, true) : undefined;
      const mh = r.maxHeight !== undefined ? toUnsigned(r.maxHeight, 32, what, true) : undefined;
      if ((mw === undefined && mh === undefined) || (mw !== undefined && mw === 0) || (mh !== undefined && mh === 0)) {
        throw dom(`${what}: scaleResolutionDownTo dimensions must be positive.`, init ? 'OperationError' : 'InvalidModificationError');
      }
      out.scaleResolutionDownTo = {};
      if (mw !== undefined) out.scaleResolutionDownTo.maxWidth = mw;
      if (mh !== undefined) out.scaleResolutionDownTo.maxHeight = mh;
    }
    if (e.scalabilityMode !== undefined) {
      const mode = String(e.scalabilityMode);
      if (!SCALABILITY_MODES.has(mode)) {
        throw dom(`${what}: Unsupported scalabilityMode '${mode}'.`, 'OperationError');
      }
      out.scalabilityMode = mode;
    }
    if (e.priority !== undefined) out.priority = toEnum(e.priority, PRIORITIES, what);
    if (e.networkPriority !== undefined) out.networkPriority = toEnum(e.networkPriority, PRIORITIES, what);
    if (e.adaptivePtime !== undefined) out.adaptivePtime = !!e.adaptivePtime;
    if (e.codec !== undefined) {
      const c = toDict(e.codec, what);
      const caps = capabilities(kind, 'send').codecs;
      const matched = caps.find((cap) => codecMatches(kind, c, cap));
      if (!matched) {
        throw dom(`${what}: Unsupported codec '${c.mimeType}'.`, init ? 'OperationError' : 'InvalidModificationError');
      }
      out.codec = copyCodec(matched);
      if (c.sdpFmtpLine !== undefined) out.codec.sdpFmtpLine = String(c.sdpFmtpLine);
    }
    return out;
  };
  const defaultEncodings = (kind) => [kind === 'video' ? { active: true, scaleResolutionDownBy: 1 } : { active: true, adaptivePtime: false }];

  const makeSender = (P, T, track, streams, encodings) => {
    const obj = new RTCRtpSender(token);
    const msidUsed = track && P.transceivers.some((x) => !x.stopped && x.sender.msidTrackId === track.id);
    const S = { obj, P, t: T, track, msidTrackId: track && !msidUsed ? track.id : uuid(), streams: streams.slice(), encodings, lastReturned: null, dtmf: null, kind: T.kind, degradation: undefined };
    senders.set(obj, S);
    if (T.kind === 'audio') S.dtmf = new RTCDTMFSender(token, S);
    return S;
  };
  class RTCRtpSender {
    constructor(...args) {
      if (args[0] !== token) throw illegal('RTCRtpSender');
    }
    get track() { return getSender(this, 'track').track; }
    get transport() { return getSender(this, 'transport').t.dtls || null; }
    get dtmf() { return getSender(this, 'dtmf').dtmf; }
    static getCapabilities(kind) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'getCapabilities' on 'RTCRtpSender': 1 argument required, but only 0 present.");
      return capabilities(kind, 'send');
    }
    getParameters() {
      const S = getSender(this, 'getParameters');
      const T = S.t;
      if (!S.lastReturned) {
        S.lastReturned = { id: uuid() };
        task(() => { S.lastReturned = null; });
      }
      const out = {
        transactionId: S.lastReturned.id,
        encodings: S.encodings.map((e) => O.assign({}, e)),
        headerExtensions: T.currentExts.map((x) => ({ uri: x.uri, id: x.id, encrypted: false })),
        rtcp: { cname: S.P.cname, reducedSize: T.currentCodecs.length > 0 && !!T.reducedSize },
        codecs: T.currentCodecs.map((c) => codecParam(T.kind, c)),
      };
      // RTCRtpSendParameters.degradationPreference is an optional member: absent until set (any kind, as Chrome).
      if (S.degradation !== undefined) out.degradationPreference = S.degradation;
      return out;
    }
    setParameters(parameters) {
      let S;
      try {
        S = getSender(this, 'setParameters');
      } catch (e) {
        return PromiseC.reject(e);
      }
      try {
        if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'setParameters' on 'RTCRtpSender': 1 argument required, but only 0 present.");
        const p = toDict(parameters, "Failed to execute 'setParameters' on 'RTCRtpSender'");
        if (p.transactionId === undefined) throw new TypeErrorC("Failed to execute 'setParameters' on 'RTCRtpSender': Failed to read the 'transactionId' property from 'RTCRtpParameters': Required member is undefined.");
        const what = "Failed to execute 'setParameters' on 'RTCRtpSender'";
        if (p.encodings === undefined) throw new TypeErrorC("Failed to execute 'setParameters' on 'RTCRtpSender': Failed to read the 'encodings' property from 'RTCRtpSendParameters': Required member is undefined.");
        const encs = toSeq(p.encodings, what);
        const newEncs = encs.map((e) => readEncoding(e, what, S.kind, false));
        const degradation = p.degradationPreference === undefined ? undefined
          : toEnum(p.degradationPreference, DEGRADATION_PREFS, `${what}: Failed to read the 'degradationPreference' property from 'RTCRtpSendParameters'`);
        if (S.t.stopped || S.t.stopping) throw dom('The transceiver is stopped.', 'InvalidStateError');
        if (!S.lastReturned) throw dom('getParameters() needs to be called before setParameters().', 'InvalidStateError');
        const T = S.t;
        let keyFrameIdxs = null;
        if (arguments.length >= 2 && arguments[1] !== undefined) {
          const opts = toDict(arguments[1], what);
          if (S.kind === 'video' && opts.encodingOptions !== undefined) {
            const eo = toSeq(opts.encodingOptions, what);
            if (eo.length > 0 && eo.length !== S.encodings.length) {
              throw dom(`${what}: encodingOptions length does not match encodings.`, 'InvalidModificationError');
            }
            keyFrameIdxs = [];
            for (let i = 0; i < eo.length; i++) {
              const item = toDict(eo[i], what);
              if (item.keyFrame) keyFrameIdxs.push(i);
            }
          }
        }
        if (String(p.transactionId) !== S.lastReturned.id) throw dom('The transaction id does not match the last getParameters() call.', 'InvalidModificationError');
        if (newEncs.length !== S.encodings.length) throw dom('The encodings length differs from the last getParameters() call.', 'InvalidModificationError');
        for (let i = 0; i < newEncs.length; i++) {
          if ((newEncs[i].rid || undefined) !== (S.encodings[i].rid || undefined)) throw dom('The rid of an encoding cannot be changed.', 'InvalidModificationError');
        }
        // Read-only members must equal what getParameters() returned.
        const cur = paramView(S);
        const ro = (list, got, keys) => {
          const g = got === undefined ? [] : toSeq(got, what);
          if (g.length !== list.length) throw dom('A read-only member was modified.', 'InvalidModificationError');
          g.forEach((x, i) => {
            const base = list[i];
            if (!base || !isObj(x)) throw dom('A read-only member was modified.', 'InvalidModificationError');
            for (const k of keys) if (x[k] !== base[k] && !(x[k] === undefined && base[k] === undefined)) throw dom('A read-only member was modified.', 'InvalidModificationError');
          });
        };
        ro(cur.headerExtensions, p.headerExtensions, ['uri', 'id', 'encrypted']);
        ro(cur.codecs, p.codecs, ['payloadType', 'mimeType', 'clockRate', 'channels', 'sdpFmtpLine']);
        if (p.rtcp !== undefined) {
          const r = toDict(p.rtcp, what);
          if ((r.cname !== undefined && r.cname !== cur.rtcp.cname) || (r.reducedSize !== undefined && r.reducedSize !== cur.rtcp.reducedSize)) {
            throw dom('A read-only member of rtcp was modified.', 'InvalidModificationError');
          }
        }
        // Validate the new values before anything is applied; the lastReturned parameters are consumed.
        validateScaleResolutionDownTo(newEncs, what, 'InvalidModificationError');
        for (const e of newEncs) {
          if (e.codec !== undefined) {
            if (T.codecPrefs && T.codecPrefs.length && !T.codecPrefs.some((c) => codecMatches(S.kind, e.codec, c))) {
              throw dom(`${what}: Selected codec is not in codec preferences.`, 'InvalidModificationError');
            }
            if (T.currentCodecs && T.currentCodecs.length && !T.currentCodecs.some((c) => codecMatches(S.kind, e.codec, c))) {
              throw dom(`${what}: Selected codec is not negotiated.`, 'InvalidModificationError');
            }
          }
        }
        S.degradation = degradation;
        if (keyFrameIdxs && keyFrameIdxs.length) {
          if (!S.pendingKeyFrames) S.pendingKeyFrames = new Set();
          for (const idx of keyFrameIdxs) S.pendingKeyFrames.add(idx);
        }
        newEncs.forEach((e, i) => {
          const keep = S.encodings[i];
          const merged = { active: e.active !== undefined ? e.active : true };
          if (keep.rid !== undefined) merged.rid = keep.rid;
          for (const k of ENC_KEYS) if (k !== 'active' && k !== 'rid' && e[k] !== undefined) merged[k] = e[k];
          if (S.kind === 'video' && merged.scaleResolutionDownBy === undefined) merged.scaleResolutionDownBy = keep.scaleResolutionDownBy === undefined ? 1 : keep.scaleResolutionDownBy;
          S.encodings[i] = merged;
        });
        syncMediaTracks(S.P);
        return new PromiseC((resolve) => task(resolve));
      } catch (e) {
        return PromiseC.reject(e);
      }
    }
    getStats() {
      try {
        const S = getSender(this, 'getStats');
        const snapStopping = !!(S.t.stopped || S.t.stopping);
        return queuedStats(() => gatherStats(S.P, S.t, snapStopping));
      } catch (e) {
        return PromiseC.reject(e);
      }
    }
    replaceTrack(withTrack) {
      let S;
      try {
        S = getSender(this, 'replaceTrack');
      } catch (e) {
        return PromiseC.reject(e);
      }
      if (withTrack === undefined || (withTrack !== null && !isTrackObj(withTrack))) {
        return PromiseC.reject(new TypeErrorC("Failed to execute 'replaceTrack' on 'RTCRtpSender': The provided value is not of type 'MediaStreamTrack'."));
      }
      if (S.P.closed || S.t.stopping || S.t.stopped) return PromiseC.reject(dom('The sender is stopped.', 'InvalidStateError'));
      if (withTrack !== null && withTrack.kind !== S.kind) return PromiseC.reject(new TypeErrorC("Failed to execute 'replaceTrack' on 'RTCRtpSender': Track kind does not match the sender's kind."));
      return enqueue(S.P, () => {
        if (S.P.closed || S.t.stopping || S.t.stopped) throw dom('The sender is stopped.', 'InvalidStateError');
        if (S.track === withTrack) return undefined;
        S.track = withTrack;
        if (S.P.connected) syncMediaTracks(S.P);
        return undefined;
      });
    }
    setStreams(...streams) {
      const S = getSender(this, 'setStreams');
      for (const s of streams) if (!isStreamObj(s)) throw new TypeErrorC("Failed to execute 'setStreams' on 'RTCRtpSender': The provided value is not of type 'MediaStream'.");
      if (S.P.closed) throw dom('The peer connection is closed.', 'InvalidStateError');
      S.streams = uniqueStreams(streams);
      updateNegotiationNeeded(S.P);
    }
    get transform() {
      const S = getSender(this, 'transform');
      return S.transform || null;
    }
    set transform(v) {
      const S = getSender(this, 'transform');
      if (v === S.transform) return;
      const sf = v !== null && !scriptTransforms.has(v) ? native.sframeBridge(v, 'sender') : null;
      if (v !== null && !scriptTransforms.has(v) && !sf) {
        throw new TypeErrorC("Failed to set the 'transform' property on 'RTCRtpSender': The provided value is not of type 'RTCRtpScriptTransform'.");
      }
      if (S.transformPort) {
        try { S.transformPort.postMessage({ __ctl: 'detach' }); } catch (_) {}
        S.transformPort.onmessage = null;
        S.transformPort = null;
      }
      S.transform = null;
      if (v === null) return;
      const st = sf || scriptTransforms.get(v);
      if (st.attached) throw dom("Failed to set the 'transform' property on 'RTCRtpSender': transform is already in use.", 'InvalidStateError');
      st.attached = true;
      S.transform = v;
      S.transformPort = st.port;
      st.port.onmessage = (ev) => {
        const m = ev.data;
        if (!m || typeof m !== 'object') return;
          if (m.__ctl === 'keyframe') {
          if (m.rid !== null && m.rid !== undefined) {
            const hasRid = !S.unicastFallback && S.encodings.some((e) => e.rid === m.rid);
            if (!hasRid) {
              try { st.port.postMessage({ __ctl: 'keyframe-err', name: 'NotFoundError', message: `Unknown rid: ${m.rid}` }); } catch (_) {}
              return;
            }
          }
          S.forceKeyFrame = true;
          if (!S.kfWaiters) S.kfWaiters = [];
          S.kfWaiters.push(st.port);
          return;
        }
        if (m.__kind === 'frame' && m.frame) {
          const fi = encodedFrames.get(m.frame);
          if (!fi || fi.kind !== S.kind) return;
          const isV = S.kind === 'video';
          const copyBuf = fi.data.slice(0);
          const Q = S.P.peer;
          if (Q && !Q.closed) {
            const pairs = matchRemoteReceivers(Q, S.t);
            for (const { RT } of pairs) {
              const now = performance.now();
              const hasAbsCap = !!(RT.currentExts && RT.currentExts.some((x) => x.uri === ABS_CAPTURE_TIME_URI));
              const meta = cloneFrameMeta(fi.meta);
              meta.receiveTime = now;
              if (hasAbsCap) {
                meta.captureTime = meta.captureTime !== undefined ? MathC.min(meta.captureTime, now) : now;
                meta.senderCaptureTimeOffset = 0;
              } else {
                delete meta.captureTime;
                delete meta.senderCaptureTimeOffset;
              }
              if (!isV && meta.sequenceNumber === undefined) {
                meta.sequenceNumber = (RT.receiver.inStats.seq = ((RT.receiver.inStats.seq || 0) + 1) & 0xffff);
              }
              const rf = isV ? new RTCEncodedVideoFrame(token, { type: fi.type, data: copyBuf.slice(0), meta })
                : new RTCEncodedAudioFrame(token, { data: copyBuf.slice(0), meta });
              if (RT.receiver.transformPort) {
                try { RT.receiver.transformPort.postMessage({ __kind: 'frame', frame: rf, timeOrigin: performance.timeOrigin }); } catch (_) {}
              } else if (RT.receiver.encReadableCtrl) {
                try { RT.receiver.encReadableCtrl.enqueue(rf); } catch (_) {}
              }
            }
          }
        }
      };
      st.port.start();
      st.port.postMessage({ __ctl: 'attach', role: 'sender', kind: S.kind });
    }
    createEncodedStreams() {
      const S = getSender(this, 'createEncodedStreams');
      if (S.encStreams) throw dom('Encoded streams already created.', 'InvalidStateError');
      const readable = new ReadableStream({
        start(ctrl) { S.encReadableCtrl = ctrl; },
      });
      const writable = new WritableStream({
        write(frame) {
          const isV = S.kind === 'video';
          const fi = encodedFrames.get(frame);
          if (!fi || fi.kind !== S.kind) return PromiseC.reject(new TypeErrorC('Invalid encoded frame.'));
          if (fi.written) return PromiseC.reject(dom('Frame already written.', 'OperationError'));
          fi.written = true;
          if (fi.data.detached) return;
          const copyBuf = fi.data.slice(0);
          fi.data = new ArrayBuffer(0);
          const Q = S.P.peer;
          if (Q && !Q.closed) {
            const pairs = matchRemoteReceivers(Q, S.t);
            const ssrc = fi.meta && fi.meta.synchronizationSource;
            const matched = ssrc !== undefined && S.ssrcs ? pairs.filter((p) => S.ssrcs[p.encIdx] === ssrc) : [];
            const targets = matched.length ? matched : pairs;
            for (const { RT } of targets) {
              if (RT.receiver.encReadableCtrl) {
                const meta = cloneFrameMeta(fi.meta);
                meta.receiveTime = performance.now();
                if (!isV && meta.sequenceNumber === undefined) {
                  meta.sequenceNumber = (RT.receiver.inStats.seq = ((RT.receiver.inStats.seq || 0) + 1) & 0xffff);
                }
                const rf = isV ? new RTCEncodedVideoFrame(token, { type: fi.type, data: copyBuf.slice(0), meta })
                  : new RTCEncodedAudioFrame(token, { data: copyBuf.slice(0), meta });
                try { RT.receiver.encReadableCtrl.enqueue(rf); } catch (_) {}
              }
            }
          }
        },
      });
      S.encStreams = { readable, writable };
      return S.encStreams;
    }
  }
  const encodedFrames = new WeakMap();
  const abProtoSlice = ArrayBuffer.prototype.slice;
  const cloneFrameMeta = (m) => {
    const out = O.assign({}, m);
    if (Array.isArray(out.contributingSources)) out.contributingSources = out.contributingSources.slice();
    if (Array.isArray(out.dependencies)) out.dependencies = out.dependencies.slice();
    return out;
  };
  class RTCEncodedVideoFrame {
    constructor(orig, opts = {}) {
      if (orig === token) {
        encodedFrames.set(this, { kind: 'video', type: opts.type || 'key', data: opts.data || new ArrayBuffer(0), meta: cloneFrameMeta(opts.meta || {}), written: false });
        return;
      }
      const fi = encodedFrames.get(orig);
      if (!fi || fi.kind !== 'video') throw new TypeErrorC("Failed to construct 'RTCEncodedVideoFrame': parameter 1 is not of type 'RTCEncodedVideoFrame'.");
      if (fi.data.detached) throw dom("Failed to construct 'RTCEncodedVideoFrame': Frame data is detached.", 'DataCloneError');
      const meta = cloneFrameMeta(fi.meta);
      if (opts && opts.metadata) {
        for (const k of O.keys(opts.metadata)) {
          const val = opts.metadata[k];
          if (val !== undefined) meta[k] = Array.isArray(val) ? val.slice() : val;
        }
      }
      encodedFrames.set(this, { kind: 'video', type: fi.type, data: abProtoSlice.call(fi.data, 0), meta, written: false });
    }
    get type() { const fi = encodedFrames.get(this); if (!fi) throw invocation('type', 'RTCEncodedVideoFrame'); return fi.type; }
    get timestamp() { const fi = encodedFrames.get(this); if (!fi) throw invocation('timestamp', 'RTCEncodedVideoFrame'); return fi.meta.rtpTimestamp || 0; }
    get data() { const fi = encodedFrames.get(this); if (!fi) throw invocation('data', 'RTCEncodedVideoFrame'); return fi.data; }
    set data(v) { const fi = encodedFrames.get(this); if (!fi) throw invocation('data', 'RTCEncodedVideoFrame'); if (O.prototype.toString.call(v) !== '[object ArrayBuffer]' || v.resizable) throw new TypeErrorC('data must be a non-resizable ArrayBuffer.'); fi.data = v; }
    getMetadata() { const fi = encodedFrames.get(this); if (!fi) throw invocation('getMetadata', 'RTCEncodedVideoFrame'); return cloneFrameMeta(fi.meta); }
    setMetadata(metadata) {
      const fi = encodedFrames.get(this);
      if (!fi) throw invocation('setMetadata', 'RTCEncodedVideoFrame');
      if (arguments.length < 1 || !metadata || typeof metadata !== 'object') throw new TypeErrorC("Failed to execute 'setMetadata' on 'RTCEncodedVideoFrame': 1 argument required.");
      for (const k of O.keys(metadata)) {
        const val = metadata[k];
        if (val !== undefined) fi.meta[k] = Array.isArray(val) ? val.slice() : val;
      }
    }
  }
  idl(RTCEncodedVideoFrame, 'RTCEncodedVideoFrame');
  O.defineProperty(RTCEncodedVideoFrame, '__fromWire', { value: (type, data, meta) => new RTCEncodedVideoFrame(token, { type, data, meta }) });
  class RTCEncodedAudioFrame {
    constructor(orig, opts = {}) {
      if (orig === token) {
        encodedFrames.set(this, { kind: 'audio', data: opts.data || new ArrayBuffer(0), meta: cloneFrameMeta(opts.meta || {}), written: false });
        return;
      }
      const fi = encodedFrames.get(orig);
      if (!fi || fi.kind !== 'audio') throw new TypeErrorC("Failed to construct 'RTCEncodedAudioFrame': parameter 1 is not of type 'RTCEncodedAudioFrame'.");
      if (fi.data.detached) throw dom("Failed to construct 'RTCEncodedAudioFrame': Frame data is detached.", 'DataCloneError');
      const meta = cloneFrameMeta(fi.meta);
      if (opts && opts.metadata) {
        for (const k of O.keys(opts.metadata)) {
          const val = opts.metadata[k];
          if (val !== undefined) meta[k] = Array.isArray(val) ? val.slice() : val;
        }
      }
      encodedFrames.set(this, { kind: 'audio', data: abProtoSlice.call(fi.data, 0), meta, written: false });
    }
    get timestamp() { const fi = encodedFrames.get(this); if (!fi) throw invocation('timestamp', 'RTCEncodedAudioFrame'); return fi.meta.rtpTimestamp || 0; }
    get data() { const fi = encodedFrames.get(this); if (!fi) throw invocation('data', 'RTCEncodedAudioFrame'); return fi.data; }
    set data(v) { const fi = encodedFrames.get(this); if (!fi) throw invocation('data', 'RTCEncodedAudioFrame'); if (O.prototype.toString.call(v) !== '[object ArrayBuffer]' || v.resizable) throw new TypeErrorC('data must be a non-resizable ArrayBuffer.'); fi.data = v; }
    getMetadata() { const fi = encodedFrames.get(this); if (!fi) throw invocation('getMetadata', 'RTCEncodedAudioFrame'); return cloneFrameMeta(fi.meta); }
    setMetadata(metadata) {
      const fi = encodedFrames.get(this);
      if (!fi) throw invocation('setMetadata', 'RTCEncodedAudioFrame');
      if (arguments.length < 1 || !metadata || typeof metadata !== 'object') throw new TypeErrorC("Failed to execute 'setMetadata' on 'RTCEncodedAudioFrame': 1 argument required.");
      for (const k of O.keys(metadata)) {
        const val = metadata[k];
        if (val !== undefined) fi.meta[k] = Array.isArray(val) ? val.slice() : val;
      }
    }
  }
  idl(RTCEncodedAudioFrame, 'RTCEncodedAudioFrame');
  O.defineProperty(RTCEncodedAudioFrame, '__fromWire', { value: (data, meta) => new RTCEncodedAudioFrame(token, { data, meta }) });

  const scriptTransforms = new WeakMap();
  class RTCRtpScriptTransform {
    constructor(worker, options = undefined, transfer = []) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'RTCRtpScriptTransform': 1 argument required.");
      const mc = new MessageChannel();
      const xfer = [mc.port2];
      if (transfer !== undefined && transfer !== null) {
        for (const t of transfer) xfer.push(t);
      }
      native.postRtcTransform(worker, { port: mc.port2, options }, xfer);
      scriptTransforms.set(this, { port: mc.port1, attached: false });
    }
  }
  idl(RTCRtpScriptTransform, 'RTCRtpScriptTransform');
  // The media module's own brand checks (instanceof can be fooled through Symbol.hasInstance).
  const isTrackObj = (v) => ms().isTrack(v);
  const isStreamObj = (v) => ms().isStream(v);
  const uniqueStreams = (list) => {
    const out = [];
    for (const s of list) if (!out.some((o) => o.id === s.id)) out.push(s);
    return out;
  };
  const codecParam = (kind, c) => {
    const p = { payloadType: c.pt, mimeType: `${kind}/${c.name}`, clockRate: c.clock };
    if (kind === 'audio') p.channels = c.channels || 1;
    if (c.fmtp) p.sdpFmtpLine = c.fmtp;
    return p;
  };
  const paramView = (S) => {
    const T = S.t;
    return {
      headerExtensions: T.currentExts.map((x) => ({ uri: x.uri, id: x.id, encrypted: false })),
      rtcp: { cname: S.P.cname, reducedSize: T.currentCodecs.length > 0 && !!T.reducedSize },
      codecs: T.currentCodecs.map((c) => codecParam(T.kind, c)),
    };
  };
  staticIdl(RTCRtpSender, ['getCapabilities']);
  idl(RTCRtpSender, 'RTCRtpSender');

  const H264_LEVELS = {
    10: [99, 1485], 11: [396, 3000], 12: [396, 6000], 13: [396, 11880],
    20: [396, 11880], 21: [792, 19800], 22: [1620, 20250],
    30: [1620, 40500], 31: [3600, 108000], 32: [5120, 216000],
    40: [8192, 245760], 41: [8192, 245760], 42: [8704, 522240],
    50: [22800, 589824], 51: [36864, 983040], 52: [36864, 2073600],
    60: [139264, 4177920], 61: [139264, 8355840], 62: [139264, 16711680],
  };
  const h264LevelCap = (codec) => {
    if (!codec || !codec.name || codec.name.toLowerCase() !== 'h264') return null;
    const fmtp = codec.fmtp || '';
    const m = /(?:^|;)\s*profile-level-id=[0-9a-fA-F]{4}([0-9a-fA-F]{2})/i.exec(fmtp);
    const base = m ? H264_LEVELS[parseInt(m[1], 16)] : null;
    const fsM = /(?:^|;)\s*max-fs=(\d+)/i.exec(fmtp);
    const mbsM = /(?:^|;)\s*max-mbps=(\d+)/i.exec(fmtp);
    const maxFs = fsM ? parseInt(fsM[1], 10) : 0;
    const maxMbs = mbsM ? parseInt(mbsM[1], 10) : 0;
    if (!base && !maxFs && !maxMbs) return null;
    return [
      maxFs > 0 ? maxFs : (base ? base[0] : Infinity),
      maxMbs > 0 ? maxMbs : (base ? base[1] : Infinity),
    ];
  };
  const scaledDims = (w, h, enc, codec, degradation = undefined) => {
    let tw = w || 640, th = h || 480;
    if (enc) {
      if (enc.scaleResolutionDownTo) {
        const mw = enc.scaleResolutionDownTo.maxWidth !== undefined ? enc.scaleResolutionDownTo.maxWidth : Infinity;
        const mh = enc.scaleResolutionDownTo.maxHeight !== undefined ? enc.scaleResolutionDownTo.maxHeight : Infinity;
        const longSrc = MathC.max(tw, th);
        const shortSrc = MathC.min(tw, th);
        const longMax = MathC.max(mw, mh);
        const shortMax = MathC.min(mw, mh);
        const r = MathC.min(1, longMax / longSrc, shortMax / shortSrc);
        tw = MathC.max(1, MathC.round(tw * r));
        th = MathC.max(1, MathC.round(th * r));
      } else if (enc.scaleResolutionDownBy && enc.scaleResolutionDownBy > 1) {
        tw = MathC.max(1, MathC.floor(tw / enc.scaleResolutionDownBy));
        th = MathC.max(1, MathC.floor(th / enc.scaleResolutionDownBy));
      }
      if (degradation === 'maintain-framerate' && typeof enc.maxBitrate === 'number' && enc.maxBitrate > 0 && enc.maxBitrate < 576000) {
        const r = MathC.sqrt(enc.maxBitrate / 576000);
        tw = MathC.max(16, MathC.floor((tw * r) / 2) * 2);
        th = MathC.max(16, MathC.floor((th * r) / 2) * 2);
      }
    }
    const cap = h264LevelCap(codec);
    if (cap) {
      const [fs, mbs] = cap;
      const maxMb = MathC.min(fs, MathC.floor(mbs / 60));
      const maxPx = maxMb * 256;
      if (tw * th > maxPx && maxPx > 0) {
        const scale = MathC.sqrt(maxPx / (tw * th));
        tw = MathC.max(2, MathC.floor((tw * scale) / 2) * 2);
        th = MathC.max(2, MathC.floor((th * scale) / 2) * 2);
      }
    }
    return [tw, th];
  };
  const makeReceiver = (P, T, kind) => {
    const obj = new RTCRtpReceiver(token);
    const source = {
      kind, label: '', tracks: new Set(),
      extra: { dynamicSettings: true },
      senderTrack: null, senderEnc: null, senderCodec: null,
      capabilities: () => ({}),
      settings: () => {
        if (!source.senderTrack) return kind === 'video' ? { width: 0, height: 0 } : {};
        const s = source.senderTrack.getSettings ? source.senderTrack.getSettings() : {};
        if (kind === 'audio') {
          if (source.senderCodec && source.senderCodec.name && source.senderCodec.name.toLowerCase() === 'opus') {
            return O.assign({}, s, { channelCount: source.senderCodec.channels || 2 });
          }
          return s;
        }
        const [w, h] = scaledDims(s.width || 640, s.height || 480, source.senderEnc, source.senderCodec);
        return O.assign({}, s, { width: w, height: h });
      },
      pullFrame: kind === 'video' ? () => {
        const st = source.senderTrack;
        if (!st || st.readyState !== 'live') return null;
        if (!st.enabled) {
          const s = st.getSettings ? st.getSettings() : {};
          const [tw, th] = scaledDims(s.width || 640, s.height || 480, source.senderEnc, source.senderCodec);
          const c = new OffscreenCanvas(tw, th);
          const ctx = c.getContext('2d');
          ctx.fillStyle = '#000';
          ctx.fillRect(0, 0, tw, th);
          return createImageBitmap(c);
        }
        const src = ms().trackSource(st);
        if (!src || !src.pullFrame) return null;
        const s = st.getSettings ? st.getSettings() : {};
        const [tw, th] = scaledDims(s.width || 640, s.height || 480, source.senderEnc, source.senderCodec);
        const p = src.pullFrame({ width: tw, height: th, frameRate: s.frameRate });
        if (!p) return null;
        return PromiseC.resolve(p).then((bmp) => {
          if (!bmp || !bmp.width || !bmp.height) return bmp;
          const [dw, dh] = scaledDims(bmp.width, bmp.height, source.senderEnc, source.senderCodec);
          if (dw === bmp.width && dh === bmp.height) return bmp;
          try {
            const c = new OffscreenCanvas(dw, dh);
            const ctx = c.getContext('2d');
            ctx.drawImage(bmp, 0, 0, dw, dh);
            if (bmp.close) bmp.close();
            return createImageBitmap(c);
          } catch (_) {
            return bmp;
          }
        });
      } : null,
      pullAudio: kind === 'audio' ? (count) => {
        const st = source.senderTrack;
        if (!st || st.readyState !== 'live') return null;
        if (!st.enabled) return [new Float32Array(count)];
        const src = ms().trackSource(st);
        if (!src || !src.pullAudio) return [new Float32Array(count)];
        return src.pullAudio(count);
      } : null,
    };
    const track = ms().makeTrack(kind, source, { muted: true, label: kind === 'audio' ? 'remote audio' : 'remote video' });
    const R = { obj, P, t: T, track, source, jitterBufferTarget: null, playoutDelayHint: null, kind };
    receivers.set(obj, R);
    return R;
  };
  class RTCRtpReceiver {
    constructor(...args) {
      if (args[0] !== token) throw illegal('RTCRtpReceiver');
    }
    get track() { return getReceiver(this, 'track').track; }
    get transport() { const R = getReceiver(this, 'transport'); return R.t.dtls || null; }
    get jitterBufferTarget() { return getReceiver(this, 'jitterBufferTarget').jitterBufferTarget; }
    set jitterBufferTarget(v) {
      const R = getReceiver(this, 'jitterBufferTarget');
      if (v === null || v === undefined) {
        R.jitterBufferTarget = null;
        return;
      }
      const n = +v;
      if (!isFinite(n)) throw new TypeErrorC("Failed to set the 'jitterBufferTarget' property on 'RTCRtpReceiver': The provided double value is non-finite.");
      if (n < 0 || n > 4000) throw new RangeErrorC("Failed to set the 'jitterBufferTarget' property on 'RTCRtpReceiver': The provided value is out of range 0..4000.");
      R.jitterBufferTarget = n;
    }
    static getCapabilities(kind) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'getCapabilities' on 'RTCRtpReceiver': 1 argument required, but only 0 present.");
      return capabilities(kind, 'recv');
    }
    getParameters() {
      const R = getReceiver(this, 'getParameters');
      const T = R.t;
      return {
        headerExtensions: T.currentExts.map((x) => ({ uri: x.uri, id: x.id, encrypted: false })),
        rtcp: { reducedSize: T.currentCodecs.length > 0 && !!T.reducedSize },
        codecs: T.currentCodecs.map((c) => codecParam(T.kind, c)),
      };
    }
    getStats() {
      try {
        const R = getReceiver(this, 'getStats');
        const snapStopping = !!(R.t.stopped || R.t.stopping);
        return queuedStats(() => gatherStats(R.P, R.t, snapStopping));
      } catch (e) {
        return PromiseC.reject(e);
      }
    }
    getContributingSources() { getReceiver(this, 'getContributingSources'); return []; }
    getSynchronizationSources() {
      const R = getReceiver(this, 'getSynchronizationSources');
      return R.syncSources ? R.syncSources.map((s) => O.assign({}, s)) : [];
    }
    get transform() {
      const R = getReceiver(this, 'transform');
      return R.transform || null;
    }
    set transform(v) {
      const R = getReceiver(this, 'transform');
      if (v === R.transform) return;
      const sf = v !== null && !scriptTransforms.has(v) ? native.sframeBridge(v, 'receiver') : null;
      if (v !== null && !scriptTransforms.has(v) && !sf) {
        throw new TypeErrorC("Failed to set the 'transform' property on 'RTCRtpReceiver': The provided value is not of type 'RTCRtpScriptTransform'.");
      }
      if (R.transformPort) {
        try { R.transformPort.postMessage({ __ctl: 'detach' }); } catch (_) {}
        R.transformPort.onmessage = null;
        R.transformPort = null;
      }
      R.transform = null;
      if (v === null) return;
      const st = sf || scriptTransforms.get(v);
      if (st.attached) throw dom("Failed to set the 'transform' property on 'RTCRtpReceiver': transform is already in use.", 'InvalidStateError');
      st.attached = true;
      R.transform = v;
      R.transformPort = st.port;
      st.port.onmessage = (ev) => {
        const m = ev.data;
        if (!m || typeof m !== 'object') return;
        if (m.__ctl === 'keyframe-request') {
          const Q = R.P.peer;
          if (Q && !Q.closed) {
            const stx = Q.transceivers.find((x) => !x.stopped && x.mid === R.t.mid);
            if (stx) stx.sender.forceKeyFrame = true;
          }
        }
      };
      st.port.start();
      st.port.postMessage({ __ctl: 'attach', role: 'receiver', kind: R.kind });
    }
    createEncodedStreams() {
      const R = getReceiver(this, 'createEncodedStreams');
      if (R.encStreams) throw dom('Encoded streams already created.', 'InvalidStateError');
      const readable = new ReadableStream({
        start(ctrl) { R.encReadableCtrl = ctrl; },
      });
      const writable = new WritableStream({
        write(frame) {
          const fi = encodedFrames.get(frame);
          if (!fi || fi.kind !== R.kind) return PromiseC.reject(new TypeErrorC('Invalid encoded frame.'));
          if (fi.written) return PromiseC.reject(dom('Frame already written.', 'OperationError'));
          fi.written = true;
          fi.data = new ArrayBuffer(0);
        },
      });
      R.encStreams = { readable, writable };
      return R.encStreams;
    }
  }
  staticIdl(RTCRtpReceiver, ['getCapabilities']);
  idl(RTCRtpReceiver, 'RTCRtpReceiver');

  const makeTransceiver = (P, kind, track, streams, direction, encodings) => {
    if (P.transceivers.length >= MAX_TRANSCEIVERS) throw dom('Too many transceivers on this peer connection.', 'NotSupportedError');
    const obj = new RTCRtpTransceiver(token);
    const T = {
      obj, P, kind, mid: null, direction, currentDirection: null, firedDirection: null, stopping: false, stopped: false,
      codecPrefs: [], currentCodecs: [], currentExts: [], reducedSize: false, addedByAddTrack: false, seq: P.seq++, dtls: null, recvOnlyCreated: false,
      extPrefs: null, recvStreams: [], recvStreamIds: null, firedRecv: false, currentDirectionWasSending: false,
    };
    transceivers.set(obj, T);
    // Header extension choices carry over from the first live transceiver of the kind (webrtc-extensions).
    const first = P.transceivers.find((x) => x.kind === kind && !x.stopped && !x.stopping && x.extPrefs);
    if (first) T.extPrefs = first.extPrefs.map((x) => O.assign({}, x));
    T.sender = makeSender(P, T, track, streams, encodings || defaultEncodings(kind));
    T.receiver = makeReceiver(P, T, kind);
    return T;
  };
  class RTCRtpTransceiver {
    constructor(...args) {
      if (args[0] !== token) throw illegal('RTCRtpTransceiver');
    }
    get mid() { return getTransceiver(this, 'mid').mid; }
    get sender() { return getTransceiver(this, 'sender').sender.obj; }
    get receiver() { return getTransceiver(this, 'receiver').receiver.obj; }
    get direction() {
      const T = getTransceiver(this, 'direction');
      return T.stopped || T.stopping ? 'stopped' : T.direction;
    }
    set direction(v) {
      const T = getTransceiver(this, 'direction');
      const d = toEnum(v, DIRECTIONS, "Failed to set the 'direction' property on 'RTCRtpTransceiver'");
      if (T.stopping || T.stopped) throw dom('The transceiver is stopped.', 'InvalidStateError');
      if (T.P.closed) throw dom('The peer connection is closed.', 'InvalidStateError');
      if (T.direction === d) return;
      T.direction = d;
      updateNegotiationNeeded(T.P);
    }
    get stopped() { return getTransceiver(this, 'stopped').stopped; }
    get currentDirection() {
      const T = getTransceiver(this, 'currentDirection');
      // (Chrome reports an m-section the remote answer rejected as inactive, a stopped one as stopped.)
      return T.stopped ? (T.rejectedByRemote ? 'inactive' : 'stopped') : T.currentDirection;
    }
    stop() {
      const T = getTransceiver(this, 'stop');
      if (T.P.closed) throw dom('The peer connection is closed.', 'InvalidStateError');
      if (T.stopping) return;
      T.stopping = true;
      endReceiverTrack(T);
      if (T.P.peer && !T.P.peer.closed && T.mid) {
        const P = T.P;
        task(() => {
          if (P.closed || !P.peer || P.peer.closed) return;
          for (const { RT } of matchRemoteReceivers(P.peer, T)) {
            if (RT.receiver.track && !RT.receiver.track.muted && RT.receiver.track.readyState === 'live') {
              ms().setTrackMuted(RT.receiver.track, true);
            }
          }
        });
      }
      updateNegotiationNeeded(T.P);
    }
    setCodecPreferences(codecs) {
      const T = getTransceiver(this, 'setCodecPreferences');
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'setCodecPreferences' on 'RTCRtpTransceiver': 1 argument required, but only 0 present.");
      const list = toSeq(codecs, "Failed to execute 'setCodecPreferences' on 'RTCRtpTransceiver'").map((c) => {
        const d = toDict(c, "Failed to execute 'setCodecPreferences' on 'RTCRtpTransceiver'");
        if (d.mimeType === undefined || d.clockRate === undefined) throw new TypeErrorC("Failed to execute 'setCodecPreferences' on 'RTCRtpTransceiver': Failed to read a required member of RTCRtpCodec.");
        const out = { mimeType: String(d.mimeType), clockRate: toUnsigned(d.clockRate, 32, 'setCodecPreferences', true) };
        if (d.channels !== undefined) out.channels = toUnsigned(d.channels, 16, 'setCodecPreferences', true);
        if (d.sdpFmtpLine !== undefined) out.sdpFmtpLine = String(d.sdpFmtpLine);
        return out;
      });
      if (list.length === 0) {
        T.codecPrefs = [];
        return;
      }
      const known = codecsOf(T.kind);
      for (const c of list) {
        const found = known.some((k) => sameCodec(k, c) || (k.mimeType.toLowerCase() === c.mimeType.toLowerCase() && k.clockRate === c.clockRate && (k.channels || 0) === (c.channels || 0) && (k.sdpFmtpLine || '') === (c.sdpFmtpLine || '')));
        if (!found) throw dom(`The codec ${c.mimeType} is not supported for ${T.kind}.`, 'InvalidModificationError');
      }
      if (list.every((c) => ['video/rtx', 'video/red', 'video/ulpfec', 'audio/red', 'audio/cn', 'audio/telephone-event'].includes(c.mimeType.toLowerCase()))) {
        throw dom('The codec preferences must contain at least one media codec.', 'InvalidModificationError');
      }
      T.codecPrefs = list;
    }
    getHeaderExtensionsToNegotiate() {
      const T = getTransceiver(this, 'getHeaderExtensionsToNegotiate');
      return headerExtPrefs(T).map((e) => ({ uri: e.uri, id: e.id, direction: e.direction }));
    }
    setHeaderExtensionsToNegotiate(extensions) {
      const T = getTransceiver(this, 'setHeaderExtensionsToNegotiate');
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'setHeaderExtensionsToNegotiate' on 'RTCRtpTransceiver': 1 argument required, but only 0 present.");
      const list = toSeq(extensions, "Failed to execute 'setHeaderExtensionsToNegotiate' on 'RTCRtpTransceiver'");
      const cur = headerExtPrefs(T);
      const EXT_DIRS = ['sendrecv', 'sendonly', 'recvonly', 'inactive', 'stopped'];
      const parsed = list.map((x) => {
        const d = toDict(x, "Failed to execute 'setHeaderExtensionsToNegotiate' on 'RTCRtpTransceiver'");
        if (d.uri === undefined || d.direction === undefined) throw new TypeErrorC("Failed to execute 'setHeaderExtensionsToNegotiate' on 'RTCRtpTransceiver': Required member is undefined.");
        if (String(d.uri) === '') throw new TypeErrorC("Failed to execute 'setHeaderExtensionsToNegotiate' on 'RTCRtpTransceiver': The uri is empty.");
        return { uri: String(d.uri), direction: toEnum(d.direction, EXT_DIRS, "Failed to execute 'setHeaderExtensionsToNegotiate' on 'RTCRtpTransceiver'") };
      });
      if (parsed.length !== cur.length) throw dom('The list of header extensions must have the same length.', 'InvalidModificationError');
      parsed.forEach((x, i) => {
        if (x.uri !== cur[i].uri) throw dom('The header extension list changed order or content.', 'InvalidModificationError');
        if (cur[i].mandatory && x.direction !== 'sendrecv') throw dom('A mandatory header extension cannot be disabled.', 'InvalidModificationError');
      });
      parsed.forEach((x, i) => { cur[i].direction = x.direction; cur[i].userStopped = x.direction === 'stopped'; });
    }
    getNegotiatedHeaderExtensions() {
      const T = getTransceiver(this, 'getNegotiatedHeaderExtensions');
      return headerExtPrefs(T).map((p) => {
        const x = T.currentExts.find((y) => y.uri === p.uri);
        return { uri: p.uri, id: x ? x.id : p.id, direction: x ? x.direction || 'sendrecv' : 'stopped' };
      });
    }
  }
  const GLOBAL_EXTS = [
    'urn:ietf:params:rtp-hdrext:ssrc-audio-level', 'http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time',
    'http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01', 'urn:ietf:params:rtp-hdrext:sdes:mid',
    'urn:ietf:params:rtp-hdrext:toffset', 'urn:3gpp:video-orientation', 'http://www.webrtc.org/experiments/rtp-hdrext/playout-delay',
    'http://www.webrtc.org/experiments/rtp-hdrext/video-content-type', 'http://www.webrtc.org/experiments/rtp-hdrext/video-timing',
    'http://www.webrtc.org/experiments/rtp-hdrext/color-space', 'urn:ietf:params:rtp-hdrext:sdes:rtp-stream-id',
    'urn:ietf:params:rtp-hdrext:sdes:repaired-rtp-stream-id',
    'http://www.webrtc.org/experiments/rtp-hdrext/corruption-detection',
    'http://www.webrtc.org/experiments/rtp-hdrext/abs-capture-time',
  ];
  // A header extension the peer did not take is `stopped` for this transceiver from now on (the app can
  // enable it again with setHeaderExtensionsToNegotiate()).
  const ABS_CAPTURE_TIME_URI_CONST = 'http://www.webrtc.org/experiments/rtp-hdrext/abs-capture-time';
  const CORRUPTION_DETECTION_URI = 'http://www.webrtc.org/experiments/rtp-hdrext/corruption-detection';
  const reflectExts = (T, s) => {
    const prefs = headerExtPrefs(T);
    for (const p of prefs) {
      const m = s.extmaps.find((x) => x.uri === p.uri);
      if (m) p.id = m.id;
      else if (!p.mandatory) p.direction = 'stopped';
    }
    const abs = s.extmaps.find((x) => x.uri === ABS_CAPTURE_TIME_URI_CONST);
    if (abs && !prefs.some((p) => p.uri === ABS_CAPTURE_TIME_URI_CONST)) {
      prefs.push({ uri: ABS_CAPTURE_TIME_URI_CONST, id: abs.id, direction: 'sendrecv', mandatory: false });
    }
  };
  const headerExtPrefs = (T) => {
    if (!T.extPrefs) {
      T.extPrefs = (T.kind === 'audio' ? AUDIO_EXT : VIDEO_EXT).map((uri) => ({
        uri, id: GLOBAL_EXTS.indexOf(uri) + 1,
        direction: uri === CORRUPTION_DETECTION_URI || uri === ABS_CAPTURE_TIME_URI_CONST ? 'stopped' : 'sendrecv',
        mandatory: uri === 'urn:ietf:params:rtp-hdrext:sdes:mid',
      }));
    }
    return T.extPrefs;
  };
  idl(RTCRtpTransceiver, 'RTCRtpTransceiver');


  // ---- SDP generation -------------------------------------------------------------------------
  const CRLF = '\r\n';
  const sendOf = (d) => d === 'sendrecv' || d === 'sendonly';
  const recvOf = (d) => d === 'sendrecv' || d === 'recvonly';
  const mkDir = (send, recv) => (send && recv ? 'sendrecv' : send ? 'sendonly' : recv ? 'recvonly' : 'inactive');
  const codecKey = (c) => `${c.mimeType.toLowerCase()}/${c.clockRate}/${c.channels || 0}/${fmtpSet(c.sdpFmtpLine)}`;
  const STATIC_PT = { 'audio/pcmu/8000/1': 0, 'audio/pcma/8000/1': 8, 'audio/g722/8000/1': 9, 'audio/cn/8000/1': 13 };
  // Payload types are the connection's, stable over all its sections and later offers (JSEP 5.2.1).
  const payloadFor = (P, key) => {
    if (P.ptMap.has(key)) return P.ptMap.get(key);
    const staticKey = key.replace(/\/[^/]*$/, '');
    let pt = STATIC_PT[staticKey.replace(/\/0$/, '/1')];
    if (pt === undefined || P.ptUsed.has(pt)) {
      pt = 96;
      const order = [];
      for (let i = 96; i <= 127; i++) order.push(i);
      for (let i = 35; i <= 63; i++) order.push(i);
      pt = order.find((n) => !P.ptUsed.has(n));
      if (pt === undefined) throw dom('Out of payload types.', 'OperationError');
    }
    P.ptMap.set(key, pt);
    P.ptUsed.set(pt, key);
    return pt;
  };
  // Records the payload types a remote description chose, so later local offers reuse them.
  const learnPayloads = (P, section) => {
    if (section.media !== 'audio' && section.media !== 'video') return;
    for (const c of section.codecs) {
      const key = `${section.media}/${c.name.toLowerCase()}/${c.clock}/${c.channels || (section.media === 'audio' ? 1 : 0)}/${fmtpSet(c.fmtp)}`;
      if (c.name.toLowerCase() === 'rtx') continue;
      if (!P.ptMap.has(key) && !P.ptUsed.has(c.pt)) {
        P.ptMap.set(key, c.pt);
        P.ptUsed.set(c.pt, key);
      }
    }
  };
  const keyOf = (kind, c) => `${kind}/${c.name.toLowerCase()}/${c.clock}/${c.channels || (kind === 'audio' ? 1 : 0)}/${fmtpSet(c.fmtp)}`;
  const capToCodec = (kind, c) => ({
    name: c.mimeType.slice(c.mimeType.indexOf('/') + 1), clock: c.clockRate, channels: c.channels || 0, fmtp: c.sdpFmtpLine || null,
    fb: kind === 'video' ? RTCP_FB.video.slice() : c.mimeType.toLowerCase() === 'audio/opus' ? ['transport-cc'] : [], pt: -1,
  });
  // The codec list of a section for an offer: the transceiver's preferences (or everything) with
  // payload types, `rtx` added for every primary video codec when the list has rtx.
  // The codecs a section of `direction` can use: sending needs an encoder, receiving a decoder (RFC 8829 5.2.1).
  const usable = (kind, list, direction) => list.filter((c) => {
    const known = codecsOf(kind).find((k) => sameCodec(k, c));
    if (!known) return true;
    return (!sendOf(direction) || known.send) && (!recvOf(direction) || known.recv);
  });
  const offerCodecs = (P, T) => {
    const caps = usable(T.kind, T.codecPrefs.length ? T.codecPrefs : codecsOf(T.kind), T.direction);
    const out = [];
    const wantRtx = caps.some((c) => c.mimeType.toLowerCase() === 'video/rtx');
    for (const cap of caps) {
      const mt = cap.mimeType.toLowerCase();
      if (mt === 'video/rtx') continue;
      const c = capToCodec(T.kind, cap);
      c.pt = payloadFor(P, keyOf(T.kind, c));
      if (mt === 'video/red' || mt === 'video/ulpfec' || mt === 'audio/red' || T.kind === 'audio') c.fb = mt === 'audio/opus' ? ['transport-cc'] : [];
      out.push(c);
      if (wantRtx && T.kind === 'video' && !['video/red', 'video/ulpfec'].includes(mt)) {
        const r = { name: 'rtx', clock: 90000, channels: 0, fmtp: `apt=${c.pt}`, fb: [], pt: -1 };
        r.pt = payloadFor(P, `rtx/${c.pt}`);
        out.push(r);
      }
    }
    return out;
  };
  const writeCodecLines = (lines, codecs) => {
    for (const c of codecs) {
      lines.push(`a=rtpmap:${c.pt} ${c.name}/${c.clock}${c.channels && c.channels !== 1 ? '/' + c.channels : c.channels === 1 ? '/1' : ''}`);
      for (const fb of c.fb) lines.push(`a=rtcp-fb:${c.pt} ${fb}`);
      if (c.fmtp) lines.push(`a=fmtp:${c.pt} ${c.fmtp}`);
    }
  };
  const msidLines = (S) => {
    const ids = S.streams.map((s) => s.id);
    const tid = S.msidTrackId || (S.track ? S.track.id : uuid());
    if (!ids.length) return [`a=msid:- ${tid}`];
    return ids.map((id) => `a=msid:${id} ${tid}`);
  };
  const iceLines = (P, lines, mid) => {
    const creds = (P.answerSectionCreds && mid !== undefined && P.answerSectionCreds.get(mid)) || [P.ufrag, P.pwd];
    lines.push(`a=ice-ufrag:${creds[0]}`, `a=ice-pwd:${creds[1]}`, 'a=ice-options:trickle');
    for (const c of P.certs) lines.push(`a=fingerprint:sha-256 ${c.fingerprint}`);
  };
  // `entry`: {mid, T, data, rejected, remote?} of the plan. `answerOf`: the remote section when answering.
  const writeSection = (P, entry, answerOf, setup) => {
    const lines = [];
    if (entry.data) {
      const proto = answerOf ? answerOf.proto : 'UDP/DTLS/SCTP';
      const fmt = answerOf ? answerOf.fmts[0] || 'webrtc-datachannel' : 'webrtc-datachannel';
      lines.push(`m=application ${entry.rejected ? 0 : 9} ${entry.rejected && !answerOf && entry.info ? entry.info.proto : proto} ${entry.rejected && !answerOf && entry.info ? entry.info.fmts[0] : fmt}`);
      lines.push('c=IN IP4 0.0.0.0');
      if (entry.rejected) {
        lines.push(`a=mid:${entry.mid}`);
        return lines;
      }
      iceLines(P, lines, entry.mid);
      lines.push(`a=setup:${setup}`, `a=mid:${entry.mid}`);
      if (/^\d+$/.test(fmt)) lines.push(`a=sctpmap:${fmt} webrtc-datachannel 65535`);
      else lines.push('a=sctp-port:5000');
      lines.push('a=max-message-size:65536');
      return lines;
    }
    const T = entry.T;
    if (!T || entry.rejected) {
      // A rejected section (or one of a kind this implementation does not know) keeps the media, protocol
      // and first format it had (RFC 8829 5.3.1, 5.2.2): the answerer's from the offer, else the recorded one.
      const r = answerOf || entry.info || { media: T ? T.kind : 'audio', proto: 'UDP/TLS/RTP/SAVPF', fmts: ['0'] };
      lines.push(`m=${r.media} 0 ${r.proto} ${answerOf ? r.fmts.join(' ') : r.fmts[0] || '0'}`, 'c=IN IP4 0.0.0.0', `a=mid:${entry.mid}`);
      if (!answerOf) lines.push('a=inactive');
      return lines;
    }
    const kind = T.kind;
    const proto = answerOf ? answerOf.proto : 'UDP/TLS/RTP/SAVPF';
    const codecs = entry.codecs;
    lines.push(`m=${kind} 9 ${proto} ${codecs.map((c) => c.pt).join(' ')}`, 'c=IN IP4 0.0.0.0', 'a=rtcp:9 IN IP4 0.0.0.0');
    iceLines(P, lines, entry.mid);
    lines.push(`a=setup:${setup}`, `a=mid:${entry.mid}`);
    for (const e of entry.exts) lines.push(`a=extmap:${e.id}${e.direction && e.direction !== 'sendrecv' ? '/' + e.direction : ''} ${e.uri}`);
    lines.push(`a=${entry.direction}`);
    if (sendOf(entry.direction) || (!answerOf && T.sender.track)) lines.push(...msidLines(T.sender));
    lines.push('a=rtcp-mux');
    if (kind === 'video' && (answerOf ? answerOf.rtcpRsize : true)) lines.push('a=rtcp-rsize');
    const encPolicy = P.config.rtpHeaderEncryptionPolicy || 'negotiate';
    if (encPolicy !== 'disable' && (!answerOf || answerOf.cryptex || P.pendingRemote?.parsed?.session?.cryptex)) {
      lines.push('a=cryptex');
    }
    writeCodecLines(lines, codecs);
    if (!answerOf) {
      const rids = T.sender.encodings.filter((e) => e.rid !== undefined);
      for (const e of rids) lines.push(`a=rid:${e.rid} send`);
      if (rids.length > 1) lines.push(`a=simulcast:send ${rids.map((e) => e.rid).join(';')}`);
    } else if (answerOf.rids.length) {
      const sendRids = sendOf(entry.direction)
        ? T.sender.encodings.filter((e) => e.rid !== undefined).map((e) => e.rid)
        : [];
      for (const rid of sendRids) lines.push(`a=rid:${rid} send`);
      if (sendRids.length && (answerOf.simulcast || sendRids.length > 1)) {
        lines.push(`a=simulcast:send ${sendRids.join(';')}`);
      }
    }
    return lines;
  };
  const writeSdp = (P, plan, sectionsOf, bundleMids) => {
    const head = ['v=0', `o=- ${P.sessId} ${P.sessVer} IN IP4 127.0.0.1`, 's=-', 't=0 0'];
    if (bundleMids.length) head.push(`a=group:BUNDLE ${bundleMids.join(' ')}`);
    head.push('a=extmap-allow-mixed');
    const streams = [];
    for (const e of plan) {
      if (e.T && !e.rejected && sendOf(e.direction)) for (const s of e.T.sender.streams) if (!streams.includes(s.id)) streams.push(s.id);
    }
    head.push('a=msid-semantic: WMS' + (streams.length ? ' ' + streams.join(' ') : ''));
    const all = head.concat(...sectionsOf);
    return all.join(CRLF) + CRLF;
  };
  const sameSdp = (a, b) => a === b;
  const freshMid = (P, used) => {
    for (;;) {
      const mid = String(P.midCounter++);
      if (!used.has(mid)) return mid;
    }
  };
  // The m-section plan of a new offer from the connection's applied layout and its new transceivers.
  const planOffer = (P, options) => {
    const plan = P.mlines.map((e) => ({ mid: e.mid, T: e.T, data: e.data, rejected: e.rejected, direction: e.T ? e.T.direction : null, fresh: false, info: e.info }));
    const used = new Set(plan.map((e) => e.mid).concat(P.remoteMids()));
    // Stopping or stopped transceivers have their sections rejected.
    for (const e of plan) if (e.T && (e.T.stopping || e.T.stopped)) { e.rejected = true; e.direction = 'inactive'; }
    const incoming = [];
    for (const T of P.transceivers) if (T.mid === null && !T.stopped && !T.stopping) incoming.push({ seq: T.seq, T });
    if (P.dataSeq !== null && !plan.some((e) => e.data && !e.rejected)) incoming.push({ seq: P.dataSeq, data: true });
    incoming.sort((a, b) => a.seq - b.seq);
    for (const item of incoming) {
      const at = plan.findIndex((e, i) => e.rejected && P.recyclable(i));
      const entry = { mid: freshMid(P, used), T: item.T || null, data: !!item.data, rejected: false, direction: item.T ? item.T.direction : null, fresh: true };
      used.add(entry.mid);
      if (at >= 0) plan[at] = entry;
      else plan.push(entry);
    }
    return plan;
  };
  const buildOffer = (P, options) => {
    const plan = planOffer(P, options);
    const restart = !!(options && options.iceRestart);
    if (restart && !P.pendingRestart) { /* new credentials are made by the caller */ }
    const sections = [];
    for (const e of plan) {
      if (e.T && !e.rejected) {
        e.codecs = offerCodecs(P, e.T);
        e.exts = headerExtPrefs(e.T).filter((x) => x.direction !== 'stopped').map((x) => ({ id: x.id, uri: x.uri, direction: x.direction === 'sendrecv' ? null : x.direction }));
      }
      sections.push(writeSection(P, e, null, 'actpass'));
    }
    const bundle = plan.filter((e) => !e.rejected).map((e) => e.mid);
    return { plan, sdp: writeSdp(P, plan, sections, bundle) };
  };
  // The answer to the remote offer's sections (P.remoteSections), by the transceivers associated with them.
  const buildAnswer = (P) => {
    const remote = P.pendingRemote || P.currentRemote;
    const plan = [];
    const sections = [];
    const offerGroup = remote.parsed.session.groups.find((g) => g[0] === 'BUNDLE');
    const allowedBundle = offerGroup ? new Set(offerGroup.slice(1)) : null;
    let maxBundleFirstTaken = false;
    const maxBundleRejects = (rejected, mid) => {
      if (rejected || P.config.bundlePolicy !== 'max-bundle') return false;
      if (allowedBundle) return !allowedBundle.has(mid);
      if (maxBundleFirstTaken) return true;
      maxBundleFirstTaken = true;
      return false;
    };
    remote.parsed.sections.forEach((r, i) => {
      const lay = P.mlines[i];
      const mid = lay.mid;
      const rejectedRemote = r.port === 0;
      if (lay.data) {
        const rej = rejectedRemote || (r.proto.indexOf('SCTP') < 0);
        const byPolicy = !rej && maxBundleRejects(rej, mid);
        const e = { mid, T: null, data: true, rejected: rej || byPolicy, rejectedByPolicy: byPolicy, direction: null };
        const rs = r.setup || remote.parsed.session.setup || 'actpass';
        const setup = rs === 'active' ? 'passive' : 'active';
        plan.push(e);
        sections.push(writeSection(P, e, r, setup));
        return;
      }
      const T = lay.T;
      if (!T) {
        const e = { mid, T: null, data: false, rejected: true, direction: null };
        plan.push(e);
        sections.push(writeSection(P, e, r, 'active'));
        return;
      }
      const e = { mid, T, data: false, rejected: rejectedRemote || T.stopped, direction: 'inactive' };
      // Codecs: the local preference order restricted to what the remote listed (JSEP 5.3.1).
      const theySend = sendOf(r.direction || 'sendrecv');
      const theyRecv = recvOf(r.direction || 'sendrecv');
      e.direction = T.stopping ? 'inactive' : mkDir(sendOf(T.direction) && theyRecv, recvOf(T.direction) && theySend);
      const local = usable(T.kind, T.codecPrefs.length ? T.codecPrefs : codecsOf(T.kind), e.direction);
      const codecs = [];
      const taken = new Set();
      const wantRtx = local.some((c) => c.mimeType.toLowerCase() === 'video/rtx');
      const pushCodec = (found, want) => {
        taken.add(found.pt);
        const c = { name: found.name, clock: found.clock, channels: found.channels, fmtp: found.fmtp, pt: found.pt, fb: found.fb.filter((f) => want.fb.includes(f) || T.kind === 'video' && RTCP_FB.video.includes(f)) };
        codecs.push(c);
        if (wantRtx && T.kind === 'video') {
          const rtx = r.codecs.find((rc) => rc.name.toLowerCase() === 'rtx' && rc.fmtp && rc.fmtp.replace(/\s/g, '') === `apt=${found.pt}`);
          if (rtx) codecs.push({ name: 'rtx', clock: rtx.clock, channels: 0, fmtp: rtx.fmtp, pt: rtx.pt, fb: [] });
        }
      };
      if (T.codecPrefs.length) {
        for (const cap of local) {
          const mt = cap.mimeType.toLowerCase();
          if (mt === 'video/rtx') continue;
          const want = capToCodec(T.kind, cap);
          const found = r.codecs.find((rc) => compatibleCodec(rc, want) && !taken.has(rc.pt));
          if (found) pushCodec(found, want);
        }
      } else {
        const localCodecs = local.filter((c) => c.mimeType.toLowerCase() !== 'video/rtx').map((c) => capToCodec(T.kind, c));
        for (const rc of r.codecs) {
          if (rc.name.toLowerCase() === 'rtx' || taken.has(rc.pt)) continue;
          const want = localCodecs.find((lc) => compatibleCodec(rc, lc));
          if (want) pushCodec(rc, want);
        }
      }
      e.codecs = codecs;
      if (!e.rejected && !codecs.some((c) => !['rtx', 'red', 'ulpfec', 'cn', 'telephone-event'].includes(c.name.toLowerCase()))) e.rejected = true;
      if (maxBundleRejects(e.rejected, mid)) {
        e.rejected = true;
        e.rejectedByPolicy = true;
        e.direction = 'inactive';
      }
      e.exts = [];
      const prefs = headerExtPrefs(T);
      for (const x of r.extmaps) {
        const pref = prefs.find((p) => p.uri === x.uri);
        if (pref && !pref.userStopped) e.exts.push({ id: x.id, uri: x.uri, direction: null });
      }
      plan.push(e);
      const rs = r.setup || remote.parsed.session.setup || 'actpass';
      sections.push(writeSection(P, e, r, rs === 'active' ? 'passive' : 'active'));
    });
    const bundle = plan.filter((e) => !e.rejected).map((e) => e.mid);
    const inBundle = new Set(bundle);
    const groupMids = offerGroup ? offerGroup.slice(1).filter((m) => inBundle.has(m)) : [];
    return { plan, sdp: writeSdp(P, plan, sections, groupMids) };
  };

  // ---- RTCDataChannel (with in-process loopback SCTP delivery) --------------------------------
  const channels = new WeakMap();
  const utf8Enc = new TextEncoder();
  const deliverDcQueue = (dcObj) => {
    const c = channels.get(dcObj);
    if (!c || c.draining) return;
    c.draining = true;
    const step = () => {
      if (c.state === 'closed') {
        c.queue.length = 0;
        c.draining = false;
        return;
      }
      if (!c.queue.length) {
        c.draining = false;
        if (c.closingPending && c.state === 'closing') finishDcClose(dcObj);
        return;
      }
      const maxBatch = 1;
      const batch = [];
      while (c.queue.length && batch.length < maxBatch) {
        const item = c.queue[0];
        if (item.kind === 'blob' && !item.ready) {
          if (!item.reading) {
            item.reading = true;
            item.blob.arrayBuffer().then((ab) => {
              item.ab = ab;
              item.ready = true;
              if (!batch.length) step();
            }, () => {
              const idx = c.queue.indexOf(item);
              if (idx >= 0) c.queue.splice(idx, 1);
              c.buffered = MathC.max(0, c.buffered - item.size);
              if (!batch.length) step();
            });
          }
          break;
        }
        c.queue.shift();
        const prev = c.buffered;
        c.buffered = MathC.max(0, c.buffered - item.size);
        const low = prev > c.threshold && c.buffered <= c.threshold;
        batch.push({ item, low });
      }
      if (!batch.length) return;
      const remoteObj = c.remote;
      const rc = remoteObj ? channels.get(remoteObj) : null;
      if (c.bridgePort) {
        let ackBytes = 0;
        for (const { item } of batch) ackBytes += item.size;
        try { c.bridgePort.postMessage({ t: 'ack', bytes: ackBytes }); } catch (_) {}
      } else {
        for (const { low } of batch) {
          if (low && c.state === 'open') {
            fire(dcObj, new EventC('bufferedamountlow'));
          }
        }
      }
      task(() => {
        for (const { item } of batch) {
          if (rc && rc.state === 'open') {
            if (rc.bridgePort) {
              rc.messagesReceived++;
              rc.bytesReceived += item.size;
              if (item.kind === 'string') {
                try { rc.bridgePort.postMessage({ t: 'msg', kind: 'string', data: item.text }); } catch (_) {}
              } else {
                const ab = item.ab.slice(0);
                try { rc.bridgePort.postMessage({ t: 'msg', kind: 'binary', data: ab }, [ab]); } catch (_) {}
              }
            } else {
              let payload;
              if (item.kind === 'string') {
                payload = item.text;
              } else {
                const ab = item.ab;
                payload = rc.binaryType === 'blob' ? new Blob([ab]) : ab.slice(0);
              }
              rc.messagesReceived++;
              rc.bytesReceived += item.size;
              fire(remoteObj, new MessageEvent('message', { data: payload }));
            }
          }
        }
        step();
      });
    };
    task(step);
  };
  const finishDcClose = (dcObj, fromRemote = false) => {
    const c = channels.get(dcObj);
    if (!c || c.state === 'closed') return;
    c.state = 'closed';
    c.P.channels.delete(dcObj);
    if (c.id !== null) c.P.channelIds.delete(c.id);
    c.P.dcClosed++;
    if (c.bridgePort) {
      try { c.bridgePort.postMessage({ t: 'close' }); c.bridgePort.close(); } catch (_) {}
    } else {
      fire(dcObj, new EventC('close'));
    }
    if (!fromRemote && c.remote) {
      const remoteObj = c.remote;
      const rc = channels.get(remoteObj);
      if (rc && rc.state === 'open') {
        task(() => {
          if (rc.state !== 'open') return;
          rc.state = 'closing';
          if (rc.bridgePort) {
            try { rc.bridgePort.postMessage({ t: 'closing' }); } catch (_) {}
          } else {
            fire(remoteObj, new EventC('closing'));
          }
          task(() => {
            if (rc.state !== 'closed') finishDcClose(remoteObj, true);
          });
        });
      }
    }
  };
  const dcProxies = new WeakMap();
  class RTCDataChannel extends EventTargetC {
    constructor(...args) {
      const [t, P, label, init] = args;
      if (t !== token) throw illegal('RTCDataChannel');
      super();
      if (P && P.__proxy) {
        const snap = P.snap;
        const port = P.port;
        const d = {
          obj: this, port, label: snap.label || '', ordered: !!snap.ordered,
          maxPacketLifeTime: snap.maxPacketLifeTime ?? null, maxRetransmits: snap.maxRetransmits ?? null,
          protocol: snap.protocol || '', negotiated: !!snap.negotiated, id: snap.id ?? null,
          priority: snap.priority || 'low',
          state: snap.readyState || 'connecting', buffered: 0, threshold: snap.threshold || 0,
          binaryType: snap.binaryType || 'arraybuffer', maxMsg: snap.maxMsg || 262144, detached: false,
        };
        dcProxies.set(this, d);
        port.onmessage = (ev) => {
          const m = ev.data;
          if (!m || typeof m !== 'object' || d.detached) return;
          if (m.t === 'open') {
            if (m.id !== undefined) d.id = m.id;
            if (m.maxMsg) d.maxMsg = m.maxMsg;
            if (d.state === 'connecting') { d.state = 'open'; fire(this, new EventC('open')); }
          } else if (m.t === 'ack') {
            const prev = d.buffered;
            d.buffered = MathC.max(0, d.buffered - (m.bytes || 0));
            if (prev > d.threshold && d.buffered <= d.threshold && d.state === 'open') fire(this, new EventC('bufferedamountlow'));
          } else if (m.t === 'msg') {
            if (d.state !== 'open' && d.state !== 'closing') return;
            const payload = m.kind === 'binary' && d.binaryType === 'blob' ? new Blob([m.data]) : m.data;
            fire(this, new MessageEvent('message', { data: payload, origin: m.origin || '' }));
          } else if (m.t === 'closing') {
            if (d.state === 'open' || d.state === 'connecting') { d.state = 'closing'; fire(this, new EventC('closing')); }
          } else if (m.t === 'close') {
            if (d.state !== 'closed') { d.state = 'closed'; fire(this, new EventC('close')); }
            try { d.port.close(); } catch (_) {}
          }
        };
        port.start();
        return;
      }
      channels.set(this, {
        obj: this, P, label, ordered: init.ordered, maxPacketLifeTime: init.maxPacketLifeTime, maxRetransmits: init.maxRetransmits, protocol: init.protocol,
        negotiated: init.negotiated, id: init.id, priority: init.priority || 'low', state: 'connecting', binaryType: 'arraybuffer', threshold: 0, buffered: 0,
        remote: null, queue: [], draining: false, closingPending: false,
        messagesSent: 0, bytesSent: 0, messagesReceived: 0, bytesReceived: 0,
        detached: false, transferLocked: false, bridgePort: null,
      });
    }
    get label() { return chan(this, 'label').label; }
    get ordered() { return chan(this, 'ordered').ordered; }
    get maxPacketLifeTime() { return chan(this, 'maxPacketLifeTime').maxPacketLifeTime; }
    get maxRetransmits() { return chan(this, 'maxRetransmits').maxRetransmits; }
    get protocol() { return chan(this, 'protocol').protocol; }
    get negotiated() { return chan(this, 'negotiated').negotiated; }
    get id() { return chan(this, 'id').id; }
    get priority() { return chan(this, 'priority').priority; }
    get readyState() { const c = chan(this, 'readyState'); return c.detached ? 'closed' : c.state; }
    get bufferedAmount() { return chan(this, 'bufferedAmount').buffered; }
    get bufferedAmountLowThreshold() { return chan(this, 'bufferedAmountLowThreshold').threshold; }
    set bufferedAmountLowThreshold(v) { chan(this, 'bufferedAmountLowThreshold').threshold = toUnsigned(v, 32, "Failed to set the 'bufferedAmountLowThreshold' property on 'RTCDataChannel'", false); }
    get binaryType() { return chan(this, 'binaryType').binaryType; }
    set binaryType(v) {
      const c = chan(this, 'binaryType');
      const s = typeof v === 'symbol' ? '' : String(v);
      if (s === 'blob' || s === 'arraybuffer') c.binaryType = s;
    }
    send(data) {
      const c = chan(this, 'send');
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'send' on 'RTCDataChannel': 1 argument required, but only 0 present.");
      if (c.detached || c.state !== 'open') throw dom("Failed to execute 'send' on 'RTCDataChannel': RTCDataChannel.readyState is not 'open'", 'InvalidStateError');
      if (c.port) {
        let msg;
        if (typeof data === 'string') {
          const text = typeof data.toWellFormed === 'function' ? data.toWellFormed() : data;
          const size = utf8Enc.encode(text).length;
          if (size > c.maxMsg) throw new TypeErrorC("Failed to execute 'send' on 'RTCDataChannel': Message size exceeds maxMessageSize.");
          msg = { t: 'send', kind: 'string', text, size };
        } else if (typeof Blob === 'function' && data instanceof Blob) {
          const size = data.size;
          if (size > c.maxMsg) throw new TypeErrorC("Failed to execute 'send' on 'RTCDataChannel': Message size exceeds maxMessageSize.");
          msg = { t: 'send', kind: 'blob', blob: data, size };
        } else if (O.prototype.toString.call(data) === '[object ArrayBuffer]') {
          const size = data.byteLength;
          if (size > c.maxMsg) throw new TypeErrorC("Failed to execute 'send' on 'RTCDataChannel': Message size exceeds maxMessageSize.");
          msg = { t: 'send', kind: 'binary', ab: abProtoSlice.call(data, 0), size };
        } else if (ArrayBuffer.isView(data)) {
          const size = data.byteLength;
          if (size > c.maxMsg) throw new TypeErrorC("Failed to execute 'send' on 'RTCDataChannel': Message size exceeds maxMessageSize.");
          const copy = new Uint8Array(size);
          copy.set(new Uint8Array(data.buffer, data.byteOffset, size));
          msg = { t: 'send', kind: 'binary', ab: copy.buffer, size };
        } else {
          const raw = String(data);
          const text = typeof raw.toWellFormed === 'function' ? raw.toWellFormed() : raw;
          const size = utf8Enc.encode(text).length;
          if (size > c.maxMsg) throw new TypeErrorC("Failed to execute 'send' on 'RTCDataChannel': Message size exceeds maxMessageSize.");
          msg = { t: 'send', kind: 'string', text, size };
        }
        c.buffered += msg.size;
        c.port.postMessage(msg, msg.ab ? [msg.ab] : []);
        return;
      }
      const maxMsg = c.P.sctp ? sctpTransports.get(c.P.sctp).max : SCTP_CAN_SEND;
      let item;
      if (typeof data === 'string') {
        const text = typeof data.toWellFormed === 'function' ? data.toWellFormed() : data;
        const size = utf8Enc.encode(text).length;
        if (size > maxMsg) throw new TypeErrorC("Failed to execute 'send' on 'RTCDataChannel': Message size exceeds maxMessageSize.");
        item = { kind: 'string', text, size };
      } else if (typeof Blob === 'function' && data instanceof Blob) {
        const size = data.size;
        if (size > maxMsg) throw new TypeErrorC("Failed to execute 'send' on 'RTCDataChannel': Message size exceeds maxMessageSize.");
        item = { kind: 'blob', blob: data, size, ready: false, reading: false, ab: null };
      } else if (data instanceof ArrayBuffer) {
        const size = data.byteLength;
        if (size > maxMsg) throw new TypeErrorC("Failed to execute 'send' on 'RTCDataChannel': Message size exceeds maxMessageSize.");
        item = { kind: 'binary', ab: data.slice(0), size };
      } else if (ArrayBuffer.isView(data)) {
        const size = data.byteLength;
        if (size > maxMsg) throw new TypeErrorC("Failed to execute 'send' on 'RTCDataChannel': Message size exceeds maxMessageSize.");
        const copy = new Uint8Array(size);
        copy.set(new Uint8Array(data.buffer, data.byteOffset, size));
        item = { kind: 'binary', ab: copy.buffer, size };
      } else {
        const raw = String(data);
        const text = typeof raw.toWellFormed === 'function' ? raw.toWellFormed() : raw;
        const size = utf8Enc.encode(text).length;
        if (size > maxMsg) throw new TypeErrorC("Failed to execute 'send' on 'RTCDataChannel': Message size exceeds maxMessageSize.");
        item = { kind: 'string', text, size };
      }
      c.buffered += item.size;
      c.messagesSent++;
      c.bytesSent += item.size;
      c.queue.push(item);
      deliverDcQueue(this);
    }
    close() {
      const c = chan(this, 'close');
      if (c.detached || c.state === 'closing' || c.state === 'closed') return;
      c.state = 'closing';
      if (c.port) {
        try { c.port.postMessage({ t: 'close' }); } catch (_) {}
        return;
      }
      c.closingPending = true;
      if (!c.draining && !c.queue.length) {
        task(() => finishDcClose(this));
      } else {
        deliverDcQueue(this);
      }
    }
  }
  const chan = (o, what) => {
    const i = channels.get(o) || dcProxies.get(o);
    if (!i) throw invocation(what, 'RTCDataChannel');
    return i;
  };
  for (const n of ['open', 'message', 'bufferedamountlow', 'error', 'closing', 'close']) handler(RTCDataChannel, n, (o) => chan(o, 'on' + n));
  idl(RTCDataChannel, 'RTCDataChannel');

  // ---- Configuration --------------------------------------------------------------------------
  const BUNDLE_POLICIES = ['balanced', 'max-compat', 'max-bundle'];
  const ICE_POLICIES = ['all', 'relay'];
  const MUX_POLICIES = ['require'];
  const parseIceUrl = (url) => {
    const m = /^(stuns?|turns?):(.*)$/i.exec(url);
    if (!m) throw dom(`'${url}' is not a valid STUN/TURN URL.`, 'SyntaxError');
    const scheme = m[1].toLowerCase();
    let rest = m[2];
    let query = '';
    const q = rest.indexOf('?');
    if (q >= 0) {
      query = rest.slice(q + 1);
      rest = rest.slice(0, q);
    }
    if (/[#/\\@]/.test(rest) || rest === '') throw dom(`'${url}' is not a valid STUN/TURN URL.`, 'SyntaxError');
    let host = rest;
    let port = null;
    if (rest[0] === '[') {
      const e = rest.indexOf(']');
      if (e < 0) throw dom(`'${url}' is not a valid STUN/TURN URL.`, 'SyntaxError');
      host = rest.slice(1, e);
      const tail = rest.slice(e + 1);
      if (tail !== '') {
        if (tail[0] !== ':') throw dom(`'${url}' is not a valid STUN/TURN URL.`, 'SyntaxError');
        port = tail.slice(1);
      }
      if (!/^[0-9a-fA-F:.]+$/.test(host) || host.indexOf(':') < 0) throw dom(`'${url}' is not a valid STUN/TURN URL.`, 'SyntaxError');
    } else {
      const c = rest.indexOf(':');
      if (c >= 0) {
        if (rest.indexOf(':', c + 1) >= 0) throw dom(`'${url}' is not a valid STUN/TURN URL.`, 'SyntaxError');
        host = rest.slice(0, c);
        port = rest.slice(c + 1);
      }
      if (host === '' || !/^[A-Za-z0-9._~%!$&'()*+,;=-]+$/.test(host)) throw dom(`'${url}' is not a valid STUN/TURN URL.`, 'SyntaxError');
    }
    if (port !== null && (!/^\d{1,5}$/.test(port) || +port > 65535)) throw dom(`'${url}' is not a valid STUN/TURN URL.`, 'SyntaxError');
    if (query !== '') {
      if (scheme.slice(0, 4) !== 'turn' || !/^transport=(udp|tcp)$/.test(query)) throw dom(`'${url}' is not a valid STUN/TURN URL.`, 'SyntaxError');
    }
    return scheme;
  };
  const HEADER_ENC_POLICIES = ['disable', 'negotiate', 'require'];
  const readConfiguration = (cfg, what, previous) => {
    cfg = toDict(cfg, what);
    const out = {
      iceServers: [], iceTransportPolicy: 'all', bundlePolicy: 'balanced', rtcpMuxPolicy: 'require', iceCandidatePoolSize: 0, certificates: [],
      alwaysNegotiateDataChannels: false, targetLatency: 'lowest', rtpHeaderEncryptionPolicy: 'negotiate',
    };
    if (previous) O.assign(out, previous, { iceServers: previous.iceServers, certificates: previous.certificates });
    if (cfg.iceServers !== undefined) {
      if (cfg.iceServers === null) throw new TypeErrorC(`${what}: Failed to read the 'iceServers' property from 'RTCConfiguration': The provided value cannot be converted to a sequence.`);
      out.iceServers = toSeq(cfg.iceServers, what).map((s) => {
        if (!isObj(s)) throw new TypeErrorC(`${what}: Failed to read the 'iceServers' property from 'RTCConfiguration': The provided value is not of type 'RTCIceServer'.`);
        if (s.urls === undefined) throw new TypeErrorC(`${what}: Failed to read the 'urls' property from 'RTCIceServer': Required member is undefined.`);
        const urls = typeof s.urls === 'string' || !isObj(s.urls) ? [String(s.urls)] : toSeq(s.urls, what).map(String);
        if (!urls.length) throw dom('urls is empty.', 'SyntaxError');
        const credType = s.credentialType === undefined ? undefined : toEnum(s.credentialType, ['password', 'oauth'], `${what}: Failed to read the 'credentialType' property from 'RTCIceServer'`);
        let credential;
        if (s.credential !== undefined) {
          if (credType === 'oauth') {
            if (isObj(s.credential)) {
              if (typeof s.credential.macKey !== 'string' || typeof s.credential.accessToken !== 'string') {
                throw new TypeErrorC(`${what}: Failed to read the 'credential' property from 'RTCIceServer': Invalid RTCOAuthCredential.`);
              }
              credential = { macKey: s.credential.macKey, accessToken: s.credential.accessToken };
            } else {
              credential = String(s.credential);
            }
          } else {
            if (typeof s.credential !== 'string' && isObj(s.credential)) throw new TypeErrorC(`${what}: Failed to read the 'credential' property from 'RTCIceServer': Invalid credential type.`);
            credential = String(s.credential);
          }
        }
        return { urls, username: s.username === undefined ? undefined : String(s.username), credential, credentialType: credType };
      });
      for (const s of out.iceServers) {
        let turn = false;
        for (const u of s.urls) if (parseIceUrl(u).slice(0, 4) === 'turn') turn = true;
        if (turn) {
          if (s.credentialType === 'oauth' && (!isObj(s.credential))) {
            throw dom('OAuth credentialType requires an RTCOAuthCredential object for TURN servers.', 'InvalidAccessError');
          }
          if (s.username === undefined || s.credential === undefined || s.credential === '') throw dom('Both username and credential are required when the URL scheme is "turn" or "turns".', 'InvalidAccessError');
          if (new TextEncoder().encode(s.username).length > 509) throw dom('The TURN username is longer than 509 bytes.', 'InvalidAccessError');
        }
      }
      out.iceServers = out.iceServers.map((s) => {
        const o = { urls: s.urls };
        if (s.username !== undefined) o.username = s.username;
        if (s.credential !== undefined) o.credential = s.credential;
        if (s.credentialType !== undefined) o.credentialType = s.credentialType;
        return o;
      });
    }
    if (cfg.iceTransportPolicy !== undefined) out.iceTransportPolicy = toEnum(cfg.iceTransportPolicy, ICE_POLICIES, `${what}: Failed to read the 'iceTransportPolicy' property from 'RTCConfiguration'`);
    if (cfg.bundlePolicy !== undefined) out.bundlePolicy = toEnum(cfg.bundlePolicy, BUNDLE_POLICIES, `${what}: Failed to read the 'bundlePolicy' property from 'RTCConfiguration'`);
    if (cfg.rtcpMuxPolicy !== undefined) out.rtcpMuxPolicy = toEnum(cfg.rtcpMuxPolicy, MUX_POLICIES, `${what}: Failed to read the 'rtcpMuxPolicy' property from 'RTCConfiguration'`);
    if (cfg.targetLatency !== undefined) out.targetLatency = toEnum(cfg.targetLatency, ['lowest', 'none'], `${what}: Failed to read the 'targetLatency' property from 'RTCConfiguration'`);
    if (cfg.rtpHeaderEncryptionPolicy !== undefined) out.rtpHeaderEncryptionPolicy = toEnum(cfg.rtpHeaderEncryptionPolicy, HEADER_ENC_POLICIES, `${what}: Failed to read the 'rtpHeaderEncryptionPolicy' property from 'RTCConfiguration'`);
    if (cfg.iceCandidatePoolSize !== undefined) out.iceCandidatePoolSize = toUnsigned(cfg.iceCandidatePoolSize, 8, `${what}: Failed to read the 'iceCandidatePoolSize' property from 'RTCConfiguration'`, true);
    if (cfg.peerIdentity !== undefined) out.peerIdentity = '' + cfg.peerIdentity;
    if (cfg.alwaysNegotiateDataChannels !== undefined) out.alwaysNegotiateDataChannels = !!cfg.alwaysNegotiateDataChannels;
    if (cfg.encodedInsertableStreams !== undefined || cfg.forceEncodedVideoInsertableStreams !== undefined || cfg.forceEncodedAudioInsertableStreams !== undefined) {
      out.encodedInsertableStreams = !!(cfg.encodedInsertableStreams || cfg.forceEncodedVideoInsertableStreams || cfg.forceEncodedAudioInsertableStreams);
    }
    if (cfg.certificates !== undefined) {
      out.certificates = toSeq(cfg.certificates, what).map((c) => {
        if (!isCertificate(c)) throw new TypeErrorC(`${what}: Failed to read the 'certificates' property from 'RTCConfiguration': Failed to convert value to 'RTCCertificate'.`);
        return c;
      });
      const now = Date.now();
      for (const c of out.certificates) {
        const ci = certInfo.get(c);
        if (ci.expires <= now) throw dom('The certificate has expired.', 'InvalidAccessError');
        if (ci.origin && ci.origin !== native.origin()) throw dom('The certificate does not match the origin.', 'InvalidAccessError');
      }
    }
    return out;
  };
  const showConfiguration = (c) => ({
    iceServers: c.iceServers.map((s) => O.assign({}, s, { urls: s.urls.slice() })), iceTransportPolicy: c.iceTransportPolicy,
    bundlePolicy: c.bundlePolicy, rtcpMuxPolicy: c.rtcpMuxPolicy, iceCandidatePoolSize: c.iceCandidatePoolSize, certificates: c.certificates.slice(),
    alwaysNegotiateDataChannels: c.alwaysNegotiateDataChannels, targetLatency: c.targetLatency,
    rtpHeaderEncryptionPolicy: c.rtpHeaderEncryptionPolicy,
  });

  // ---- RTCPeerConnection ----------------------------------------------------------------------
  const pcs = new WeakMap();
  const getPc = (o, what) => {
    const i = pcs.get(o);
    if (!i) throw invocation(what, 'RTCPeerConnection');
    return i;
  };
  const closedError = () => dom('The RTCPeerConnection\'s signalingState is \'closed\'.', 'InvalidStateError');
  const fire = (target, event) => target.dispatchEvent(event);

  // The operations chain (WebRTC 4.4.1.2): one operation at a time; the negotiation-needed flag is
  // looked at again whenever the chain drains.
  const enqueue = (P, fn) => new PromiseC((resolve, reject) => {
    P.chain.push({ fn, resolve, reject, commits: [] });
    if (P.chain.length === 1) runChain(P);
  });
  const deferCommit = (P, fn) => {
    if (P.chain.length) P.chain[0].commits.push(fn);
    else fn();
  };
  const runChain = (P) => {
    const item = P.chain[0];
    // Operations run in a later task-like step, never inside the call (WebRTC 4.4.1.2).
    const r = PromiseC.resolve().then(() => item.fn());
    r.then((v) => finishOp(P, item, true, v), (e) => finishOp(P, item, false, e));
  };
  const finishOp = (P, item, ok, value) => {
    // The promise settles in a queued task (WebRTC 4.4.1.2), then the next operation starts.
    task(() => {
      if (ok && item.commits.length) {
        for (const fn of item.commits) fn();
      }
      P.chain.shift();
      if (ok) item.resolve(value);
      else item.reject(value);
      if (P.chain.length) runChain(P);
      else if (P.nnAfterChain) {
        P.nnAfterChain = false;
        updateNegotiationNeeded(P);
      }
    });
  };

  // Whether a new offer/answer exchange is needed (WebRTC 4.7.3 "check if negotiation is needed").
  const negotiationNeeded = (P) => {
    if (P.channels.size && !(P.currentLocal && P.currentLocal.plan.some((e) => e.data && !e.rejected))) return true;
    // The descriptions are indexed once: a connection can have 1024 transceivers and sections.
    const cl0 = P.currentLocal;
    const planOf = new Map();
    const localSec = new Map();
    const remoteSec = new Map();
    if (cl0) {
      for (const e of cl0.plan) if (e.T && !planOf.has(e.T)) planOf.set(e.T, e);
      for (const x of cl0.parsed.sections) if (!localSec.has(x.mid)) localSec.set(x.mid, x);
    }
    if (P.currentRemote) for (const x of P.currentRemote.parsed.sections) if (!remoteSec.has(x.mid)) remoteSec.set(x.mid, x);
    for (const T of P.transceivers) {
      if (T.stopped && T.mid === null) continue;
      if (T.stopping && !T.stopped) return true;
      if (T.stopped) continue;
      if (T.mid === null) return true;
      const cl = P.currentLocal;
      if (!cl) return true;
      const e = planOf.get(T);
      if (!e) return true;
      const rem = P.currentRemote;
      if (cl.type === 'offer') {
        if (e.direction !== T.direction) return true;
      } else if (rem) {
        const r = remoteSec.get(T.mid) || null;
        if (r) {
          const rd = r.direction || 'sendrecv';
          const want = mkDir(sendOf(T.direction) && recvOf(rd), recvOf(T.direction) && sendOf(rd));
          if (e.direction !== want) return true;
        }
      }
      if (sendOf(e.direction)) {
        const sec = localSec.get(T.mid);
        const have = sec ? streamIdsOf(sec).slice().sort().join(',') : '';
        if (have !== T.sender.streams.map((x) => x.id).sort().join(',')) return true;
      }
    }
    if (P.restartPending && P.currentLocal) return true;
    return false;
  };
  const updateNegotiationNeeded = (P) => {
    if (P.closed) return;
    if (P.chain.length) {
      P.nnAfterChain = true;
      return;
    }
    if (P.signalingState !== 'stable') {
      P.nnFlag = false;
      return;
    }
    if (!negotiationNeeded(P)) {
      P.nnFlag = false;
      return;
    }
    if (P.nnFlag) return;
    P.nnFlag = true;
    task(() => {
      if (P.closed || !P.nnFlag) return;
      // The queued task checks the state again (WebRTC 4.7.3): a remote offer applied since leaves it
      // have-remote-offer, and the flag is looked at again when the operations chain drains.
      if (P.signalingState !== 'stable') { P.nnFlag = false; return; }
      fire(P.obj, new EventC('negotiationneeded'));
    });
  };

  const ensureIdentity = (P) => {
    if (!P.ufrag) {
      P.ufrag = randomToken(8);
      P.pwd = randomToken(24);
    }
    if (!P.cert) {
      const given = P.config.certificates;
      P.certs = given.length ? given.map((c) => certInfo.get(c)) : [makeCertificate(Date.now() + 30 * 24 * 3600 * 1000)];
      P.cert = P.certs[0];
    }
  };
  const remoteMidsOf = (P) => {
    const d = P.pendingRemote || P.currentRemote;
    return d ? d.parsed.sections.map((s) => s.mid).filter((m) => m !== null) : [];
  };
  const recyclable = (P, i) => {
    // RFC 9429 5.2.2: a rejected section may be reused if rejected in the current local OR current remote description.
    const cl = P.currentLocal && P.currentLocal.plan[i];
    const rem = P.currentRemote && P.currentRemote.parsed.sections[i];
    return !!(((cl && cl.rejected) || (rem && rem.port === 0)) && !P.pendingLocal && !P.pendingRemote);
  };

  // ---- Stopping, transports, rollback ---------------------------------------------------------
  const endReceiverTrack = (T) => {
    const track = T.receiver.track;
    task(() => {
      if (track.readyState === 'live') ms().endTrackByUA(track);
    });
  };
  // [[Stopped]]: the transceiver keeps its mid and stays listed until a local description removes it.
  const stopTransceiver = (T) => {
    if (T.stopped) return;
    T.stopped = true;
    T.stopping = false;
    T.currentDirection = null;
    T.currentCodecs = [];
    T.currentExts = [];
    T.dtls = null;
    deferCommit(T.P, () => endReceiverTrack(T));
  };
  const removeStopped = (P) => {
    for (const T of P.transceivers) if (T.stopped && !T.rejectedByRemote && !T.rejectedByPolicy) T.mid = null;
    P.transceivers = P.transceivers.filter((T) => !T.stopped || T.rejectedByRemote || T.rejectedByPolicy);
  };
  const transportFor = (P, mid) => {
    let t = P.transports.get(mid);
    if (!t) {
      const ice = new RTCIceTransport(token);
      iceTransports.get(ice).gathering = P.gathering;
      iceTransports.get(ice).role = P.iceRole;
      t = { ice, dtls: new RTCDtlsTransport(token, ice) };
      P.transports.set(mid, t);
    }
    return t;
  };
  // Gives the live sections of `plan` their transport: one per BUNDLE group (the group's first live mid),
  // else one per section. Sections that already have one keep it unless `rebind` (an answer's bundle).
  const bindTransports = (P, plan, groups, rebind) => {
    const live = plan.filter((e) => !e.rejected);
    const liveMids = new Set(live.map((x) => x.mid));
    const leaderByMid = new Map();
    if (groups) {
      for (const group of groups) {
        if (!group || !group.length) continue;
        const leader = group.find((m) => liveMids.has(m));
        if (!leader) continue;
        for (const m of group) if (liveMids.has(m)) leaderByMid.set(m, leader);
      }
    }
    for (const e of live) {
      const leader = leaderByMid.get(e.mid) || e.mid;
      const t = transportFor(P, leader);
      if (e.T) {
        if (rebind || !e.T.dtls) e.T.dtls = t.dtls;
      } else if (e.data && (rebind || !P.dataDtls)) P.dataDtls = t.dtls;
    }
    if (rebind) {
      const usedDtls = new Set();
      for (const e of live) {
        if (e.T && e.T.dtls) usedDtls.add(e.T.dtls);
        else if (e.data && P.dataDtls) usedDtls.add(P.dataDtls);
      }
      const unusedTransports = [];
      for (const [mid, t] of Array.from(P.transports.entries())) {
        if (!usedDtls.has(t.dtls)) {
          P.transports.delete(mid);
          unusedTransports.push(t);
        }
      }
      if (unusedTransports.length > 0) {
        deferCommit(P, () => task(() => {
          for (const t of unusedTransports) {
            const dtls = dtlsTransports.get(t.dtls);
            const ice = iceTransports.get(t.ice);
            if (dtls.state !== 'closed') {
              dtls.state = 'closed';
              fire(t.dtls, new EventC('statechange'));
            }
            if (ice.state !== 'closed') {
              ice.state = 'closed';
              fire(t.ice, new EventC('statechange'));
            }
          }
        }));
      }
    }
  };
  const bundleOf = (parsed) => {
    const g = parsed.session.groups.find((x) => x[0] === 'BUNDLE');
    return g ? g.slice(1) : null;
  };
  const balancedGroups = (plan) => {
    const byKind = new Map();
    for (const e of plan) {
      if (e.rejected || !e.mid) continue;
      const kind = e.T ? e.T.kind : e.data ? 'application' : null;
      if (!kind) continue;
      let list = byKind.get(kind);
      if (!list) { list = []; byKind.set(kind, list); }
      list.push(e.mid);
    }
    return Array.from(byKind.values());
  };

  // The signaling state machine (WebRTC 4.3.1 and 4.4.1.6): the state a description of `type` leads to.
  const nextState = (state, type, local) => {
    if (type === 'rollback') {
      return state === (local ? 'have-local-offer' : 'have-remote-offer') ? 'stable' : null;
    }
    if (local) {
      if (type === 'offer') return state === 'stable' || state === 'have-local-offer' ? 'have-local-offer' : null;
      if (state === 'have-remote-offer' || state === 'have-local-pranswer') return type === 'answer' ? 'stable' : 'have-local-pranswer';
      return null;
    }
    if (type === 'offer') return state === 'stable' || state === 'have-remote-offer' || state === 'have-local-offer' ? 'have-remote-offer' : null;
    if (state === 'have-local-offer' || state === 'have-remote-pranswer') return type === 'answer' ? 'stable' : 'have-remote-pranswer';
    return null;
  };
  const setSignaling = (P, state) => {
    if (P.signalingState === state) return false;
    P.signalingState = state;
    return true;
  };
  const snapshot = (P) => ({
    mlines: P.mlines.slice(), creds: [P.ufrag, P.pwd], dataDtls: P.dataDtls, sctp: P.sctp, sctpMax: P.sctp ? sctpTransports.get(P.sctp).max : 0,
    restartPending: P.restartPending, restartedCreds: P.restartedCreds,
    t: P.transceivers.map((T) => [T, T.mid, T.dtls, T.firedRecv, T.recvStreamIds, T.direction, T.sender.encodings.map((e) => O.assign({}, e))]),
  });
  // Removes the track of a receiver from the remote streams it was added to (removetrack fires).
  const dropFromStreams = (T) => {
    for (const st of T.recvStreams) ms().uaRemoveTrack(st, T.receiver.track);
    T.recvStreams = [];
    T.recvStreamIds = null;
  };
  // Rolls back the pending description: transceivers it created go, mids it assigned are cleared, a
  // track it announced is taken from its streams again.
  const doRollback = (P, deferEnc = false) => {
    const applyEnc = deferEnc ? (fn) => deferCommit(P, fn) : (fn) => fn();
    const s = P.snap;
    const events = [];
    P.pendingLocal = null;
    P.pendingRemote = null;
    if (s) {
      P.mlines = s.mlines;
      P.dataDtls = s.dataDtls;
      P.sctp = s.sctp;
      P.restartPending = s.restartPending;
      P.restartedCreds = s.restartedCreds;
      if (s.sctp) sctpTransports.get(s.sctp).max = s.sctpMax;
      const keep = new Set(s.t.map((x) => x[0]));
      for (const [T, mid, dtls, fired, ids, , encs] of s.t) {
        T.mid = mid;
        T.dtls = dtls;
        if (encs) applyEnc(() => { T.sender.encodings = encs; });
        if (T.firedRecv && !fired) {
          dropFromStreams(T);
          ms().setTrackMuted(T.receiver.track, true);
        } else if (!T.firedRecv && fired) {
          // The rolled back description had taken the track away: it is announced again.
          const streams = (ids || []).map((id) => remoteStream(P, id));
          for (const st of streams) ms().uaAddTrack(st, T.receiver.track);
          T.recvStreams = streams;
          events.push({ T, R: T.receiver, streams });
        } else if (T.firedRecv && fired) {
          const cur = T.recvStreamIds || [];
          const prev = ids || [];
          if (cur.length !== prev.length || cur.some((x, i) => x !== prev[i])) {
            dropFromStreams(T);
            const streams = prev.map((id) => remoteStream(P, id));
            for (const st of streams) ms().uaAddTrack(st, T.receiver.track);
            T.recvStreams = streams;
            events.push({ T, R: T.receiver, streams });
          }
        }
        T.firedRecv = fired;
        T.recvStreamIds = ids;
      }
      // Only what the rolled back description created goes (WebRTC 4.4.1.6 rollback: transceivers it made for
      // remote m-sections); an addTransceiver()/addTrack() made while it was pending stays, without its mid.
      const gone = P.transceivers.filter((T) => !keep.has(T) && T.fromRemote);
      P.transceivers = P.transceivers.filter((T) => keep.has(T) || !T.fromRemote);
      for (const T of P.transceivers) {
        if (!keep.has(T)) {
          if (T.firedRecv) {
            dropFromStreams(T);
            ms().setTrackMuted(T.receiver.track, true);
            T.firedRecv = false;
          }
          T.mid = null;
          T.dtls = null;
          applyEnc(() => {
            T.sender.encodings = T.kind === 'video' ? [{ active: true, scaleResolutionDownBy: 1 }] : [{ active: true }];
          });
        }
      }
      for (const T of gone) {
        dropFromStreams(T);
        T.mid = null;
        stopTransceiver(T);
      }
      [P.ufrag, P.pwd] = s.creds;
    }
    P.snap = null;
    return events;
  };
  const fireTrackEvents = (P, events) => {
    for (const ev of events) {
      if (P.closed) break;
      fire(P.obj, new RTCTrackEvent('track', { receiver: ev.R.obj, track: ev.R.track, streams: ev.streams, transceiver: ev.T.obj }));
    }
  };
  // The ICE role of this connection (JSEP 3.4.1: the offerer controls); transports made later get it too.
  const setIceRole = (P, role) => {
    P.iceRole = role;
    for (const t of P.transports.values()) iceTransports.get(t.ice).role = role;
  };
  const setGathering = (P, state) => {
    P.gathering = state;
    for (const t of P.transports.values()) {
      iceTransports.get(t.ice).gathering = state;
      fire(t.ice, new EventC('gatheringstatechange'));
    }
    fire(P.obj, new EventC('icegatheringstatechange'));
    if (state === 'complete') {
      // The local description now says there are no more candidates (JSEP 3.5.2: a=end-of-candidates).
      for (const d of [P.pendingLocal, P.currentLocal]) {
        if (!d) continue;
        d.sdp = withEndOfCandidates(d.sdp);
        d.obj = null;
      }
      checkIceFailed(P);
    }
  };
  const END = 'a=end-of-candidates';
  const sdpEol = (sdp) => (sdp.includes('\r\n') ? '\r\n' : '\n');
  const stripEnd = (sdp) => {
    const eol = sdpEol(sdp);
    return sdp.split(/\r?\n/).filter((l) => l !== END).join(eol);
  };
  const withEndOfCandidates = (sdp) => {
    const eol = sdpEol(sdp);
    const out = [];
    let live = false;
    const lines = stripEnd(sdp).split(/\r?\n/);
    const flush = () => { if (live) out.push(END); live = false; };
    for (const l of lines) {
      if (l.startsWith('m=')) {
        flush();
        live = !/^m=\S+ 0 /.test(l);
      }
      if (l === '') { flush(); }
      out.push(l);
    }
    flush();
    return out.join(eol);
  };
  // ---- In-process loopback ICE / DTLS / SCTP / RTP transport ----------------------------------
  let loopbackPeers;
  try {
    if (globalThis.top && globalThis.top.__pyroRtcLoopbackPeers) {
      loopbackPeers = globalThis.top.__pyroRtcLoopbackPeers;
    } else if (globalThis.top) {
      loopbackPeers = new Set();
      O.defineProperty(globalThis.top, '__pyroRtcLoopbackPeers', { value: loopbackPeers, configurable: true });
    } else {
      loopbackPeers = new Set();
    }
  } catch (_) {
    loopbackPeers = new Set();
  }
  let nextLoopbackPort = 50000;
  let nextSsrc = 100000;
  const hexToArrayBuffer = (hex) => {
    const bytes = fromHex(hex);
    return new Uint8Array(bytes).buffer;
  };
  // Inserts a gathered `a=candidate:...` line into the matching m-line section of `sdp`.
  const insertCandidateInSdp = (sdp, mid, candLine) => {
    const eol = sdpEol(sdp);
    const parts = sdp.split(/\r?\n(?=m=)/);
    for (let i = 1; i < parts.length; i++) {
      if (new RegExp(`(^|\\n)a=mid:${mid.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}(\\r?\\n|$)`).test(parts[i])) {
        if (new RegExp(`(^|\\n)a=${candLine.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}(\\r?\\n|$)`).test(parts[i])) break;
        const hasTrail = parts[i].endsWith(eol);
        const body = hasTrail ? parts[i].slice(0, -eol.length) : parts[i];
        parts[i] = body + eol + 'a=' + candLine + (hasTrail ? eol : '');
        break;
      }
    }
    return parts.join(eol);
  };
  const extractAllRemoteCreds = (P) => {
    const rem = P.currentRemote || P.pendingRemote;
    if (!rem || !rem.parsed) return [];
    const out = [];
    for (const sec of rem.parsed.sections) {
      if (sec.port === 0) continue;
      const ufrag = sec.ufrag !== null ? sec.ufrag : rem.parsed.session.ufrag;
      const pwd = sec.pwd !== null ? sec.pwd : rem.parsed.session.pwd;
      const fps = sec.fingerprints.length ? sec.fingerprints : rem.parsed.session.fingerprints;
      out.push({ ufrag, pwd, fp: fps.length ? fps[0].value.toUpperCase() : null });
    }
    return out;
  };
  const extractRemoteCreds = (P) => extractAllRemoteCreds(P)[0] || null;
  const FETCH_BAD_PORTS = new Set([1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101, 102, 103, 104, 109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427, 465, 512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990, 993, 995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667, 6668, 6669, 6697, 10080]);
  const isBlockedTcpCandidate = (p) => !!p && p.protocol === 'tcp' && FETCH_BAD_PORTS.has(p.port);
  const scheduleRemoteCandidateFailure = (P, p) => {
    if (!p || isBlockedTcpCandidate(p) || P.connected || P.connecting) return;
    const isLoopback = p.address === '127.0.0.1' || p.address === '::1' || p.address === 'localhost';
    if (!p.address || (isLoopback && p.protocol !== 'tcp')) return;
    setTimeout(() => {
      if (P.closed || P.connected || P.connecting || P.iceFailed || P.peer) return;
      if (P.iceConnectionState === 'new') {
        P.iceConnectionState = 'checking';
        fire(P.obj, new EventC('iceconnectionstatechange'));
      }
      if (P.connectionState === 'new') {
        P.connectionState = 'connecting';
        fire(P.obj, new EventC('connectionstatechange'));
      }
      const next = P.remoteEnd ? 'failed' : 'disconnected';
      if (P.iceConnectionState !== next) {
        P.iceConnectionState = next;
        if (next === 'failed') P.iceFailed = true;
        fire(P.obj, new EventC('iceconnectionstatechange'));
      }
      if (P.connectionState !== next) {
        P.connectionState = next;
        fire(P.obj, new EventC('connectionstatechange'));
      }
    }, 100);
  };
  const extractSdpCandidates = (P, parsed) => {
    for (const sec of parsed.sections) {
      if (sec.port === 0) continue;
      for (const c of sec.candidates || []) {
        const cand = c.startsWith('candidate:') ? c : 'candidate:' + c;
        const p = parseCandidate(cand, true);
        if (isBlockedTcpCandidate(p)) continue;
        if (!P.remoteCandidates.some((x) => x.mid === sec.mid && x.candidate === cand)) {
          P.remoteCandidates.push({ mid: sec.mid, candidate: cand });
          scheduleRemoteCandidateFailure(P, p);
        }
      }
    }
  };
  const allocDcId = (P) => {
    const client = P.dtlsRole === 'client';
    let id = client ? P.dcNextEven : P.dcNextOdd;
    while (P.channelIds.has(id) && id < 65534) id += 2;
    if (client) P.dcNextEven = id + 2;
    else P.dcNextOdd = id + 2;
    P.channelIds.add(id);
    return id;
  };
  const openSingleDataChannel = (P, ch) => {
    const c = channels.get(ch);
    if (!c || c.state !== 'connecting') return;
    const Q = P.peer;
    if (!Q || Q.closed || !P.sctp || sctpTransports.get(P.sctp).state !== 'connected') return;
    if (c.negotiated) {
      let peerCh = null;
      for (const qch of Q.channels) {
        const qc = channels.get(qch);
        if (qc && qc.negotiated && qc.id === c.id && qc.state !== 'closed') { peerCh = qch; break; }
      }
      c.state = 'open';
      P.dcOpened++;
      if (peerCh) {
        const qc = channels.get(peerCh);
        c.remote = peerCh;
        qc.remote = ch;
        if (qc.state === 'connecting') {
          qc.state = 'open';
          Q.dcOpened++;
          task(() => {
            if (Q.closed || qc.state !== 'open') return;
            if (qc.bridgePort) {
              try { qc.bridgePort.postMessage({ t: 'open', id: qc.id, maxMsg: Q.sctp ? sctpTransports.get(Q.sctp).max : SCTP_CAN_SEND }); } catch (_) {}
            } else {
              fire(peerCh, new EventC('open'));
            }
          });
        }
      }
      task(() => {
        if (P.closed || c.state !== 'open') return;
        if (c.bridgePort) {
          try { c.bridgePort.postMessage({ t: 'open', id: c.id, maxMsg: P.sctp ? sctpTransports.get(P.sctp).max : SCTP_CAN_SEND }); } catch (_) {}
        } else {
          fire(ch, new EventC('open'));
        }
      });
      return;
    }
    if (c.id === null) c.id = allocDcId(P);
    c.state = 'open';
    P.dcOpened++;
    const remoteInit = {
      ordered: c.ordered, maxPacketLifeTime: c.maxPacketLifeTime, maxRetransmits: c.maxRetransmits,
      protocol: c.protocol, negotiated: false, id: c.id, priority: c.priority,
    };
    const rch = new RTCDataChannel(token, Q, c.label, remoteInit);
    const rc = channels.get(rch);
    rc.state = 'open';
    rc.remote = ch;
    c.remote = rch;
    Q.channels.add(rch);
    Q.channelIds.add(c.id);
    Q.dcOpened++;
    task(() => {
      if (P.closed || c.state !== 'open') return;
      if (c.bridgePort) {
        try { c.bridgePort.postMessage({ t: 'open', id: c.id, maxMsg: P.sctp ? sctpTransports.get(P.sctp).max : SCTP_CAN_SEND }); } catch (_) {}
      } else {
        fire(ch, new EventC('open'));
      }
    });
    task(() => {
      if (Q.closed || rc.state !== 'open') return;
      rc.transferableInEvent = true;
      try {
        fire(Q.obj, new RTCDataChannelEvent('datachannel', { channel: rch }));
      } finally {
        rc.transferableInEvent = false;
      }
      task(() => {
        if (Q.closed || rc.state !== 'open') return;
        if (rc.bridgePort) {
          try { rc.bridgePort.postMessage({ t: 'open', id: rc.id, maxMsg: Q.sctp ? sctpTransports.get(Q.sctp).max : SCTP_CAN_SEND }); } catch (_) {}
        } else {
          fire(rch, new EventC('open'));
        }
      });
    });
  };
  const openDataChannels = (P) => {
    for (const ch of Array.from(P.channels)) openSingleDataChannel(P, ch);
  };
  const matchRemoteReceivers = (Q, T) => {
    const out = [];
    const direct = Q.transceivers.find((x) => !x.stopped && x.mid === T.mid);
    if (T.sender.encodings.length > 1) {
      if (T.sender.encodings.every((e) => e.rid !== undefined && Q.transceivers.some((x) => !x.stopped && x.mid === e.rid))) {
        for (let i = 0; i < T.sender.encodings.length; i++) {
          const enc = T.sender.encodings[i];
          const rt = Q.transceivers.find((x) => !x.stopped && x.mid === enc.rid);
          if (rt) out.push({ RT: rt, encIdx: i, enc });
        }
        return out;
      }
      // SDP-munged simulcast (e.g., swapRidAndMidExtensionsInSimulcastOffer) where Q has one m-section per encoding.
      const qSameKind = Q.transceivers.filter((x) => !x.stopped && x.kind === T.kind);
      const pSameKind = T.P.transceivers.filter((x) => !x.stopped && x.kind === T.kind);
      if (pSameKind.length === 1 && qSameKind.length >= T.sender.encodings.length) {
        for (let i = 0; i < T.sender.encodings.length; i++) {
          out.push({ RT: qSameKind[i], encIdx: i, enc: T.sender.encodings[i] || { active: true } });
        }
        return out;
      }
    }
    if (direct) {
      out.push({ RT: direct, encIdx: 0, enc: T.sender.encodings[0] || { active: true } });
      return out;
    }
    for (let i = 0; i < T.sender.encodings.length; i++) {
      const enc = T.sender.encodings[i];
      if (enc.rid !== undefined) {
        const rt = Q.transceivers.find((x) => !x.stopped && x.mid === enc.rid);
        if (rt) out.push({ RT: rt, encIdx: i, enc });
      }
    }
    return out;
  };
  const syncMediaTracks = (P) => {
    const peerList = [];
    if (P.peer && !P.peer.closed) peerList.push(P.peer);
    if (P.extraPeers) for (const ep of P.extraPeers) if (ep && !ep.closed && !peerList.includes(ep)) peerList.push(ep);
    if (!peerList.length || P.closed || P.connectionState !== 'connected') return;
    for (const Q of peerList) {
    for (const T of P.transceivers) {
      if (T.stopped || !T.mid) continue;
      const pairs = matchRemoteReceivers(Q, T);
      if (!pairs.length) continue;
      const baseSending = !T.stopping && !T.stopped
        && (T.currentDirection === 'sendrecv' || T.currentDirection === 'sendonly')
        && T.sender.track && T.sender.track.readyState === 'live';
      if (baseSending) {
        if (!T.sender.ssrcs || T.sender.ssrcs.length !== T.sender.encodings.length) {
          T.sender.ssrcs = T.sender.encodings.map(() => nextSsrc++);
          T.sender.encStats = T.sender.encodings.map(() => ({ packets: 0, bytes: 0, frames: 0, keyFrames: 0 }));
        }
      }
      for (const { RT, encIdx, enc } of pairs) {
        const receiving = !RT.stopped && !RT.stopping && RT.firedRecv
          && (RT.currentDirection === 'sendrecv' || RT.currentDirection === 'recvonly');
        const sending = baseSending && receiving && enc.active !== false;
        if (sending) {
          const ssrc = T.sender.ssrcs[encIdx] || T.sender.ssrcs[0];
          const initPkts = T.kind === 'video' ? 1 : 1;
          const initBytes = T.kind === 'video' ? 1200 : 160;
          const initFrames = T.kind === 'video' ? 1 : 0;
          const dropUnencrypted = Q.config.rtpHeaderEncryptionPolicy === 'require' && !T.sendingCryptex;
          if (!RT.receiver.inStats) {
            RT.receiver.inStats = {
              packets: dropUnencrypted ? 0 : initPkts,
              bytes: dropUnencrypted ? 0 : initBytes,
              frames: dropUnencrypted ? 0 : initFrames,
              keyFrames: dropUnencrypted ? 0 : initFrames,
              ssrc,
              audioEnergy: T.kind === 'audio' && !dropUnencrypted ? 0.0005 : 0,
              samplesDuration: T.kind === 'audio' && !dropUnencrypted ? 0.04 : 0,
            };
            if (T.sender.encStats && T.sender.encStats[encIdx] && T.sender.encStats[encIdx].packets === 0) {
              T.sender.encStats[encIdx].packets = initPkts;
              T.sender.encStats[encIdx].bytes = initBytes;
              T.sender.encStats[encIdx].frames = initFrames;
              T.sender.encStats[encIdx].keyFrames = initFrames;
            }
          } else {
            RT.receiver.inStats.ssrc = ssrc;
            if (RT.receiver.inStats.packets === 0 && !dropUnencrypted) {
              RT.receiver.inStats.packets = initPkts;
              RT.receiver.inStats.bytes = initBytes;
              RT.receiver.inStats.frames = initFrames;
              RT.receiver.inStats.keyFrames = initFrames;
            }
          }
          RT.receiver.source.senderTrack = T.sender.track;
          RT.receiver.source.senderEnc = enc;
          RT.receiver.source.senderCodec = (T.currentCodecs && T.currentCodecs[0]) || null;
          if (RT.receiver.track.muted) {
            ms().setTrackMuted(RT.receiver.track, false);
          }
        } else {
          if (RT.receiver.source.senderTrack === T.sender.track) {
            RT.receiver.source.senderTrack = null;
            RT.receiver.source.senderEnc = null;
            RT.receiver.source.senderCodec = null;
          }
          if (RT.receiver.track && !RT.receiver.track.muted && (!receiving || !T.sender.track || enc.active === false || T.stopping || T.stopped)) {
            ms().setTrackMuted(RT.receiver.track, true);
          }
        }
      }
    }
    }
    if (!P.mediaTimer) {
      const tickMedia = () => {
        if (P.closed || !P.peer || P.peer.closed || P.connectionState !== 'connected') {
          clearInterval(P.mediaTimer);
          P.mediaTimer = null;
          return;
        }
        const now = performance.timeOrigin + performance.now();
        for (const T of P.transceivers) {
          if (T.stopped || T.stopping || !T.mid) continue;
          const pairs = matchRemoteReceivers(P.peer, T);
          if (!pairs.length) continue;
          const sending = (T.currentDirection === 'sendrecv' || T.currentDirection === 'sendonly')
            && T.sender.track && T.sender.track.readyState === 'live';
          if (!sending) continue;
          if (!T.sender.ssrcs || T.sender.ssrcs.length !== T.sender.encodings.length) {
            T.sender.ssrcs = T.sender.encodings.map(() => nextSsrc++);
            T.sender.encStats = T.sender.encodings.map(() => ({ packets: 0, bytes: 0, frames: 0, keyFrames: 0, lastFrameAt: 0, frameAcc: 0 }));
          }
          const frameNow = Date.now();
          for (let i = 0; i < T.sender.encodings.length; i++) {
            const enc = T.sender.encodings[i];
            if (enc.active === false) continue;
            const st = T.sender.encStats[i];
            const pkts = T.kind === 'video' ? 3 : 2;
            let bytes = T.kind === 'video' ? 3600 : 320;
            if (typeof enc.maxBitrate === 'number') {
              bytes = MathC.max(0, MathC.min(bytes, MathC.floor(enc.maxBitrate / 160)));
            }
            let frames = T.kind === 'video' ? 2 : 0;
            if (T.kind === 'video' && typeof enc.maxFramerate === 'number') {
              if (enc.maxFramerate <= 0) {
                frames = 0;
              } else {
                const dtSec = st.lastFrameAt ? Math.max(0, (frameNow - st.lastFrameAt) / 1000) : 0.04;
                st.frameAcc = (st.frameAcc || 0) + dtSec * Math.min(30, enc.maxFramerate);
                frames = Math.floor(st.frameAcc);
                st.frameAcc -= frames;
              }
              st.lastFrameAt = frameNow;
            } else {
              st.lastFrameAt = frameNow;
              st.frameAcc = 0;
            }
            st.packets += pkts;
            st.bytes += bytes;
            st.frames += frames;
            let keyInc = 0;
            if (T.kind === 'video') {
              if (st.keyFrames === 0) keyInc++;
              if (T.sender.pendingKeyFrames && T.sender.pendingKeyFrames.delete(i)) keyInc++;
              st.keyFrames += keyInc;
            }
            const pair = pairs.find((p) => p.encIdx === i) || (pairs.length === 1 ? pairs[0] : null);
            const dropUnencrypted = pair && P.peer && P.peer.config.rtpHeaderEncryptionPolicy === 'require' && !T.sendingCryptex;
            if (pair && !dropUnencrypted) {
              const RT = pair.RT;
              const ssrc = T.sender.ssrcs[i];
              if (!RT.receiver.inStats) RT.receiver.inStats = { packets: 0, bytes: 0, frames: 0, keyFrames: 0, ssrc, audioEnergy: 0, samplesDuration: 0, jbDelay: 0, jbEmitted: 0, seq: 0 };
              RT.receiver.inStats.packets += pkts;
              RT.receiver.inStats.bytes += bytes;
              RT.receiver.inStats.frames += frames;
              if (T.kind === 'video') {
                if (RT.receiver.inStats.keyFrames === 0) RT.receiver.inStats.keyFrames = 1;
                else if (keyInc > 0) RT.receiver.inStats.keyFrames += keyInc;
                const tsSet = T.sender.track && T.sender.track.getSettings ? T.sender.track.getSettings() : {};
                const [fw, fh] = scaledDims(tsSet.width || 640, tsSet.height || 480, enc, (T.currentCodecs && T.currentCodecs[0]) || null, T.sender.degradation);
                RT.receiver.inStats.width = fw;
                RT.receiver.inStats.height = fh;
              }
              const jbTarget = (RT.receiver.jitterBufferTarget !== null && RT.receiver.jitterBufferTarget !== undefined ? RT.receiver.jitterBufferTarget : 20) / 1000;
              const emitted = T.kind === 'video' ? frames : 1920;
              RT.receiver.inStats.jbEmitted = (RT.receiver.inStats.jbEmitted || 0) + emitted;
              RT.receiver.inStats.jbDelay = (RT.receiver.inStats.jbDelay || 0) + emitted * jbTarget;
              if (T.kind === 'audio') {
                RT.receiver.inStats.audioEnergy += 0.0005;
                RT.receiver.inStats.samplesDuration += 0.04;
              }
              if (RT.receiver.inStats.keyFrames === 0 && T.kind === 'video') RT.receiver.inStats.keyFrames = 1;
              const clock = T.kind === 'video' ? 90000 : 48000;
              const rtpTs = (MathC.floor(performance.now() * clock / 1000) >>> 0);
              const srcEntry = { timestamp: now, source: ssrc, rtpTimestamp: rtpTs };
              if (T.kind === 'audio') srcEntry.audioLevel = 0.05;
              const hasAbsCapSync = !!(RT.currentExts && RT.currentExts.some((x) => x.uri === ABS_CAPTURE_TIME_URI));
              if (hasAbsCapSync) {
                srcEntry.captureTimestamp = srcEntry.timestamp;
                srcEntry.senderCaptureTimeOffset = 0;
              }
              RT.receiver.syncSources = [srcEntry];
              // Encoded transform / createEncodedStreams frame delivery
              const pt = T.currentCodecs && T.currentCodecs.length ? T.currentCodecs[0].pt : (T.kind === 'video' ? 96 : 111);
              const mime = T.currentCodecs && T.currentCodecs.length ? `${T.kind}/${T.currentCodecs[0].name}` : (T.kind === 'video' ? 'video/VP8' : 'audio/opus');
              const kfWaiters = T.sender.kfWaiters && T.sender.kfWaiters.length ? T.sender.kfWaiters.splice(0) : null;
              const isKey = !!T.sender.forceKeyFrame || !!kfWaiters || ((T.sender.encFrameSeq = (T.sender.encFrameSeq || 0) + 1) === 1);
              T.sender.forceKeyFrame = false;
              const payload = new Uint8Array(64);
              for (let k = 0; k < 64; k++) payload[k] = (k + st.packets) & 0xff;
              const meta = T.kind === 'video'
                ? { frameId: st.frames, dependencies: isKey ? [] : [MathC.max(0, st.frames - 1)], width: 640, height: 480, spatialIndex: 0, temporalIndex: 0, synchronizationSource: ssrc, payloadType: pt, contributingSources: [], rtpTimestamp: rtpTs, captureTime: performance.now(), mimeType: mime }
                : { synchronizationSource: ssrc, payloadType: pt, contributingSources: [], rtpTimestamp: rtpTs, captureTime: performance.now(), audioLevel: 0.05, mimeType: mime };
              if (T.sender.transformPort) {
                const sf = T.kind === 'video' ? new RTCEncodedVideoFrame(token, { type: isKey ? 'key' : 'delta', data: payload.buffer.slice(0), meta })
                  : new RTCEncodedAudioFrame(token, { data: payload.buffer.slice(0), meta });
                try { T.sender.transformPort.postMessage({ __kind: 'frame', frame: sf, timeOrigin: performance.timeOrigin }); } catch (_) {}
                if (kfWaiters) {
                  T.sender.lastKfTs = MathC.max((T.sender.lastKfTs || 0) + 1, rtpTs);
                  for (const kp of kfWaiters) {
                    try { kp.postMessage({ __ctl: 'keyframe-ack', timestamp: T.sender.lastKfTs }); } catch (_) {}
                  }
                }
              } else if (T.sender.encReadableCtrl) {
                const sf = T.kind === 'video' ? new RTCEncodedVideoFrame(token, { type: isKey ? 'key' : 'delta', data: payload.buffer.slice(0), meta })
                  : new RTCEncodedAudioFrame(token, { data: payload.buffer.slice(0), meta });
                try { T.sender.encReadableCtrl.enqueue(sf); } catch (_) {}
              } else if (RT.receiver.transformPort || RT.receiver.encReadableCtrl) {
                const now = performance.now();
                const hasAbsCap = !!(RT.currentExts && RT.currentExts.some((x) => x.uri === ABS_CAPTURE_TIME_URI));
                const rMeta = O.assign({}, meta, { receiveTime: now });
                if (hasAbsCap) {
                  rMeta.captureTime = rMeta.captureTime !== undefined ? MathC.min(rMeta.captureTime, now) : now;
                  rMeta.senderCaptureTimeOffset = 0;
                } else {
                  delete rMeta.captureTime;
                  delete rMeta.senderCaptureTimeOffset;
                }
                if (T.kind === 'audio') {
                  rMeta.sequenceNumber = (RT.receiver.inStats.seq = ((RT.receiver.inStats.seq || 0) + 1) & 0xffff);
                }
                const rf = T.kind === 'video' ? new RTCEncodedVideoFrame(token, { type: isKey ? 'key' : 'delta', data: payload.buffer.slice(0), meta: rMeta })
                  : new RTCEncodedAudioFrame(token, { data: payload.buffer.slice(0), meta: rMeta });
                if (RT.receiver.transformPort) {
                  try { RT.receiver.transformPort.postMessage({ __kind: 'frame', frame: rf, timeOrigin: performance.timeOrigin }); } catch (_) {}
                } else {
                  try { RT.receiver.encReadableCtrl.enqueue(rf); } catch (_) {}
                }
              }
              const rtEntry = P.peer.transports.get(RT.mid) || P.peer.transports.values().next().value;
              if (rtEntry) { rtEntry.bytesReceived = (rtEntry.bytesReceived || 0) + bytes; rtEntry.packetsReceived = (rtEntry.packetsReceived || 0) + pkts; }
            }
            const tEntry = P.transports.get(T.mid) || P.transports.values().next().value;
            if (tEntry) { tEntry.bytesSent = (tEntry.bytesSent || 0) + bytes; tEntry.packetsSent = (tEntry.packetsSent || 0) + pkts; }
          }
        }
      };
      P.mediaTimer = setInterval(tickMedia, 40);
      tickMedia();
    }
  };
  const tryConnect = (P) => {
    if (P.closed) return;
    if (P.config.iceTransportPolicy === 'relay') {
      P.connectGen++;
      P.connected = false;
      P.connecting = false;
      return;
    }
    if (!P.transports.size) return;
    if (!P.currentLocal || !P.currentRemote) return;
    if (P.connected && P.peer) {
      const pRemCheck = extractRemoteCreds(P);
      const peerChanged = P.peer.closed || (P.connectedUfrag && P.ufrag !== P.connectedUfrag) || !pRemCheck || pRemCheck.ufrag !== P.peer.ufrag || pRemCheck.pwd !== P.peer.pwd;
      if (peerChanged) {
        P.connectGen++;
        P.connected = false;
        P.connecting = false;
        P.peer = null;
      } else {
        // Renegotiation on already-connected pair: bring up any new unbundled transports.
        const newTransports = [];
        for (const [mid, t] of P.transports) {
          if (dtlsTransports.get(t.dtls).state === 'new') newTransports.push([mid, t]);
        }
        if (newTransports.length > 0) {
          if (P.connectionState === 'connected') {
            P.connectionState = 'connecting';
            fire(P.obj, new EventC('connectionstatechange'));
          }
          const Q2 = P.peer;
          task(() => {
            if (P.closed) return;
            for (const [mid, t] of newTransports) {
              const ice = iceTransports.get(t.ice);
              const dtls = dtlsTransports.get(t.dtls);
              if (ice.state === 'new') {
                ice.state = 'connected';
                fire(t.ice, new EventC('statechange'));
              }
              if (dtls.state === 'new') {
                dtls.state = 'connecting';
                fire(t.dtls, new EventC('statechange'));
              }
            }
            task(() => {
              if (P.closed) return;
              for (const [mid, t] of newTransports) {
                const dtls = dtlsTransports.get(t.dtls);
                if (Q2 && Q2.cert) dtls.remoteCerts = [hexToArrayBuffer(Q2.cert.der)];
                if (dtls.state !== 'connected') {
                  dtls.state = 'connected';
                  fire(t.dtls, new EventC('statechange'));
                }
              }
              if (P.connectionState === 'connecting') {
                P.connectionState = 'connected';
                fire(P.obj, new EventC('connectionstatechange'));
              }
              if (P.sctp && sctpTransports.get(P.sctp).state !== 'connected') {
                const s = sctpTransports.get(P.sctp);
                s.state = 'connected';
                s.maxChannels = 65535;
                fire(P.sctp, new EventC('statechange'));
                openDataChannels(P);
              }
              syncMediaTracks(P);
              if (Q2 && !Q2.closed) syncMediaTracks(Q2);
            });
          });
          return;
        }
        // Renegotiation on already-connected pair: sync SCTP / channels / media tracks.
        if (P.sctp && sctpTransports.get(P.sctp).state !== 'connected') {
          const s = sctpTransports.get(P.sctp);
          s.state = 'connected';
          s.maxChannels = 65535;
          fire(P.sctp, new EventC('statechange'));
          openDataChannels(P);
        }
        task(() => {
          if (P.closed) return;
          syncMediaTracks(P);
          if (P.peer && !P.peer.closed) syncMediaTracks(P.peer);
        });
        return;
      }
    }
    const pRems = extractAllRemoteCreds(P);
    const pRem = pRems[0] || null;
    if (!pRem || !pRem.ufrag || !pRem.pwd) return;
    let Q = null;
    let pMatched = null;
    let qMatched = null;
    for (const cand of loopbackPeers) {
      if (cand === P || cand.closed || cand.config.iceTransportPolicy === 'relay') continue;
      if (!cand.currentLocal || !cand.currentRemote) continue;
      const pm = pRems.find((c) => c.ufrag === cand.ufrag && c.pwd === cand.pwd);
      if (!pm) continue;
      const qm = extractAllRemoteCreds(cand).find((c) => c.ufrag === P.ufrag && c.pwd === P.pwd);
      if (!qm) continue;
      Q = cand;
      pMatched = pm;
      qMatched = qm;
      break;
    }
    if (!Q) {
      // Half-negotiated prflx ICE: P has remote offer + local answer + remote candidates, while Q still has pendingLocal offer.
      if (P.remoteCandidates.length > 0 && !P.prflxConnected) {
        let Qpre = null;
        for (const cand of loopbackPeers) {
          if (cand === P || cand.closed || cand.config.iceTransportPolicy === 'relay') continue;
          if (!cand.pendingLocal || cand.currentRemote) continue;
          if (cand.ufrag !== pRem.ufrag || cand.pwd !== pRem.pwd) continue;
          Qpre = cand;
          break;
        }
        if (Qpre) {
          P.prflxConnected = true;
          Qpre.prflxPeer = P;
          task(() => {
            if (P.closed || Qpre.closed) return;
            for (const [mid, t] of P.transports) {
              const ice = iceTransports.get(t.ice);
              const lCand = ice.localCandidates[0] || new RTCIceCandidate({
                candidate: `candidate:1 1 udp 2122260223 127.0.0.1 ${P.port} typ host generation 0 ufrag ${P.ufrag}`,
                sdpMid: mid, sdpMLineIndex: 0, usernameFragment: P.ufrag,
              });
              if (!ice.localCandidates.length) ice.localCandidates.push(lCand);
              const rCand = ice.remoteCandidates[0] || new RTCIceCandidate({
                candidate: `candidate:1 1 udp 2122260223 127.0.0.1 ${Qpre.port} typ host generation 0 ufrag ${Qpre.ufrag}`,
                sdpMid: mid, sdpMLineIndex: 0, usernameFragment: Qpre.ufrag,
              });
              if (!ice.remoteCandidates.length) ice.remoteCandidates.push(rCand);
              ice.selectedPair = { local: lCand, remote: rCand };
              ice.pairChanges++;
              ice.state = 'connected';
              fire(t.ice, new EventC('statechange'));
            }
            for (const [mid, t] of Qpre.transports) {
              const ice = iceTransports.get(t.ice);
              const lCand = ice.localCandidates[0] || new RTCIceCandidate({
                candidate: `candidate:1 1 udp 2122260223 127.0.0.1 ${Qpre.port} typ host generation 0 ufrag ${Qpre.ufrag}`,
                sdpMid: mid, sdpMLineIndex: 0, usernameFragment: Qpre.ufrag,
              });
              if (!ice.localCandidates.length) ice.localCandidates.push(lCand);
              const rCand = makePrflxCandidate(mid, 0, P.ufrag, P.port);
              ice.selectedPair = { local: lCand, remote: rCand };
            }
            if (P.iceConnectionState === 'new') {
              P.iceConnectionState = 'checking';
              fire(P.obj, new EventC('iceconnectionstatechange'));
            }
            if (P.iceConnectionState === 'checking') {
              P.iceConnectionState = 'connected';
              fire(P.obj, new EventC('iceconnectionstatechange'));
            }
          });
        }
      }
      return;
    }
    // Wait until both peers have started gathering local candidates and at least one received a remote candidate.
    if (!P.localCandidates.length || !Q.localCandidates.length) return;
    if (!P.remoteCandidates.length && !Q.remoteCandidates.length) return;
    if (P.connecting) return;
    if (P.chain.length || Q.chain.length) {
      deferCommit(P, () => deferCommit(Q, () => task(() => tryConnect(P))));
      return;
    }
    const pRemFpOk = !pMatched.fp || (Q.cert && pMatched.fp === Q.cert.fingerprint.toUpperCase());
    const qRemFpOk = !qMatched.fp || (P.cert && qMatched.fp === P.cert.fingerprint.toUpperCase());
    const fpOk = pRemFpOk && qRemFpOk;
    const bringUp = (A, B, localFpOk) => bringUpPeer(A, B, fpOk, localFpOk);
    if (Q.connecting || Q.connected) {
      // Split-bundle peer: Q is already connected to another PeerConnection for a different m-section.
      if (Q.peer === P || (Q.extraPeers && Q.extraPeers.includes(P))) return;
      P.connecting = true;
      P.peer = Q;
      if (!Q.extraPeers) Q.extraPeers = [];
      Q.extraPeers.push(P);
      task(() => {
        bringUp(P, Q, pRemFpOk);
        syncMediaTracks(Q);
      });
      return;
    }
    P.connecting = true;
    Q.connecting = true;
    P.peer = Q;
    Q.peer = P;
    task(() => {
      bringUp(P, Q, pRemFpOk);
      if (Q.bringUpSelf) Q.bringUpSelf(P, fpOk, qRemFpOk);
      else bringUp(Q, P, qRemFpOk);
    });
  };
  const bringUpPeer = (A, B, fpOk, localFpOk = true) => {
    if (A.closed) return;
    const cg = ++A.connectGen;
    for (const [mid, t] of A.transports) {
      const ice = iceTransports.get(t.ice);
      if (ice.state === 'new' || ice.state === 'failed' || ice.state === 'disconnected') {
        ice.state = 'checking';
        fire(t.ice, new EventC('statechange'));
      }
    }
    if (A.iceConnectionState === 'new' || A.iceConnectionState === 'failed' || A.iceConnectionState === 'disconnected') {
      A.iceConnectionState = 'checking';
      fire(A.obj, new EventC('iceconnectionstatechange'));
    }
    if (A.connectionState === 'new' || A.connectionState === 'failed') {
      A.connectionState = 'connecting';
      fire(A.obj, new EventC('connectionstatechange'));
    }
    task(() => {
      if (A.closed || cg !== A.connectGen) return;
      for (const [mid, t] of A.transports) {
        const ice = iceTransports.get(t.ice);
        const dtls = dtlsTransports.get(t.dtls);
        const lCand = ice.localCandidates[0] || new RTCIceCandidate({
          candidate: `candidate:1 1 udp 2122260223 127.0.0.1 ${A.port} typ host generation 0 ufrag ${A.ufrag} network-cost 999`,
          sdpMid: mid, sdpMLineIndex: 0, usernameFragment: A.ufrag,
        });
        if (!ice.localCandidates.length) ice.localCandidates.push(lCand);
        const rType = A.remoteCandidates.length > 0 ? 'host' : 'prflx';
        const rCand = ice.remoteCandidates[0] || (rType === 'prflx'
          ? makePrflxCandidate(mid, 0, B.ufrag, B.port)
          : new RTCIceCandidate({
            candidate: `candidate:1 1 udp 2122260223 127.0.0.1 ${B.port} typ host generation 0 ufrag ${B.ufrag} network-cost 999`,
            sdpMid: mid, sdpMLineIndex: 0, usernameFragment: B.ufrag,
          }));
        if (!ice.remoteCandidates.length && rType !== 'prflx') ice.remoteCandidates.push(rCand);
        ice.selectedPair = { local: lCand, remote: rCand };
        ice.pairChanges++;
        fire(t.ice, new EventC('selectedcandidatepairchange'));
        ice.state = 'connected';
        fire(t.ice, new EventC('statechange'));
        if (!fpOk) {
          fire(t.dtls, new RTCErrorEvent('error', {
            error: rtcError(localFpOk ? 'dtls-failure' : 'fingerprint-failure', localFpOk ? 'DTLS handshake failed' : 'DTLS fingerprint mismatch'),
          }));
          dtls.state = 'failed';
          fire(t.dtls, new EventC('statechange'));
          continue;
        }
        if (dtls.state === 'new') {
          dtls.state = 'connecting';
          fire(t.dtls, new EventC('statechange'));
        }
      }
      if (!fpOk) {
        A.connecting = false;
        A.connectionState = 'failed';
        fire(A.obj, new EventC('connectionstatechange'));
        return;
      }
      if (A.iceConnectionState !== 'connected') {
        A.iceConnectionState = 'connected';
        fire(A.obj, new EventC('iceconnectionstatechange'));
      }
      task(() => {
        if (A.closed || cg !== A.connectGen) return;
        for (const [, t] of A.transports) {
          const dtls = dtlsTransports.get(t.dtls);
          if (B.cert) dtls.remoteCerts = [hexToArrayBuffer(B.cert.der)];
          if (dtls.state !== 'connected') {
            dtls.state = 'connected';
            fire(t.dtls, new EventC('statechange'));
          }
        }
        A.connecting = false;
        A.connected = true;
        A.connectedUfrag = A.ufrag;
        A.connectionState = 'connected';
        fire(A.obj, new EventC('connectionstatechange'));
        if (A.sctp) {
          const s = sctpTransports.get(A.sctp);
          if (s.state !== 'connected') {
            s.state = 'connected';
            s.maxChannels = 65535;
            fire(A.sctp, new EventC('statechange'));
          }
          openDataChannels(A);
        }
        syncMediaTracks(A);
      });
    });
  };

  // ICE has nothing to check when gathering is complete without a single local candidate (e.g. relay-only
  // without a TURN server) and the peer said it has no more candidates.
  const checkIceFailed = (P) => {
    if (P.closed || P.iceFailed || P.connected || P.connecting || P.gathering !== 'complete' || !P.remoteEnd || !P.transports.size) return;
    const hasLocal = P.localCandidates.some((c) => c.usernameFragment === P.ufrag);
    const pRem = extractRemoteCreds(P);
    const hasRemote = pRem && P.remoteCandidates.some((c) => {
      const p = parseCandidate(c.candidate, true);
      return !p || !p.ufrag || p.ufrag === pRem.ufrag;
    });
    if (hasLocal && hasRemote) return;
    if (!(P.currentLocal || P.pendingLocal) || !(P.currentRemote || P.pendingRemote)) return;
    P.iceFailed = true;
    task(() => {
      if (P.closed || P.connected || P.connecting) return;
      for (const t of P.transports.values()) {
        iceTransports.get(t.ice).state = 'failed';
        fire(t.ice, new EventC('statechange'));
      }
      P.iceConnectionState = 'failed';
      fire(P.obj, new EventC('iceconnectionstatechange'));
      if (P.closed) return;
      P.connectionState = 'failed';
      fire(P.obj, new EventC('connectionstatechange'));
    });
  };
  const gatherAfter = (P) => {
    // JSEP 3.5.2: gathering starts with the first applied local description (and again for an ICE restart).
    if (P.gathering === 'gathering') return;
    if (P.gathering === 'complete' && !P.restartedCreds) {
      for (const c of P.localCandidates) {
        if (c.usernameFragment !== P.ufrag || !c.sdpMid || !c.candidate) continue;
        if (P.pendingLocal) { P.pendingLocal.sdp = insertCandidateInSdp(P.pendingLocal.sdp, c.sdpMid, c.candidate); P.pendingLocal.obj = null; }
        if (P.currentLocal) { P.currentLocal.sdp = insertCandidateInSdp(P.currentLocal.sdp, c.sdpMid, c.candidate); P.currentLocal.obj = null; }
      }
      return;
    }
    P.restartedCreds = false;
    const gen = ++P.gatherGen;
    // Gathering runs after the promise of the operation that started it has settled (two task hops: the
    // operation's own settle task is queued right after this one).
    task(() => task(() => {
      if (P.closed || gen !== P.gatherGen) return;
      setGathering(P, 'gathering');
      task(() => {
        if (P.closed || gen !== P.gatherGen) return;
        const gatheredMids = [];
        let firstLive = null;
        for (let i = 0; i < P.mlines.length; i++) {
          const e = P.mlines[i];
          if (!e.rejected && e.mid && !firstLive) firstLive = { mid: e.mid, idx: i };
        }
        if (P.config.iceTransportPolicy !== 'relay') {
          const emittedMids = new Set();
          const emittedIce = new Set();
          for (let i = 0; i < P.mlines.length; i++) {
            const e = P.mlines[i];
            if (e.rejected || !e.mid || emittedMids.has(e.mid)) continue;
            const t = P.transports.get(e.mid) || P.transports.values().next().value;
            if (t && emittedIce.has(t.ice)) continue;
            emittedMids.add(e.mid);
            if (t) emittedIce.add(t.ice);
            gatheredMids.push({ mid: e.mid, idx: i });
            const candStr = `candidate:1 1 udp 2122260223 127.0.0.1 ${P.port} typ host generation 0 ufrag ${P.ufrag} network-cost 999`;
            const candObj = new RTCIceCandidate({ candidate: candStr, sdpMid: e.mid, sdpMLineIndex: i, usernameFragment: P.ufrag });
            P.localCandidates.push(candObj);
            if (t) iceTransports.get(t.ice).localCandidates.push(candObj);
            if (P.pendingLocal) { P.pendingLocal.sdp = insertCandidateInSdp(P.pendingLocal.sdp, e.mid, candStr); P.pendingLocal.obj = null; }
            if (P.currentLocal) { P.currentLocal.sdp = insertCandidateInSdp(P.currentLocal.sdp, e.mid, candStr); P.currentLocal.obj = null; }
            fire(P.obj, new RTCPeerConnectionIceEvent('icecandidate', { candidate: candObj }));
          }
        }
        const emptyTargets = gatheredMids.length ? gatheredMids : firstLive ? [firstLive] : [];
        if (P.config.iceServers.length > 0 && firstLive) {
          for (const srv of P.config.iceServers) {
            for (const rawUrl of srv.urls) {
              const url = /^turns:/i.test(rawUrl) && !/[?&]transport=/i.test(rawUrl)
                ? `${rawUrl}${rawUrl.includes('?') ? '&' : '?'}transport=tcp`
                : rawUrl;
              fire(P.obj, new RTCPeerConnectionIceErrorEvent('icecandidateerror', {
                address: null, port: 0, url, errorCode: 701, errorText: 'Server unreachable',
              }));
            }
          }
        }
        task(() => {
          if (P.closed || gen !== P.gatherGen) return;
          for (const m of emptyTargets) {
            const emptyCand = new RTCIceCandidate({ candidate: '', sdpMid: m.mid, sdpMLineIndex: m.idx, usernameFragment: P.ufrag });
            fire(P.obj, new RTCPeerConnectionIceEvent('icecandidate', { candidate: emptyCand }));
          }
          task(() => {
            if (P.closed || gen !== P.gatherGen) return;
            setGathering(P, 'complete');
            fire(P.obj, new RTCPeerConnectionIceEvent('icecandidate', { candidate: null }));
            tryConnect(P);
          });
        });
      });
    }));
  };

  const mlinesOf = (P, plan, old) => plan.map((e, i) => {
    const built = e.T ? { media: e.T.kind, proto: 'UDP/TLS/RTP/SAVPF', fmts: e.codecs && e.codecs.length ? [String(e.codecs[0].pt)] : ['0'] }
      : e.data ? { media: 'application', proto: 'UDP/DTLS/SCTP', fmts: ['webrtc-datachannel'] } : null;
    const was = old && old[i] && old[i].info;
    // A rejected section keeps the media, protocol and format it had; a reused slot takes its new kind.
    const info = was && (!built || built.media === was.media) ? was : built || e.info;
    return { mid: e.mid, T: e.T, data: e.data, rejected: e.rejected, info };
  });

  // Gives each section of a remote description its transceiver (JSEP 5.10 / WebRTC 4.4.1.6) and returns the
  // new m-line list; transceivers made for it go to `created`.
  const associateRemote = (P, parsed, type, created) => {
    const mlines = [];
    const used = new Set(P.mlines.map((e) => e.mid).concat(parsed.sections.map((s) => s.mid).filter((m) => m !== null)));
    // Per kind, whether a later live section receives (computed backwards once), and the live transceivers by mid.
    const laterRecv = new Array(parsed.sections.length).fill(false);
    const seenRecv = { audio: false, video: false };
    for (let i = parsed.sections.length - 1; i >= 0; i--) {
      const o = parsed.sections[i];
      laterRecv[i] = !!seenRecv[o.media];
      if ((o.media === 'audio' || o.media === 'video') && o.port !== 0 && recvOf(o.direction || 'sendrecv')) seenRecv[o.media] = true;
    }
    const byMid = new Map();
    for (const x of P.transceivers) if (x.mid !== null && !x.stopped && !byMid.has(x.mid)) byMid.set(x.mid, x);
    parsed.sections.forEach((s, i) => {
      if (s.mid === null) {
        const prev = P.mlines[i];
        s.mid = prev && prev.mid !== undefined && !prev.rejected ? prev.mid : freshMid(P, used);
        used.add(s.mid);
      }
      const rejected = s.port === 0;
      const info = { media: s.media, proto: s.proto, fmts: s.fmts.slice() };
      if (s.media === 'application') {
        mlines.push({ mid: s.mid, T: null, data: true, rejected: rejected || s.proto.indexOf('SCTP') < 0, info });
        return;
      }
      if (s.media !== 'audio' && s.media !== 'video') {
        mlines.push({ mid: s.mid, T: null, data: false, rejected: true, info });
        return;
      }
      let T = byMid.get(s.mid);
      if (type === 'answer' && !T) T = (P.mlines[i] && P.mlines[i].T) || null;
      if (!T) {
        // An unassociated transceiver of the kind, preferring one that can send what the section receives.
        // An unassociated transceiver of the kind; one that sends is kept for a section that receives.
        // JSEP 5.10: only a transceiver "added by addTrack" is reused; one from addTransceiver() is not, so a glared
        // remote offer is answered recvonly by a new transceiver rather than sendrecv by the local one.
        const free = P.transceivers.filter((x) => x.mid === null && !x.stopped && !x.stopping && !x.fromRemote && x.addedByAddTrack && x.kind === s.media && !x.currentDirectionWasSending);
        const rd = s.direction || 'sendrecv';
        const later = laterRecv[i];
        T = !rejected && ((recvOf(rd) ? free.find((x) => sendOf(x.direction)) : null) || (!later && free[0]) || (later && !recvOf(rd) ? free.find((x) => !sendOf(x.direction)) : null)) || null;
        if (!T) {
          T = makeTransceiver(P, s.media, null, [], 'recvonly', null);
          T.fromRemote = true;
          P.transceivers.push(T);
          created.push(T);
        }
        T.mid = s.mid;
      }
      mlines.push({ mid: s.mid, T, data: false, rejected, info });
    });
    return mlines;
  };
  const streamIdsOf = (s) => {
    const list = s.msids.length ? s.msids : s.ssrcMsids;
    const ids = [];
    for (const m of list) if (m.stream !== '-' && !ids.includes(m.stream)) ids.push(m.stream);
    return ids;
  };
  const hasMsid = (s) => s.msids.length > 0 || s.ssrcMsids.length > 0;
  // The MediaStream of a remote stream id, made once per connection.
  const remoteStream = (P, id) => {
    let st = P.remoteStreams.get(id);
    if (!st) {
      st = ms().makeStream(id);
      P.remoteStreams.set(id, st);
    }
    return st;
  };
  // Process a remote track addition (WebRTC 4.4.1.6): what to tell `ontrack`, and the track's streams.
  const trackChanges = (P, T, s, events) => {
    const recv = sendOf(s.direction || 'sendrecv') && s.port !== 0;
    if (!recv) {
      if (T.firedRecv) {
        dropFromStreams(T);
        ms().setTrackMuted(T.receiver.track, true);
      }
      T.firedRecv = false;
      return;
    }
    const ids = hasMsid(s) ? streamIdsOf(s) : [`default-${T.mid}`];
    const prev = T.recvStreamIds;
    const changed = !prev || prev.length !== ids.length || prev.some((x, i) => x !== ids[i]);
    if (!T.firedRecv || changed) {
      for (const st of T.recvStreams) if (!ids.includes(st.id)) ms().uaRemoveTrack(st, T.receiver.track);
      const streams = ids.map((id) => remoteStream(P, id));
      for (const st of streams) ms().uaAddTrack(st, T.receiver.track);
      T.recvStreams = streams;
      T.recvStreamIds = ids;
      events.push({ T, R: T.receiver, streams });
    }
    T.firedRecv = true;
  };

  // ---- setLocalDescription / setRemoteDescription --------------------------------------------
  const readDescription = (init, what) => {
    if (init === undefined) return null;
    if (!isObj(init)) throw new TypeErrorC(`${what}: The provided value is not of type 'RTCSessionDescriptionInit'.`);
    const rawType = init.type;
    const rawSdp = init.sdp;
    if (rawType === undefined) {
      throw new TypeErrorC(`${what}: Failed to read the 'type' property from 'RTCSessionDescriptionInit': Required member is undefined.`);
    }
    const type = toEnum(rawType, SDP_TYPES, `${what}: Failed to read the 'type' property from 'RTCSessionDescriptionInit'`);
    return { type, sdp: rawSdp === undefined ? '' : String(rawSdp) };
  };
  const sameLayout = (parsed, plan) => {
    if (parsed.sections.length !== plan.length) return false;
    return parsed.sections.every((s, i) => s.mid === plan[i].mid && (plan[i].data ? s.media === 'application' : !plan[i].T || s.media === plan[i].T.kind));
  };
  const canOffer = (P) => OFFER_STATES.includes(P.signalingState);
  const canAnswer = (P) => P.signalingState === 'have-remote-offer' || P.signalingState === 'have-local-pranswer';
  const closedWhilePending = () => new PromiseC(() => {});
  const lockTransferChannels = (P) => {
    for (const ch of P.channels) {
      const c = channels.get(ch);
      if (c) c.transferLocked = true;
    }
  };
  const applyRemoteSimulcast = (T, s, isOffer) => {
    if (T.kind !== 'video') return;
    const hasAnyExistingRid = T.sender.encodings.some((e) => e.rid !== undefined);
    if (s && s.rids && s.rids.length) {
      const validRecv = new Set(s.rids.filter((r) => r.direction === 'recv').map((r) => r.id));
      let recvRids = [];
      const seen = new Set();
      const simRecv = s.simulcast && /(?:^|\s)recv\s+(\S+)/.exec(s.simulcast);
      if (simRecv) {
        for (const streamSpec of simRecv[1].split(';')) {
          const choice = streamSpec.split(',').map((id) => id.replace(/^~/, '')).find((id) => validRecv.has(id) && !seen.has(id));
          if (choice) {
            seen.add(choice);
            recvRids.push(choice);
          }
        }
      } else {
        for (const r of s.rids) {
          if (r.direction === 'recv' && !seen.has(r.id)) {
            seen.add(r.id);
            recvRids.push(r.id);
          }
        }
      }
      if (recvRids.length) {
        if (!isOffer) T.sender.unicastFallback = false;
        if (!hasAnyExistingRid) {
          const nextEncs = recvRids.map((rid, i) => ({
            active: true, rid,
            scaleResolutionDownBy: recvRids.length > 1 ? 2 ** (recvRids.length - 1 - i) : 1,
          }));
          if (nextEncs.length) T.sender.encodings = nextEncs;
        } else if (!isOffer) {
          const recvSet = new Set(recvRids);
          const narrowed = T.sender.encodings.filter((e) => e.rid !== undefined && recvSet.has(e.rid));
          if (narrowed.length) T.sender.encodings = narrowed;
        }
        return;
      }
    }
    if (!isOffer && (!s || (!s.simulcast && (!s.rids || !s.rids.length))) && T.sender.encodings.length > 1) {
      T.sender.encodings = [O.assign({}, T.sender.encodings[0])];
      T.sender.unicastFallback = true;
    } else if (!isOffer && (!s || (!s.simulcast && (!s.rids || !s.rids.length)))) {
      T.sender.unicastFallback = true;
    }
  };
  const setLocal = (P, init) => {
    let desc = init;
    if (!desc || (desc.sdp === '' && desc.type !== 'rollback')) {
      // setLocalDescription() with no description, or one without sdp: make it (WebRTC 4.4.1.6).
      const type = desc && desc.type ? desc.type : canOffer(P) ? 'offer' : 'answer';
      if (type === 'offer') {
        if (!canOffer(P)) throw dom('Failed to execute \'setLocalDescription\' on \'RTCPeerConnection\': Cannot create an offer in this signaling state.', 'InvalidStateError');
        desc = { type, sdp: createOfferNow(P, {}).sdp };
      } else if (type === 'answer' || type === 'pranswer') {
        if (!canAnswer(P)) throw dom('Failed to execute \'setLocalDescription\' on \'RTCPeerConnection\': Cannot create an answer in this signaling state.', 'InvalidStateError');
        desc = { type, sdp: createAnswerNow(P).sdp };
      }
    }
    const type = desc.type;
    const next = nextState(P.signalingState, type, true);
    if (next === null) {
      throw dom(`Failed to set local ${type} sdp: Called in wrong state: ${P.signalingState}`, 'InvalidStateError');
    }
    if (type === 'rollback') {
      const revived = doRollback(P, true);
      deferCommit(P, () => {
        for (const t of P.transceivers) t.sender.lastReturned = null;
      });
      setSignaling(P, 'stable');
      if (P.currentLocal === null && P.gathering !== 'new') {
        P.gatherGen++;
        const g = ++P.gatherGen;
        task(() => { if (!P.closed && g === P.gatherGen) setGathering(P, 'new'); });
      }
      fire(P.obj, new EventC('signalingstatechange'));
      fireTrackEvents(P, revived);
      return undefined;
    }
    lockTransferChannels(P);
    const hadCurrentLocalBefore = !!P.currentLocal;
    const last = type === 'offer' ? P.lastOffer : P.lastAnswer;
    if (!last) throw dom(`Failed to set local ${type} sdp: no ${type} was created.`, 'InvalidModificationError');
    // Only text this connection made is accepted (allowing added a=extmap: lines), so it is compared before it is parsed.
    const stripExtmaps = (s) => s.replace(/^a=extmap:[^\r\n]*(?:\r?\n|$)/gm, '');
    if (desc.sdp.length > last.sdp.length + 4096 || stripExtmaps(stripEnd(desc.sdp)) !== stripExtmaps(last.sdp)) {
      throw dom(`Failed to set local ${type} sdp: The description does not match the last created ${type}.`, 'InvalidModificationError');
    }
    const parsed = parseSdp(desc.sdp, type, true);
    if (!sameLayout(parsed, last.plan)) {
      throw dom(`Failed to set local ${type} sdp: The description does not match the last created ${type}.`, 'InvalidModificationError');
    }
    if (type === 'offer' && !P.snap) P.snap = snapshot(P);
    const plan = last.plan;
    if (last.creds) [P.ufrag, P.pwd] = last.creds;
    P.mlines = mlinesOf(P, plan, P.mlines);
    for (const e of plan) {
      if (e.T && !e.rejected) {
        e.T.mid = e.mid;
      }
    }
    if (type === 'offer') {
      P.answerSectionCreds = null;
      const offerGroups = P.config.bundlePolicy === 'max-bundle'
        ? (bundleOf(parsed) ? [bundleOf(parsed)] : null)
        : P.config.bundlePolicy === 'balanced'
          ? balancedGroups(plan)
          : null;
      bindTransports(P, plan, offerGroups, false);
      P.pendingLocal = { type, sdp: desc.sdp, parsed, plan };
      if (last.restart) {
        P.restartedCreds = true;
        P.restartPending = false;
        P.iceFailed = false;
        P.remoteEnd = false;
        P.connectGen++;
        P.connected = false;
        P.connecting = false;
      }
    } else {
      // answer or pranswer: the negotiated directions and codecs take effect now.
      const remote = P.pendingRemote;
      bindTransports(P, plan, bundleOf(parsed) ? [bundleOf(parsed)] : null, true);
      if (P.iceRole === 'unknown') setIceRole(P, 'controlled');
      const own = parsed.sections.find((x) => x.port !== 0);
      if (own && (own.setup || parsed.session.setup)) P.dtlsRole = (own.setup || parsed.session.setup) === 'active' ? 'client' : 'server';
      for (const e of plan) {
        if (!e.T) continue;
        const T = e.T;
        if (e.rejected) {
          if (e.rejectedByPolicy) T.rejectedByPolicy = true;
          stopTransceiver(T);
          continue;
        }
        T.currentDirection = e.direction;
        if (sendOf(e.direction)) T.currentDirectionWasSending = true;
        const rs = remote && remote.parsed.sections.find((x) => x.mid === T.mid);
        const codecs = e.codecs;
        const exts = e.exts.map((x) => ({ uri: x.uri, id: x.id, direction: x.direction }));
        const reduced = !!(rs && rs.rtcpRsize);
        deferCommit(P, () => {
          T.currentCodecs = codecs;
          pruneEncodingCodecs(T);
          T.currentExts = exts;
          T.reducedSize = reduced;
          applyRemoteSimulcast(T, rs, false);
          if (type === 'answer' && !T.stopped) normalizeScalability(T);
          T.sender.lastReturned = null;
        });
      }
      if (type === 'answer') {
        if (last.fullRestart) {
          P.restartedCreds = true;
          P.restartPending = false;
          P.iceFailed = false;
          P.connectGen++;
          P.connected = false;
          P.connecting = false;
        } else if (!hadCurrentLocalBefore) {
          P.restartPending = false;
        }
        P.answerRestart = false;
        P.answerFullRestart = false;
        P.answerRestartMids = null;
        P.answerSectionCreds = null;
        P.currentLocal = { type, sdp: desc.sdp, parsed, plan };
        P.currentRemote = P.pendingRemote;
        P.pendingLocal = null;
        P.pendingRemote = null;
        P.snap = null;
        finishNegotiation(P);
        if (P.transports.size === 0 && P.peer && !P.peer.closed) {
          const Q = P.peer;
          P.peer = null;
          setTimeout(() => {
            if (Q.closed || Q.peer !== P) return;
            Q.connected = false;
            Q.connecting = false;
            Q.peer = null;
            for (const t of Q.transports.values()) {
              const ice = iceTransports.get(t.ice);
              if (ice.state === 'connected' || ice.state === 'completed') {
                ice.state = 'disconnected';
                fire(t.ice, new EventC('statechange'));
              }
            }
            if (Q.iceConnectionState === 'connected' || Q.iceConnectionState === 'completed') {
              Q.iceConnectionState = 'disconnected';
              fire(Q.obj, new EventC('iceconnectionstatechange'));
            }
          }, 15);
        }
      } else {
        P.pendingLocal = { type, sdp: desc.sdp, parsed, plan };
      }
    }
    ensureSctp(P);
    if (setSignaling(P, next)) fire(P.obj, new EventC('signalingstatechange'));
    if (plan.some((e) => !e.rejected)) gatherAfter(P);
    tryConnect(P);
    checkIceFailed(P);
    return undefined;
  };
  // After an answer is applied (either side): rejected sections and stopped transceivers go.
  const normalizeScalability = (T) => {
    if (!T || T.kind !== 'video' || !T.currentCodecs || !T.currentCodecs.length) return;
    const cname = T.currentCodecs[0].name.toLowerCase();
    if (cname === 'vp8' || cname === 'h264') {
      for (const enc of T.sender.encodings) {
        if (enc.scalabilityMode && /^L[23]/.test(enc.scalabilityMode)) {
          enc.scalabilityMode = 'L1' + enc.scalabilityMode.slice(2);
        }
      }
    }
  };
  const finishNegotiation = (P) => {
    for (const e of P.mlines) {
      if (e.T && (e.rejected || e.T.stopped)) {
        stopTransceiver(e.T);
        e.T = null;
        e.rejected = true;
      }
    }
    for (const T of P.transceivers) {
      if (T.stopping && !T.stopped && T.mid === null) stopTransceiver(T);
      else if (!T.stopped) normalizeScalability(T);
    }
    removeStopped(P);
    if (!P.mlines.some((e) => e.data && !e.rejected)) P.sctp = null;
    else ensureSctp(P);
    if (P.dtlsRole && P.sctp) {
      for (const ch of P.channels) {
        const c = channels.get(ch);
        if (c && !c.negotiated && c.id === null) c.id = allocDcId(P);
      }
    }
    if (P.mlines.length > 0 && !P.mlines.some((e) => !e.rejected)) {
      P.transports.clear();
      if (P.gathering !== 'new') {
        P.gatherGen++;
        setGathering(P, 'new');
      }
    }
  };
  // WebRTC 4.4.1.6 (set the session description): an applied description with a live data section gives the
  // connection its RTCSctpTransport, "connecting" and without any transport work, at setLocalDescription(offer)
  // on the offerer and setRemoteDescription(offer) on the answerer, not only once an answer is in.
  const ensureSctp = (P) => {
    if (!P.sctp && P.mlines.some((e) => e.data && !e.rejected)) P.sctp = new RTCSctpTransport(token, () => P.dataDtls, 65536);
  };
  // RFC 8841 6.1 / WebRTC maxMessageSize: the remote a=max-message-size N gives N, or our own send limit when 0
  // (no limit), and 65536 when the attribute is missing; never more than we can send.
  const SCTP_CAN_SEND = 262144;
  const updateSctpMax = (P, parsed) => {
    if (!P.sctp) return;
    const s = parsed.sections.find((x, i) => P.mlines[i] && P.mlines[i].data && !P.mlines[i].rejected);
    if (!s) return;
    const n = s.maxMessageSize;
    sctpTransports.get(P.sctp).max = n === null || n !== n ? MathC.min(65536, SCTP_CAN_SEND) : n === 0 ? SCTP_CAN_SEND : MathC.min(n, SCTP_CAN_SEND);
  };
  const setRemote = (P, init) => {
    const type = init.type;
    const next = nextState(P.signalingState, type, false);
    if (type === 'rollback') {
      if (next === null) throw dom('Failed to set remote rollback: Called in wrong state: ' + P.signalingState, 'InvalidStateError');
      const revived = doRollback(P, true);
      deferCommit(P, () => {
        for (const t of P.transceivers) t.sender.lastReturned = null;
      });
      setSignaling(P, 'stable');
      fire(P.obj, new EventC('signalingstatechange'));
      fireTrackEvents(P, revived);
      return undefined;
    }
    if (next === null) throw dom(`Failed to set remote ${type} sdp: Called in wrong state: ${P.signalingState}`, 'InvalidStateError');
    if (type === 'offer' && P.signalingState === 'have-local-offer') {
      const revived = doRollback(P);
      setSignaling(P, 'stable');
      fire(P.obj, new EventC('signalingstatechange'));
      fireTrackEvents(P, revived);
      return new PromiseC((resolve, reject) => {
        task(() => {
          if (P.closed) { reject(closedWhilePending()); return; }
          try {
            resolve(applyRemoteDescription(P, init, type, 'have-remote-offer'));
          } catch (e) {
            reject(e);
          }
        });
      });
    }
    return applyRemoteDescription(P, init, type, next);
  };
  const applyRemoteDescription = (P, init, type, next) => {
    const parsed = parseSdp(init.sdp, type);
    validateRemote(parsed, type);
    if (P.config.rtpHeaderEncryptionPolicy === 'require') {
      for (const s of parsed.sections) {
        if (s.media !== 'application' && s.port !== 0 && !parsed.session.cryptex && !s.cryptex) {
          throw dom('Failed to set remote description: a=cryptex is required by rtpHeaderEncryptionPolicy.', 'InvalidAccessError');
        }
      }
    }
    if (type === 'offer' && P.transceivers.length + parsed.sections.length > MAX_TRANSCEIVERS) throw dom('Too many transceivers on this peer connection.', 'NotSupportedError');
    if (type === 'answer' || type === 'pranswer') {
      const local = P.pendingLocal;
      if (parsed.sections.length !== local.plan.length) throw dom('Failed to set remote answer sdp: The answer has a different number of m-sections than the offer.', 'InvalidAccessError');
      parsed.sections.forEach((s, i) => {
        const e = local.plan[i];
        if (s.mid !== null && s.mid !== e.mid) throw dom('Failed to set remote answer sdp: The answer mid does not match the offer.', 'InvalidAccessError');
        const isData = s.media === 'application';
        if (isData !== !!e.data || (!isData && !e.rejected && e.T && s.media !== e.T.kind) || (e.rejected && e.info && s.media !== e.info.media)) {
          throw dom('Failed to set remote answer sdp: The answer media type does not match the offer.', 'InvalidAccessError');
        }
        if (s.mid === null) s.mid = e.mid;
        if (!e.rejected && !e.data && s.port !== 0) {
          const od = e.direction;
          const ad = s.direction || 'sendrecv';
          if ((sendOf(ad) && !recvOf(od)) || (recvOf(ad) && !sendOf(od))) throw dom('Failed to set remote answer sdp: The answer direction is not allowed by the offer.', 'InvalidAccessError');
          // The answer may only pick header extensions the offer made.
          const offerSec = P.pendingLocal.parsed && P.pendingLocal.parsed.sections[i];
          const offeredExts = new Set([...e.exts, ...((offerSec && offerSec.extmaps) || [])].map((o) => `${o.id} ${o.uri}`));
          for (const x of s.extmaps) if (!offeredExts.has(`${x.id} ${x.uri}`)) throw dom('Failed to set remote answer sdp: The answer has a header extension the offer did not.', 'InvalidAccessError');
        }
      });
    }
    // Header extension ids are the session's for the media kind: a changed assignment is refused (RFC 8285).
    const prevRemote = P.currentRemote;
    if (prevRemote && type === 'offer' || prevRemote && type === 'answer') {
      parsed.sections.forEach((s, i) => {
        const o = prevRemote.parsed.sections[i];
        if (!o || o.mid !== s.mid) return;
        const tr = P.transceivers.find((t) => t.mid === s.mid);
        const negotiated = tr && tr.currentExts && tr.currentExts.length ? tr.currentExts : o.extmaps;
        const before = new Map();
        for (const y of negotiated) if (!before.has(y.id)) before.set(y.id, y);
        for (const x of s.extmaps) {
          const was = before.get(x.id);
          if (was && was.uri !== x.uri) throw dom('Failed to set remote description: header extension id reassigned.', 'InvalidAccessError');
        }
      });
    }
    const events = [];
    if (type === 'offer' && !P.snap) P.snap = snapshot(P);
    lockTransferChannels(P);
    const desc = { type, sdp: init.sdp, parsed };
    if (type === 'offer') {
      P.pendingRemote = desc;
      P.mlines = associateRemote(P, parsed, type, []);
      parsed.sections.forEach((s, i) => {
        const e = P.mlines[i];
        learnPayloads(P, s);
        if (!e.T) return;
        const T = e.T;
        if (e.rejected) {
          if (T.firedRecv) dropFromStreams(T);
          T.firedRecv = false;
          stopTransceiver(T);
          return;
        }
        deferCommit(P, () => {
          applyRemoteSimulcast(T, s, true);
          T.sender.lastReturned = null;
        });
        reflectExts(T, s);
        T.sendingCryptex = P.config.rtpHeaderEncryptionPolicy !== 'disable' && !!(parsed.session.cryptex || s.cryptex);
        trackChanges(P, T, s, events);
      });
      const prev = P.currentRemote;
      const activeSecs = parsed.sections.filter((s) => s.port !== 0);
      const restartedMids = new Set();
      for (const sec of activeSecs) {
        const pf = prev && prev.parsed.sections.find((s) => s.mid === sec.mid);
        if (pf && ((sec.ufrag || parsed.session.ufrag) !== (pf.ufrag || prev.parsed.session.ufrag))) {
          restartedMids.add(sec.mid);
        }
      }
      P.answerRestartMids = restartedMids;
      P.answerRestart = restartedMids.size > 0;
      P.answerFullRestart = activeSecs.length > 0 && restartedMids.size === activeSecs.length;
      if (P.answerFullRestart) {
        P.iceFailed = false;
        P.remoteEnd = false;
        P.connectGen++;
        P.connected = false;
        P.connecting = false;
      }
    } else {
      P.pendingRemote = desc;
      const plan = P.pendingLocal.plan;
      bindTransports(P, plan, bundleOf(parsed) ? [bundleOf(parsed)] : null, true);
      if (P.iceRole === 'unknown') setIceRole(P, 'controlling');
      const theirs = parsed.sections.find((x) => x.port !== 0);
      if (theirs && (theirs.setup || parsed.session.setup)) P.dtlsRole = (theirs.setup || parsed.session.setup) === 'active' ? 'server' : 'client';
      parsed.sections.forEach((s, i) => {
        learnPayloads(P, s);
        const e = plan[i];
        if (!e.T) return;
        const T = e.T;
        if (e.rejected || s.port === 0) {
          T.rejectedByRemote = !T.stopping;
          if (T.firedRecv) dropFromStreams(T);
          T.firedRecv = false;
          stopTransceiver(T);
          P.mlines[i] = { mid: e.mid, T: null, data: e.data, rejected: true, info: P.mlines[i] && P.mlines[i].info };
          return;
        }
        const ad = s.direction || 'sendrecv';
        T.currentDirection = reverseDir(ad);
        if (sendOf(T.currentDirection)) T.currentDirectionWasSending = true;
        const knownCaps = usable(T.kind, codecsOf(T.kind), T.currentDirection).filter((c) => c.mimeType.toLowerCase() !== 'video/rtx').map((c) => capToCodec(T.kind, c));
        const keptPts = new Set();
        for (const c of s.codecs) {
          if (c.name.toLowerCase() !== 'rtx' && knownCaps.some((kc) => compatibleCodec(c, kc))) {
            keptPts.add(String(c.pt));
          }
        }
        for (const c of s.codecs) {
          if (c.name.toLowerCase() === 'rtx' && c.fmtp) {
            const m = /apt=(\d+)/.exec(c.fmtp);
            if (m && keptPts.has(m[1])) keptPts.add(String(c.pt));
          }
        }
        const nextCodecs = s.codecs.filter((c) => keptPts.has(String(c.pt))).map((c) => ({ name: c.name, clock: c.clock, channels: c.channels, fmtp: c.fmtp, pt: c.pt, fb: c.fb }));
        const nextExts = s.extmaps.map((x) => ({ uri: x.uri, id: x.id, direction: x.direction }));
        const nextReduced = s.rtcpRsize;
        deferCommit(P, () => {
          T.currentCodecs = nextCodecs;
          pruneEncodingCodecs(T);
          T.currentExts = nextExts;
          T.reducedSize = nextReduced;
          applyRemoteSimulcast(T, s, false);
          if (type === 'answer' && !T.stopped) normalizeScalability(T);
          T.sender.lastReturned = null;
        });
        reflectExts(T, s);
        T.sendingCryptex = P.config.rtpHeaderEncryptionPolicy !== 'disable' && !!(parsed.session.cryptex || s.cryptex);
        trackChanges(P, T, s, events);
      });
      if (type === 'answer') {
        P.currentRemote = desc;
        P.currentLocal = P.pendingLocal;
        P.pendingLocal = null;
        P.pendingRemote = null;
        P.snap = null;
        finishNegotiation(P);
      }
    }
    ensureSctp(P);
    updateSctpMax(P, parsed);
    extractSdpCandidates(P, parsed);
    if (parsed.sections.some((s) => s.port !== 0) && parsed.sections.every((s) => s.port === 0 || s.endOfCandidates)) P.remoteEnd = true;
    P.canTrickle = parsed.session.iceLite ? false : parsed.session.iceOptions ? parsed.session.iceOptions.includes('trickle')
      : parsed.sections.some((s) => s.iceOptions && s.iceOptions.includes('trickle'));
    if (setSignaling(P, next)) fire(P.obj, new EventC('signalingstatechange'));
    tryConnect(P);
    checkIceFailed(P);
    fireTrackEvents(P, events);
    // Legacy: `addstream` once for each stream a track event announced first.
    for (const ev of events) {
      for (const st of ev.streams) {
        if (P.closed || P.announcedStreams.has(st)) continue;
        P.announcedStreams.add(st);
        fire(P.obj, new MediaStreamEvent('addstream', { stream: st }));
      }
    }
    return undefined;
  };

  // createOffer / createAnswer bodies shared with setLocalDescription().
  const createOfferNow = (P, options) => {
    ensureIdentity(P);
    const restart = !!(options && options.iceRestart) || P.restartPending;
    if (restart && P.currentLocal && !(P.lastOffer && P.lastOffer.restart && P.lastOffer.base === P.currentLocal)) {
      // New ICE credentials (JSEP 5.2.2): kept as the connection's once the offer is set.
    }
    let creds = null;
    if (restart) creds = [randomToken(8), randomToken(24)];
    const saved = [P.ufrag, P.pwd];
    if (creds) [P.ufrag, P.pwd] = creds;
    let made;
    try {
      made = buildOffer(P, options);
    } finally {
      if (creds) [P.ufrag, P.pwd] = saved;
    }
    const entry = { plan: made.plan, sdp: made.sdp, restart: !!creds, creds, base: P.currentLocal };
    P.lastOffer = entry;
    return made;
  };
  const createAnswerNow = (P) => {
    ensureIdentity(P);
    let creds = null;
    const savedCreds = P.answerSectionCreds;
    const savedPair = [P.ufrag, P.pwd];
    if (P.answerFullRestart) {
      creds = [randomToken(8), randomToken(24)];
      [P.ufrag, P.pwd] = creds;
      P.answerSectionCreds = null;
    } else if (P.answerRestart && P.answerRestartMids && P.answerRestartMids.size) {
      const m = new Map();
      const fresh = [randomToken(8), randomToken(24)];
      for (const mid of P.answerRestartMids) m.set(mid, fresh);
      P.answerSectionCreds = m;
    }
    let made;
    try {
      made = buildAnswer(P);
    } finally {
      if (creds) [P.ufrag, P.pwd] = savedPair;
      P.answerSectionCreds = savedCreds;
    }
    P.lastAnswer = { plan: made.plan, sdp: made.sdp, creds, fullRestart: !!P.answerFullRestart };
    return made;
  };

  const OFFER_STATES = ['stable', 'have-local-offer', 'have-remote-pranswer'];
  // Bounds per realm and per connection (everything below is walked per operation).
  const MAX_PEER_CONNECTIONS = 500;
  const MAX_TRANSCEIVERS = 1024;
  const MAX_CHANNELS = 65534;
  const MAX_TONES = 4096;
  let livePcs = 0;
  // A connection counts until it is closed or collected, once: `state.counted` is the one place that says so. The
  // registry is the realm's pristine one (`native.primitives`, taken before any page script ran): this module is made
  // on first use, and a `FinalizationRegistry` the page had replaced by then would receive both the callback below and
  // each live connection's state, which is all it takes to free a slot while the connection lives.
  const prim = native.primitives;
  const releasePc = (state) => {
    if (state.counted === true) {
      state.counted = false;
      if (livePcs > 0) livePcs--;
      if (native.noteRtc) native.noteRtc(-1);
    }
  };
  const pcGone = prim.newRegistry ? prim.newRegistry(releasePc) : null;
  const descObj = (d) => (d ? d.obj || (d.obj = makeDesc(d.type, d.sdp)) : null);
  const pendingOrCurrent = (a, b) => descObj(a || b);
  // ---- Statistics: what exists without a transport (WebRTC Statistics 8) ---------------------------
  const reports = new WeakMap();
  class RTCStatsReport {
    constructor(...args) {
      const [t, map] = args;
      if (t !== token) throw illegal('RTCStatsReport');
      reports.set(this, map);
    }
    get size() { return repOf(this, 'size').size; }
    get(k) { return repOf(this, 'get').get(String(k)); }
    has(k) { return repOf(this, 'has').has(String(k)); }
    keys() { return repOf(this, 'keys').keys(); }
    values() { return repOf(this, 'values').values(); }
    entries() { return repOf(this, 'entries').entries(); }
    forEach(cb, thisArg = undefined) {
      const m = repOf(this, 'forEach');
      if (typeof cb !== 'function') throw new TypeErrorC("Failed to execute 'forEach' on 'RTCStatsReport': The callback provided as parameter 1 is not a function.");
      for (const [k, v] of m) cb.call(thisArg, v, k, this);
    }
    [Symbol.iterator]() { return repOf(this, 'entries').entries(); }
  }
  const repOf = (o, what) => {
    const i = reports.get(o);
    if (!i) throw invocation(what, 'RTCStatsReport');
    return i;
  };
  idl(RTCStatsReport, 'RTCStatsReport');
  O.defineProperty(RTCStatsReport.prototype, Symbol.iterator, {
    configurable: true,
    writable: true,
    value: RTCStatsReport.prototype.entries,
  });
  // The report is made in a task, not a microtask: a page polling getStats() in a loop must not starve the
  // event loop (the stats are as of that task).
  const queuedStats = (make) => new PromiseC((resolve, reject) => {
    task(() => {
      try {
        resolve(make());
      } catch (e) {
        reject(e);
      }
    });
  });
  const base64 = (hex) => {
    try { return btoa(String.fromCharCode(...fromHex(hex))); } catch (_) { return ''; }
  };
  // `scope`: null for the whole connection, else a transceiver's {sender|receiver} selection.
  const gatherStats = (P, T, snapStopping = false) => {
    const ts = performance.timeOrigin + performance.now();
    const m = new Map();
    const put = (o) => m.set(o.id, o);
    const cert = P.cert;
    const certId = cert ? 'CF' + cert.fingerprint.replace(/:/g, '') : null;
    if (cert && P.transports.size > 0) put({ id: certId, timestamp: ts, type: 'certificate', fingerprint: cert.fingerprint, fingerprintAlgorithm: 'sha-256', base64Certificate: base64(cert.der) });
    const peerCert = P.peer && P.peer.cert;
    const peerCertId = peerCert ? 'CF' + peerCert.fingerprint.replace(/:/g, '') : null;
    if (peerCert && P.connected) put({ id: peerCertId, timestamp: ts, type: 'certificate', fingerprint: peerCert.fingerprint, fingerprintAlgorithm: 'sha-256', base64Certificate: base64(peerCert.der) });
    const dtlsToTid = new Map();
    for (const [mid, t] of P.transports) {
      const ice = iceTransports.get(t.ice);
      const dtls = dtlsTransports.get(t.dtls);
      const tid = 'T' + mid;
      dtlsToTid.set(t.dtls, tid);
      if (T && T.dtls !== t.dtls) continue;
      let pairId = null;
      if (ice.selectedPair) {
        const lcId = 'I' + mid + '_L';
        const rcId = 'I' + mid + '_R';
        pairId = 'CP' + mid;
        const l = ice.selectedPair.local;
        const r = ice.selectedPair.remote;
        put({
          id: lcId, timestamp: ts, type: 'local-candidate', transportId: tid,
          foundation: l.foundation || '1',
          address: l.address || '127.0.0.1', ip: l.address || '127.0.0.1', port: l.port || P.port,
          protocol: l.protocol || 'udp', candidateType: l.type || 'host', priority: l.priority || 2122260223,
          usernameFragment: l.usernameFragment || P.ufrag,
        });
        if (ice.gathering === 'complete') {
          put({
            id: lcId + '_tcp', timestamp: ts, type: 'local-candidate', transportId: tid,
            foundation: '2',
            address: l.address || '127.0.0.1', ip: l.address || '127.0.0.1', port: (l.port || P.port) + 1,
            protocol: 'tcp', candidateType: 'host', priority: 1518280447,
            tcpType: 'passive',
            usernameFragment: l.usernameFragment || P.ufrag,
          });
        }
        const hasRemDesc = !!(P.currentRemote || P.pendingRemote);
        const knownRemAddr = r.address || '127.0.0.1';
        const remExposed = r.type !== 'prflx' || P.remoteCandidates.some((x) => String(x.candidate || '').includes(knownRemAddr));
        const rAddr = remExposed ? knownRemAddr : null;
        const rcStat = {
          id: rcId, timestamp: ts, type: 'remote-candidate', transportId: tid,
          foundation: r.foundation || '1',
          address: rAddr, ip: rAddr, port: r.port || (P.peer ? P.peer.port : (P.prflxPeer ? P.prflxPeer.port : 50000)),
          protocol: r.protocol || 'udp', candidateType: r.type || 'host', priority: r.priority || 2122260223,
        };
        if (hasRemDesc) {
          const u = r.usernameFragment || (P.peer ? P.peer.ufrag : (P.prflxPeer ? P.prflxPeer.ufrag : ''));
          if (u) rcStat.usernameFragment = u;
        }
        put(rcStat);
        put({
          id: pairId, timestamp: ts, type: 'candidate-pair', transportId: tid,
          localCandidateId: lcId, remoteCandidateId: rcId, state: 'succeeded', nominated: true, writable: true,
          bytesSent: t.bytesSent || 0, bytesReceived: t.bytesReceived || 0,
          packetsSent: t.packetsSent || 0, packetsReceived: t.packetsReceived || 0,
          lastPacketSentTimestamp: ts, lastPacketReceivedTimestamp: ts,
          availableOutgoingBitrate: 300000,
          currentRoundTripTime: 0.001, totalRoundTripTime: 0.001,
          responsesReceived: 1, requestsSent: 1, requestsReceived: 1, responsesSent: 1, consentRequestsSent: 1,
          packetsDiscardedOnSend: 0, bytesDiscardedOnSend: 0,
        });
      }
      const o = {
        id: tid, timestamp: ts, type: 'transport',
        bytesSent: t.bytesSent || 0, bytesReceived: t.bytesReceived || 0,
        packetsSent: t.packetsSent || 0, packetsReceived: t.packetsReceived || 0,
        ccfbMessagesSent: 0, ccfbMessagesReceived: 0,
        iceRole: ice.role !== 'unknown' ? ice.role : (P.pendingLocal && P.pendingLocal.type === 'offer' ? 'controlling' : P.pendingRemote && P.pendingRemote.type === 'offer' ? 'controlled' : 'unknown'), iceLocalUsernameFragment: P.ufrag, dtlsState: dtls.state, iceState: ice.state,
        selectedCandidatePairChanges: ice.pairChanges || 0, dtlsRole: P.dtlsRole,
      };
      if (certId) o.localCertificateId = certId;
      if (peerCertId && dtls.state === 'connected') o.remoteCertificateId = peerCertId;
      if (pairId) o.selectedCandidatePairId = pairId;
      if (dtls.state === 'connected') {
        o.tlsVersion = '0304';
        o.dtlsCipher = 'TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256';
        o.srtpCipher = 'SRTP_AEAD_AES_128_GCM';
      }
      put(o);
    }
    const isCapturing = () => {
      for (const peer of loopbackPeers) {
        for (const tr of peer.transceivers) {
          const t = tr.sender.track;
          if (t && t.readyState === 'live' && t.getSettings && t.getSettings().deviceId) return true;
        }
      }
      return false;
    };
    const capturing = isCapturing();
    const list = T ? [T] : P.transceivers;
    for (const tr of list) {
      if (T ? snapStopping : tr.stopped) continue;
      const msId = 'MS' + (tr.mid !== null ? tr.mid : tr.seq);
      if (tr.sender.track) {
        const tsSet = tr.sender.track.getSettings ? tr.sender.track.getSettings() : {};
        const msObj = { id: msId, timestamp: ts, type: 'media-source', trackIdentifier: tr.sender.track.id, kind: tr.kind };
        if (tr.kind === 'video') { msObj.width = tsSet.width || 640; msObj.height = tsSet.height || 480; msObj.frames = 10; msObj.framesPerSecond = 30; }
        else { msObj.audioLevel = 0.05; msObj.totalAudioEnergy = 0.01; msObj.totalSamplesDuration = 0.2; }
        put(msObj);
      }
      if (!tr.mid || (T ? snapStopping : tr.stopping)) continue;
      const tid = dtlsToTid.get(tr.dtls) || ('T' + tr.mid);
      let codecId = null;
      let codecObj = null;
      let codecReferenced = false;
      if (tr.currentCodecs && tr.currentCodecs.length) {
        const c = tr.currentCodecs[0];
        codecId = 'C' + tr.mid + '_' + c.pt;
        const co = { id: codecId, timestamp: ts, type: 'codec', payloadType: c.pt, transportId: tid, mimeType: tr.kind + '/' + c.name, clockRate: c.clock };
        if (c.channels) co.channels = c.channels;
        if (c.fmtp) co.sdpFmtpLine = c.fmtp;
        codecObj = co;
      }
      if (tr.currentDirection === 'sendrecv' || tr.currentDirection === 'sendonly') {
        const encs = tr.sender.encodings || [{ active: true }];
        if (!tr.sender.ssrcs || tr.sender.ssrcs.length !== encs.length) {
          tr.sender.ssrcs = encs.map(() => nextSsrc++);
          tr.sender.encStats = encs.map(() => ({ packets: 0, bytes: 0, frames: 0, keyFrames: 0 }));
        }
        for (let i = 0; i < encs.length; i++) {
          const ssrc = tr.sender.ssrcs[i];
          const st = tr.sender.encStats[i] || { packets: 0, bytes: 0, frames: 0, keyFrames: 0 };
          const outId = 'OT' + tr.mid + '_' + i;
          const remInId = 'RI' + tr.mid + '_' + i;
          const outObj = {
            id: outId, timestamp: ts, type: 'outbound-rtp', ssrc, kind: tr.kind, mediaType: tr.kind,
            mid: tr.mid, transportId: tid,
            packetsSent: st.packets, bytesSent: st.bytes, active: encs[i].active !== false,
            nackCount: 0, headerBytesSent: st.packets * 12,
            retransmittedPacketsSent: 0, retransmittedBytesSent: 0, rtxSsrc: ssrc + 1000000,
            targetBitrate: 300000, packetsSentWithEct1: 0,
          };
          if (tr.sender.track) outObj.mediaSourceId = msId;
          if (P.connected) outObj.remoteId = remInId;
          if (tr.kind === 'video') outObj.encodingIndex = i;
          let encCodecId = codecId;
          if (encs[i].codec && tr.currentCodecs && tr.currentCodecs.length) {
            const mc = tr.currentCodecs.find((c) => codecMatches(tr.kind, encs[i].codec, c));
            if (mc) {
              encCodecId = 'C' + tr.mid + '_' + mc.pt;
              if (!m.has(encCodecId)) {
                const co = { id: encCodecId, timestamp: ts, type: 'codec', payloadType: mc.pt, transportId: tid, mimeType: tr.kind + '/' + mc.name, clockRate: mc.clock };
                if (mc.channels) co.channels = mc.channels;
                if (mc.fmtp) co.sdpFmtpLine = mc.fmtp;
                put(co);
              }
            }
          }
          if (encCodecId) { outObj.codecId = encCodecId; if (encCodecId === codecId) codecReferenced = true; }
          if (encs[i].rid !== undefined) outObj.rid = encs[i].rid;
          outObj.scalabilityMode = encs[i].scalabilityMode || 'L1T1';
          if (tr.kind === 'video') {
            outObj.framesEncoded = st.frames;
            outObj.framesSent = st.frames;
            outObj.keyFramesEncoded = st.keyFrames;
            outObj.framesPerSecond = st.frames > 0 ? 30 : 0;
            outObj.hugeFramesSent = 0;
            outObj.qpSum = st.frames * 20;
            outObj.totalEncodeTime = st.frames * 0.005;
            outObj.totalPacketSendDelay = 0.001;
            outObj.qualityLimitationReason = 'none';
            outObj.qualityLimitationDurations = { none: 0.1, cpu: 0, bandwidth: 0, other: 0 };
            outObj.qualityLimitationResolutionChanges = 0;
            outObj.firCount = 0;
            outObj.pliCount = 0;
            if (capturing) {
              outObj.powerEfficientEncoder = false;
              outObj.encoderImplementation = 'libvpx';
            }
            if (capturing && P.connected && (st.frames > 0 || tr.sender.track)) {
              const fc = MathC.max(1, st.frames);
              outObj.psnrMeasurements = fc;
              outObj.psnrSum = { y: 40.0 * fc, u: 42.0 * fc, v: 42.0 * fc };
            }
            const tsSet = tr.sender.track && tr.sender.track.getSettings ? tr.sender.track.getSettings() : {};
            const [fw, fh] = scaledDims(tsSet.width || 640, tsSet.height || 480, encs[i], (tr.currentCodecs && tr.currentCodecs[0]) || null, tr.sender.degradation);
            outObj.frameWidth = fw;
            outObj.frameHeight = fh;
          }
          put(outObj);
          if (P.connected) {
            const remIn = {
              id: remInId, timestamp: ts, type: 'remote-inbound-rtp', ssrc, kind: tr.kind,
              transportId: tid, localId: outId, packetsLost: 0, jitter: 0, roundTripTime: 0.001,
              totalRoundTripTime: 0.001, fractionLost: 0, roundTripTimeMeasurements: 1,
              packetsWithBleachedEct1Marking: 0, packetsReceived: st.packets,
              packetsReceivedWithEct1: 0, packetsReceivedWithCe: 0,
              packetsReportedAsLost: 0, packetsReportedAsLostButRecovered: 0,
            };
            if (codecId) remIn.codecId = codecId;
            put(remIn);
          }
        }
      }
      const recvDir = tr.currentDirection || tr.direction;
      if (P.connected && (recvDir === 'sendrecv' || recvDir === 'recvonly') && tr.receiver.inStats && tr.receiver.inStats.packets > 0) {
        const st = tr.receiver.inStats;
        const inId = 'IT' + tr.mid;
        const remOutId = 'RO' + tr.mid;
        const jbTarget = (tr.receiver.jitterBufferTarget !== null && tr.receiver.jitterBufferTarget !== undefined ? tr.receiver.jitterBufferTarget : 20) / 1000;
        const jbEmitted = st.jbEmitted || MathC.max(1, st.packets);
        const jbDelay = st.jbDelay || (jbEmitted * jbTarget);
        const inObj = {
          id: inId, timestamp: ts, type: 'inbound-rtp', ssrc: st.ssrc, kind: tr.kind, mediaType: tr.kind,
          mid: tr.mid, transportId: tid, trackIdentifier: tr.receiver.track.id, remoteId: remOutId,
          packetsReceived: st.packets, bytesReceived: st.bytes, packetsLost: 0, packetsDiscarded: 0,
          jitter: 0, nackCount: 0,
          jitterBufferDelay: jbDelay,
          jitterBufferEmittedCount: jbEmitted,
          jitterBufferTargetDelay: jbDelay,
          jitterBufferMinimumDelay: jbDelay,
          lastPacketReceivedTimestamp: ts,
          headerBytesReceived: st.packets * 12,
          retransmittedPacketsReceived: 0, retransmittedBytesReceived: 0, rtxSsrc: st.ssrc + 1000000,
          packetsReceivedWithEct1: 0, packetsReceivedWithCe: 0,
          packetsReportedAsLost: 0, packetsReportedAsLostButRecovered: 0,
          totalProcessingDelay: 0.001, estimatedPlayoutTimestamp: ts,
        };
        if (codecId) { inObj.codecId = codecId; codecReferenced = true; }
        if (tr.kind === 'video') {
          inObj.framesDecoded = st.frames;
          inObj.framesReceived = st.frames;
          inObj.framesRendered = st.frames;
          inObj.framesDropped = 0;
          inObj.keyFramesDecoded = st.keyFrames;
          inObj.framesPerSecond = st.frames > 0 ? 30 : 0;
          inObj.qpSum = st.frames * 20;
          inObj.totalDecodeTime = st.frames * 0.003;
          inObj.totalInterFrameDelay = st.frames * 0.033;
          inObj.totalSquaredInterFrameDelay = st.frames * 0.033 * 0.033;
          inObj.pauseCount = 0;
          inObj.totalPausesDuration = 0;
          inObj.freezeCount = 0;
          inObj.totalFreezesDuration = 0;
          inObj.fecPacketsReceived = 0;
          inObj.fecPacketsDiscarded = 0;
          inObj.firCount = 0;
          inObj.pliCount = 0;
          inObj.framesAssembledFromMultiplePackets = st.frames;
          inObj.totalAssemblyTime = st.frames * 0.001;
          if (capturing) {
            inObj.powerEfficientDecoder = false;
            inObj.decoderImplementation = 'libvpx';
          }
          if (st.frames > 0 && tr.currentExts && tr.currentExts.some((x) => x.uri === CORRUPTION_DETECTION_URI)) {
            inObj.totalCorruptionProbability = 0;
            inObj.totalSquaredCorruptionProbability = 0;
            inObj.corruptionMeasurements = st.frames;
          }
          const rs = tr.receiver.source && tr.receiver.source.settings ? tr.receiver.source.settings() : {};
          inObj.frameWidth = st.width || rs.width || 640;
          inObj.frameHeight = st.height || rs.height || 480;
        } else {
          const sampleDur = st.samplesDuration || 0.04;
          const samples = MathC.max(960, MathC.floor(sampleDur * 48000));
          inObj.audioLevel = 0.05;
          inObj.totalAudioEnergy = st.audioEnergy || 0.001;
          inObj.totalSamplesDuration = sampleDur;
          inObj.totalSamplesReceived = samples;
          inObj.concealedSamples = 0;
          inObj.silentConcealedSamples = 0;
          inObj.concealmentEvents = 0;
          inObj.insertedSamplesForDeceleration = 0;
          inObj.removedSamplesForAcceleration = 0;
          const playId = 'AP' + tr.mid;
          inObj.playoutId = playId;
          put({
            id: playId, timestamp: ts, type: 'media-playout', kind: 'audio',
            synthesizedSamplesDuration: 0, synthesizedSamplesEvents: 0,
            totalSamplesDuration: sampleDur,
            totalPlayoutDelay: 0.01, totalSamplesCount: samples,
          });
        }
        put(inObj);
        const remOut = {
          id: remOutId, timestamp: ts, type: 'remote-outbound-rtp', ssrc: st.ssrc, kind: tr.kind,
          transportId: tid, localId: inId, packetsSent: st.packets, bytesSent: st.bytes, remoteTimestamp: ts,
          reportsSent: 1, roundTripTime: 0.001, totalRoundTripTime: 0.001, roundTripTimeMeasurements: 1,
        };
        if (codecId) remOut.codecId = codecId;
        put(remOut);
      }
      if (codecObj && codecReferenced) put(codecObj);
    }
    if (!T) {
      for (const ch of P.channels) {
        const c = channels.get(ch);
        if (!c) continue;
        const dcStat = {
          id: 'D' + (c.id !== null ? c.id : c.label), timestamp: ts, type: 'data-channel',
          label: c.label, protocol: c.protocol,
          state: c.state, messagesSent: c.messagesSent, bytesSent: c.bytesSent,
          messagesReceived: c.messagesReceived, bytesReceived: c.bytesReceived,
        };
        if (c.id !== null) dcStat.dataChannelIdentifier = c.id;
        put(dcStat);
      }
      put({ id: 'P', timestamp: ts, type: 'peer-connection', dataChannelsOpened: P.dcOpened, dataChannelsClosed: P.dcClosed });
    }
    return new RTCStatsReport(token, m);
  };
  class RTCPeerConnection extends EventTargetC {
    constructor(configuration = {}) {
      super();
      const config = readConfiguration(configuration, "Failed to construct 'RTCPeerConnection'", null);
      if (native.noteRtc) native.noteRtc(1);
      const blockedByAllowlist = native.checkWebRtcAllowlist();
      if (blockedByAllowlist) config.iceServers = [];
      if (livePcs >= MAX_PEER_CONNECTIONS) throw dom("Failed to construct 'RTCPeerConnection': too many peer connections in this page.", 'OperationError');
      livePcs++;
      const gcState = { counted: true };
      if (pcGone) prim.register(pcGone, this, gcState);
      const P = {
        obj: this, config, blockedByAllowlist, closed: false, signalingState: 'stable', iceConnectionState: 'new', connectionState: 'new', gathering: 'new',
        gcState, transceivers: [], channels: new Set(), channelIds: new Set(), remoteStreams: new Map(), pendingLocal: null, pendingRemote: null, currentLocal: null, currentRemote: null,
        lastOffer: null, lastAnswer: null, chain: [], nnFlag: false, nnAfterChain: false, ufrag: null, pwd: null, cert: null, certs: null, ptMap: new Map(),
        ptUsed: new Map(), mlines: [], seq: 1, dataSeq: config.alwaysNegotiateDataChannels ? 0 : null, midCounter: 0, sctp: null, snap: null, canTrickle: null,
        cname: randomToken(16), sessId: String(parseInt(randomHex(6), 16) + 2 ** 40), sessVer: 2, gatherGen: 0, restartPending: false,
        restartedCreds: false, remoteMids: null, recyclable: null, remoteCandidates: [], announcedStreams: new WeakSet(), transports: new Map(), iceFailed: false, remoteEnd: false, dataDtls: null, answerRestart: false, dcClosed: 0, dcOpened: 0, dcNextEven: 0, dcNextOdd: 1, iceRole: 'unknown', dtlsRole: 'unknown',
        port: nextLoopbackPort++, peer: null, localCandidates: [], connected: false, connecting: false, connectGen: 0, mediaTimer: null,
      };
      P.remoteMids = () => remoteMidsOf(P);
      P.recyclable = (i) => recyclable(P, i);
      P.bringUpSelf = (B, fpOk, localFpOk = true) => bringUpPeer(P, B, fpOk, localFpOk);
      P.syncMediaSelf = () => syncMediaTracks(P);
      if (!blockedByAllowlist) loopbackPeers.add(P);
      pcs.set(this, P);
    }
    get localDescription() { const P = getPc(this, 'localDescription'); return pendingOrCurrent(P.pendingLocal, P.currentLocal); }
    get currentLocalDescription() { return descObj(getPc(this, 'currentLocalDescription').currentLocal); }
    get pendingLocalDescription() { return descObj(getPc(this, 'pendingLocalDescription').pendingLocal); }
    get remoteDescription() { const P = getPc(this, 'remoteDescription'); return pendingOrCurrent(P.pendingRemote, P.currentRemote); }
    get currentRemoteDescription() { return descObj(getPc(this, 'currentRemoteDescription').currentRemote); }
    get pendingRemoteDescription() { return descObj(getPc(this, 'pendingRemoteDescription').pendingRemote); }
    get signalingState() { return getPc(this, 'signalingState').signalingState; }
    get iceGatheringState() { return getPc(this, 'iceGatheringState').gathering; }
    get iceConnectionState() { return getPc(this, 'iceConnectionState').iceConnectionState; }
    get connectionState() { return getPc(this, 'connectionState').connectionState; }
    get canTrickleIceCandidates() { return getPc(this, 'canTrickleIceCandidates').canTrickle; }
    get sctp() { return getPc(this, 'sctp').sctp; }
    get peerIdentity() {
      const P = pcs.get(this);
      if (!P) return PromiseC.reject(invocation('peerIdentity', 'RTCPeerConnection'));
      if (!P.peerIdentityPromise) P.peerIdentityPromise = new PromiseC(() => {});
      return P.peerIdentityPromise;
    }
    get idpLoginUrl() { getPc(this, 'idpLoginUrl'); return null; }
    get idpErrorInfo() { getPc(this, 'idpErrorInfo'); return null; }
    setIdentityProvider(provider, options = undefined) {
      const P = getPc(this, 'setIdentityProvider');
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'setIdentityProvider' on 'RTCPeerConnection': 1 argument required, but only 0 present.");
      P.idp = { provider: String(provider), options: toDict(options, "Failed to execute 'setIdentityProvider' on 'RTCPeerConnection'") };
    }
    getIdentityAssertion() {
      const P = pcs.get(this);
      if (!P) return PromiseC.reject(invocation('getIdentityAssertion', 'RTCPeerConnection'));
      if (P.closed) return PromiseC.reject(closedError());
      return PromiseC.resolve('');
    }

    createOffer(options = undefined) {
      const legacy = typeof options === 'function';
      const okCb = legacy ? options : null;
      const errCb = legacy ? arguments[1] : null;
      if (legacy) options = arguments[2];
      const wrap = (p) => {
        if (!legacy) return p;
        p.then((v) => { okCb(v); }, (e) => { if (typeof errCb === 'function') errCb(e); });
        return PromiseC.resolve(undefined);
      };
      let P;
      try {
        P = getPc(this, 'createOffer');
        options = toDict(options, "Failed to execute 'createOffer' on 'RTCPeerConnection'");
      } catch (e) {
        return wrap(PromiseC.reject(e));
      }
      if (P.closed) return wrap(PromiseC.reject(closedError()));
      if (!P.chain.length && !OFFER_STATES.includes(P.signalingState)) {
        return wrap(PromiseC.reject(dom(`Failed to execute 'createOffer' on 'RTCPeerConnection': The RTCPeerConnection's signalingState is '${P.signalingState}'.`, 'InvalidStateError')));
      }
      return wrap(enqueue(P, () => {
        if (P.closed) return closedWhilePending();
        if (!OFFER_STATES.includes(P.signalingState)) throw dom(`Failed to execute 'createOffer' on 'RTCPeerConnection': The RTCPeerConnection's signalingState is '${P.signalingState}'.`, 'InvalidStateError');
        // Legacy offerToReceiveAudio/Video: a receive-only transceiver if nothing receives that kind.
        for (const kind of ['audio', 'video']) {
          const o = options['offerToReceive' + (kind === 'audio' ? 'Audio' : 'Video')];
          if (o === undefined) continue;
          const has = P.transceivers.some((T) => !T.stopped && !T.stopping && T.kind === kind && recvOf(T.direction));
          if (o && !has) {
            const exist = P.transceivers.find((T) => !T.stopped && !T.stopping && T.kind === kind && T.direction === 'sendonly' && T.mid === null);
            if (exist) exist.direction = 'sendrecv';
            else {
              const T = makeTransceiver(P, kind, null, [], 'recvonly', null);
              P.transceivers.push(T);
            }
          } else if (!o) {
            for (const T of P.transceivers) if (T.kind === kind && !T.stopped && T.direction === 'sendrecv') T.direction = 'sendonly';
            for (const T of P.transceivers) if (T.kind === kind && !T.stopped && T.direction === 'recvonly') T.direction = 'inactive';
          }
        }
        const made = createOfferNow(P, options);
        return { type: 'offer', sdp: made.sdp };
      }));
    }
    createAnswer(options = undefined) {
      const legacy = typeof options === 'function';
      const okCb = legacy ? options : null;
      const errCb = legacy ? arguments[1] : null;
      if (legacy) options = undefined;
      const wrap = (p) => {
        if (!legacy) return p;
        p.then((v) => { okCb(v); }, (e) => { if (typeof errCb === 'function') errCb(e); });
        return PromiseC.resolve(undefined);
      };
      let P;
      try {
        P = getPc(this, 'createAnswer');
        toDict(options, "Failed to execute 'createAnswer' on 'RTCPeerConnection'");
      } catch (e) {
        return wrap(PromiseC.reject(e));
      }
      if (P.closed) return wrap(PromiseC.reject(closedError()));
      if (!P.chain.length && P.signalingState !== 'have-remote-offer' && P.signalingState !== 'have-local-pranswer') {
        return wrap(PromiseC.reject(dom(`Failed to execute 'createAnswer' on 'RTCPeerConnection': The RTCPeerConnection's signalingState is '${P.signalingState}'.`, 'InvalidStateError')));
      }
      return wrap(enqueue(P, () => {
        if (P.closed) return closedWhilePending();
        if (P.signalingState !== 'have-remote-offer' && P.signalingState !== 'have-local-pranswer') {
          throw dom(`Failed to execute 'createAnswer' on 'RTCPeerConnection': The RTCPeerConnection's signalingState is '${P.signalingState}'.`, 'InvalidStateError');
        }
        const made = createAnswerNow(P);
        return { type: 'answer', sdp: made.sdp };
      }));
    }
    setLocalDescription(description = undefined) {
      const legacy = arguments.length >= 2 && typeof arguments[1] === 'function';
      const okCb = legacy ? arguments[1] : null;
      const errCb = legacy ? arguments[2] : null;
      const wrap = (p) => {
        if (!legacy) return p;
        p.then(() => { okCb(); }, (e) => { if (typeof errCb === 'function') errCb(e); });
        return PromiseC.resolve(undefined);
      };
      let P;
      let d;
      try {
        P = getPc(this, 'setLocalDescription');
        d = readDescription(description, "Failed to execute 'setLocalDescription' on 'RTCPeerConnection'");
      } catch (e) {
        return wrap(PromiseC.reject(e));
      }
      if (P.closed) return wrap(PromiseC.reject(closedError()));
      if (!P.chain.length && d && d.type === 'rollback' && nextState(P.signalingState, 'rollback', true) === null) {
        return wrap(PromiseC.reject(dom(`Failed to set local rollback sdp: Called in wrong state: ${P.signalingState}`, 'InvalidStateError')));
      }
      return wrap(enqueue(P, () => {
        if (P.closed) return closedWhilePending();
        const r = setLocal(P, d);
        updateNegotiationNeeded(P);
        if (P.blockedByAllowlist) {
          return PromiseC.resolve(r).then((val) => {
            if (!P.closed && P.signalingState === 'stable' && P.currentLocal && P.currentRemote && P.iceConnectionState === 'new') {
              task(() => {
                if (P.closed || P.iceConnectionState !== 'new') return;
                P.iceConnectionState = 'failed';
                P.connectionState = 'failed';
                P.iceFailed = true;
                fire(P.obj, new EventC('iceconnectionstatechange'));
                fire(P.obj, new EventC('connectionstatechange'));
              });
            }
            return val;
          });
        }
        return r;
      }));
    }
    setRemoteDescription(description) {
      const legacy = arguments.length >= 2 && typeof arguments[1] === 'function';
      const okCb = legacy ? arguments[1] : null;
      const errCb = legacy ? arguments[2] : null;
      const wrap = (p) => {
        if (!legacy) return p;
        p.then(() => { okCb(); }, (e) => { if (typeof errCb === 'function') errCb(e); });
        return PromiseC.resolve(undefined);
      };
      let P;
      let d;
      try {
        P = getPc(this, 'setRemoteDescription');
        if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'setRemoteDescription' on 'RTCPeerConnection': 1 argument required, but only 0 present.");
        d = readDescription(description, "Failed to execute 'setRemoteDescription' on 'RTCPeerConnection'");
        if (d === null) throw new TypeErrorC("Failed to execute 'setRemoteDescription' on 'RTCPeerConnection': The provided value is not of type 'RTCSessionDescriptionInit'.");
      } catch (e) {
        return wrap(PromiseC.reject(e));
      }
      if (P.closed) return wrap(PromiseC.reject(closedError()));
      return wrap(enqueue(P, () => {
        if (P.closed) return closedWhilePending();
        return PromiseC.resolve(setRemote(P, d)).then((r) => {
          updateNegotiationNeeded(P);
          if (P.blockedByAllowlist) {
            return PromiseC.resolve(r).then((val) => {
              if (!P.closed && P.signalingState === 'stable' && P.currentLocal && P.currentRemote && P.iceConnectionState === 'new') {
                task(() => {
                  if (P.closed || P.iceConnectionState !== 'new') return;
                  P.iceConnectionState = 'failed';
                  P.connectionState = 'failed';
                  P.iceFailed = true;
                  fire(P.obj, new EventC('iceconnectionstatechange'));
                  fire(P.obj, new EventC('connectionstatechange'));
                });
              }
              return val;
            });
          }
          return r;
        });
      }));
    }
    addIceCandidate(candidate = undefined) {
      const legacy = arguments.length >= 2 && typeof arguments[1] === 'function';
      const okCb = legacy ? arguments[1] : null;
      const errCb = legacy ? arguments[2] : null;
      const wrap = (p) => {
        if (!legacy) return p;
        p.then(() => { okCb(); }, (e) => { if (typeof errCb === 'function') errCb(e); });
        return PromiseC.resolve(undefined);
      };
      let P;
      try {
        P = getPc(this, 'addIceCandidate');
      } catch (e) {
        return wrap(PromiseC.reject(e));
      }
      if (P.blockedByAllowlist) return wrap(PromiseC.resolve(undefined));
      let init;
      try {
        if (candidate !== undefined && candidate !== null && !isObj(candidate)) throw new TypeErrorC("Failed to execute 'addIceCandidate' on 'RTCPeerConnection': The provided value is not of type 'RTCIceCandidateInit'.");
        init = candidate === undefined || candidate === null ? { candidate: '' } : candidate;
        // Dictionary members are read once, in lexicographic order (WebIDL).
        const rc = init.candidate;
        const ri = init.sdpMLineIndex;
        const rm = init.sdpMid;
        const ru = init.usernameFragment;
        const c = rc === undefined ? '' : String(rc);
        const mid = rm === undefined || rm === null ? null : String(rm);
        const idx = ri === undefined || ri === null ? null : toUnsigned(ri, 16, "Failed to execute 'addIceCandidate' on 'RTCPeerConnection'", false);
        const ufrag = ru === undefined || ru === null ? null : String(ru);
        if (mid === null && idx === null && c !== '') {
          throw new TypeErrorC("Failed to execute 'addIceCandidate' on 'RTCPeerConnection': Candidate missing values for both sdpMid and sdpMLineIndex");
        }
        init = { candidate: c, sdpMid: mid, sdpMLineIndex: idx, usernameFragment: ufrag };
      } catch (e) {
        return wrap(PromiseC.reject(e));
      }
      if (P.closed) return wrap(PromiseC.reject(closedError()));
      if (!P.chain.length && !(P.pendingRemote || P.currentRemote)) {
        return wrap(PromiseC.reject(dom("Failed to execute 'addIceCandidate' on 'RTCPeerConnection': The remote description was null", 'InvalidStateError')));
      }
      return wrap(enqueue(P, () => {
        if (P.closed) return closedWhilePending();
        const remote = P.pendingRemote || P.currentRemote;
        if (!remote) throw dom("Failed to execute 'addIceCandidate' on 'RTCPeerConnection': The remote description was null", 'InvalidStateError');
        const secs = remote.parsed.sections;
        if (init.candidate === '' && init.sdpMid === null && init.sdpMLineIndex === null && init.usernameFragment === null) {
          // addIceCandidate(null) or an empty init: end-of-candidates for the whole description.
          P.remoteEnd = true;
          remote.sdp = withEndOfCandidates(remote.sdp);
          remote.obj = null;
          checkIceFailed(P);
          return undefined;
        }
        if (init.candidate === '' && init.sdpMid === null && init.sdpMLineIndex === null && init.usernameFragment !== null) {
          let matchedAny = false;
          for (const s of secs) {
            const cu = s.ufrag !== null ? s.ufrag : remote.parsed.session.ufrag;
            if (cu === init.usernameFragment) {
              matchedAny = true;
              remote.sdp = insertCandidateInSdp(remote.sdp, s.mid, 'end-of-candidates');
            }
          }
          if (!matchedAny) throw dom("Failed to execute 'addIceCandidate' on 'RTCPeerConnection': Unknown ufrag", 'OperationError');
          remote.obj = null;
          return undefined;
        }
        let sec = null;
        let i = -1;
        if (init.sdpMid !== null) {
          i = secs.findIndex((s) => s.mid === init.sdpMid);
          if (i < 0) throw dom("Failed to execute 'addIceCandidate' on 'RTCPeerConnection': Error processing ICE candidate: unknown sdpMid", 'OperationError');
          if (init.sdpMLineIndex !== null && init.sdpMLineIndex !== i && false) throw dom('sdpMid and sdpMLineIndex disagree.', 'OperationError');
        } else {
          i = init.sdpMLineIndex;
          if (i === null || i >= secs.length) throw dom("Failed to execute 'addIceCandidate' on 'RTCPeerConnection': The sdpMLineIndex is out of range", 'OperationError');
        }
        sec = secs[i];
        const credUfrag = sec.ufrag !== null ? sec.ufrag : remote.parsed.session.ufrag;
        if (init.usernameFragment !== null && init.usernameFragment !== credUfrag) {
          throw dom("Failed to execute 'addIceCandidate' on 'RTCPeerConnection': Unknown ufrag", 'OperationError');
        }
        if (init.candidate.length > MAX_CANDIDATE_CHARS) throw dom("Failed to execute 'addIceCandidate' on 'RTCPeerConnection': the candidate is longer than 4 KiB", 'OperationError');
        if (init.candidate !== '') {
          const p = parseCandidate(init.candidate, true);
          if (!p) throw dom("Failed to execute 'addIceCandidate' on 'RTCPeerConnection': Error processing ICE candidate", 'OperationError');
          if (p.ufrag !== null && p.ufrag !== credUfrag) throw dom("Failed to execute 'addIceCandidate' on 'RTCPeerConnection': Unknown ufrag", 'OperationError');
          if (isBlockedTcpCandidate(p)) return undefined;
          if (P.remoteCandidates.length >= 4096) throw dom("Failed to execute 'addIceCandidate' on 'RTCPeerConnection': too many remote candidates", 'OperationError');
          const candBody = init.candidate.startsWith('a=') ? init.candidate.slice(2) : init.candidate;
          P.remoteCandidates.push({ mid: sec.mid, candidate: candBody });
          remote.sdp = insertCandidateInSdp(remote.sdp, sec.mid, candBody);
          remote.obj = null;
          const t = P.transports.get(sec.mid) || P.transports.values().next().value;
          if (t) {
            try { iceTransports.get(t.ice).remoteCandidates.push(new RTCIceCandidate(init)); } catch (_) {}
          }
          tryConnect(P);
          scheduleRemoteCandidateFailure(P, p);
        } else {
          P.remoteEnd = true; // end-of-candidates (RFC 8840)
          remote.sdp = insertCandidateInSdp(remote.sdp, sec.mid, 'end-of-candidates');
          remote.obj = null;
          tryConnect(P);
          checkIceFailed(P);
        }
        return undefined;
      }));
    }
    restartIce() {
      const P = getPc(this, 'restartIce');
      if (P.closed) return;
      P.restartPending = true;
      updateNegotiationNeeded(P);
    }
    getStats(selector = null) {
      let P;
      try {
        P = getPc(this, 'getStats');
        if (selector !== null && selector !== undefined && !isTrackObj(selector)) throw new TypeErrorC("Failed to execute 'getStats' on 'RTCPeerConnection': The provided value is not of type 'MediaStreamTrack'.");
      } catch (e) {
        return PromiseC.reject(e);
      }
      let T = null;
      if (selector) {
        let count = 0;
        for (const x of P.transceivers) {
          if (x.sender.track === selector) { count++; T = x; }
          if (x.receiver.track === selector) { count++; T = x; }
        }
        if (count !== 1) return PromiseC.reject(dom(count === 0 ? 'There is no sender or receiver for the track.' : 'Multiple senders or receivers match the track.', 'InvalidAccessError'));
      }
      return queuedStats(() => gatherStats(P, T));
    }
    getConfiguration() { return showConfiguration(getPc(this, 'getConfiguration').config); }
    setConfiguration(configuration = {}) {
      const P = getPc(this, 'setConfiguration');
      if (P.closed) throw closedError();
      const next = readConfiguration(configuration, "Failed to execute 'setConfiguration' on 'RTCPeerConnection'", P.config);
      const same = (a, b) => a.length === b.length && a.every((x, i) => x === b[i]);
      if (!same(next.certificates, P.config.certificates) && configuration && configuration.certificates !== undefined) {
        throw dom('Cannot modify the certificates.', 'InvalidModificationError');
      }
      if (next.alwaysNegotiateDataChannels !== P.config.alwaysNegotiateDataChannels && configuration && configuration.alwaysNegotiateDataChannels !== undefined) {
        throw dom('Cannot modify alwaysNegotiateDataChannels.', 'InvalidModificationError');
      }
      // A configuration that is not given is reset to its default, not kept (WebRTC 4.3.2).
      const dflt = readConfiguration({}, '', null);
      if (next.bundlePolicy !== P.config.bundlePolicy && configuration && configuration.bundlePolicy !== undefined
        || (!configuration || configuration.bundlePolicy === undefined) && dflt.bundlePolicy !== P.config.bundlePolicy) {
        throw dom('Cannot modify the bundlePolicy.', 'InvalidModificationError');
      }
      if (next.targetLatency !== P.config.targetLatency && configuration && configuration.targetLatency !== undefined
        || (!configuration || configuration.targetLatency === undefined) && dflt.targetLatency !== P.config.targetLatency) {
        throw new TypeErrorC('Cannot modify targetLatency.');
      }
      if (next.rtcpMuxPolicy !== P.config.rtcpMuxPolicy && configuration && configuration.rtcpMuxPolicy !== undefined) {
        throw dom('Cannot modify the rtcpMuxPolicy.', 'InvalidModificationError');
      }
      if (next.iceCandidatePoolSize !== P.config.iceCandidatePoolSize && (P.currentLocal || P.pendingLocal) && configuration && configuration.iceCandidatePoolSize !== undefined) {
        throw dom('Cannot modify the iceCandidatePoolSize after the local description is set.', 'InvalidModificationError');
      }
      if (configuration && configuration.iceServers === undefined) next.iceServers = dflt.iceServers;
      if (configuration && configuration.iceTransportPolicy === undefined) next.iceTransportPolicy = dflt.iceTransportPolicy;
      if (next.iceTransportPolicy !== P.config.iceTransportPolicy) P.restartPending = true;
      P.config = next;
    }
    static generateCertificate(keygenAlgorithm) {
      if (arguments.length < 1) return PromiseC.reject(new TypeErrorC("Failed to execute 'generateCertificate' on 'RTCPeerConnection': 1 argument required, but only 0 present."));
      return generateCertificate(keygenAlgorithm);
    }
    getSenders() { return getPc(this, 'getSenders').transceivers.filter((T) => !T.stopped).map((T) => T.sender.obj); }
    getReceivers() { return getPc(this, 'getReceivers').transceivers.filter((T) => !T.stopped).map((T) => T.receiver.obj); }
    getTransceivers() { return getPc(this, 'getTransceivers').transceivers.map((T) => T.obj); }
    addTrack(track, ...streams) {
      const P = getPc(this, 'addTrack');
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'addTrack' on 'RTCPeerConnection': 1 argument required, but only 0 present.");
      if (!isTrackObj(track)) throw new TypeErrorC("Failed to execute 'addTrack' on 'RTCPeerConnection': parameter 1 is not of type 'MediaStreamTrack'.");
      for (const s of streams) if (!isStreamObj(s)) throw new TypeErrorC("Failed to execute 'addTrack' on 'RTCPeerConnection': parameter 2 is not of type 'MediaStream'.");
      if (P.closed) throw closedError();
      // WebRTC 5.1 addTrack step 5: a sender (of any live transceiver, however it was made) that already has this track.
      if (P.transceivers.some((T) => !T.stopped && !T.stopping && T.sender.track === track)) {
        throw dom('A sender already exists for the track.', 'InvalidAccessError');
      }
      const ss = uniqueStreams(streams);
      let T = P.transceivers.find((x) => !x.stopped && !x.stopping && x.kind === track.kind && x.sender.track === null && !x.sender.used && !x.currentDirectionWasSending);
      if (T) {
        T.sender.track = track;
        T.sender.streams = ss;
        if (T.fromRemote) T.addedByAddTrack = true;
        T.fromRemote = false;
        if (T.direction === 'recvonly') T.direction = 'sendrecv';
        else if (T.direction === 'inactive') T.direction = 'sendonly';
      } else {
        T = makeTransceiver(P, track.kind, track, ss, 'sendrecv', null);
        T.addedByAddTrack = true;
        P.transceivers.push(T);
      }
      if (!P.transceivers.some((x) => x !== T && !x.stopped && x.sender.msidTrackId === track.id)) {
        T.sender.msidTrackId = track.id;
      }
      T.sender.used = false;
      updateNegotiationNeeded(P);
      return T.sender.obj;
    }
    removeTrack(sender) {
      const P = getPc(this, 'removeTrack');
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'removeTrack' on 'RTCPeerConnection': 1 argument required, but only 0 present.");
      if (!(isObj(sender) && senders.has(sender))) throw new TypeErrorC("Failed to execute 'removeTrack' on 'RTCPeerConnection': parameter 1 is not of type 'RTCRtpSender'.");
      if (P.closed) throw closedError();
      const S = senders.get(sender);
      if (S.P !== P || !P.transceivers.includes(S.t)) throw dom('The sender was not created by this connection.', 'InvalidAccessError');
      if (S.t.stopping || S.t.stopped || S.track === null) return;
      S.track = null;
      const T = S.t;
      if (T.direction === 'sendrecv') T.direction = 'recvonly';
      else if (T.direction === 'sendonly') T.direction = 'inactive';
      updateNegotiationNeeded(P);
    }
    addTransceiver(trackOrKind, init = undefined) {
      const P = getPc(this, 'addTransceiver');
      const what = "Failed to execute 'addTransceiver' on 'RTCPeerConnection'";
      if (arguments.length < 1) throw new TypeErrorC(`${what}: 1 argument required, but only 0 present.`);
      let track = null;
      let kind;
      if (isTrackObj(trackOrKind)) {
        track = trackOrKind;
        kind = track.kind;
      } else {
        kind = toEnum(trackOrKind, ['audio', 'video'], `${what}: The provided value is not of type '(MediaStreamTrack or DOMString)'. The provided value`);
      }
      const d = toDict(init, what);
      const direction = d.direction === undefined ? 'sendrecv' : toEnum(d.direction, DIRECTIONS, `${what}: Failed to read the 'direction' property from 'RTCRtpTransceiverInit'`);
      let streams = [];
      if (d.streams !== undefined) {
        streams = toSeq(d.streams, what);
        for (const s of streams) if (!isStreamObj(s)) throw new TypeErrorC(`${what}: Failed to read the 'streams' property from 'RTCRtpTransceiverInit': The provided value is not of type 'MediaStream'.`);
      }
      let encodings = null;
      if (d.sendEncodings !== undefined) {
        encodings = toSeq(d.sendEncodings, what).map((e) => readEncoding(e, what, kind, true));
        const rids = encodings.map((e) => e.rid);
        if (rids.some((r) => r !== undefined) && !rids.every((r) => r !== undefined)) {
          if (encodings.length > 1 || rids[0] === undefined) {
            if (rids.some((r) => r !== undefined)) throw new TypeErrorC(`${what}: All encodings must have a rid if any has.`);
          }
        }
        if (new Set(rids.filter((r) => r !== undefined)).size !== rids.filter((r) => r !== undefined).length) throw new TypeErrorC(`${what}: Duplicate rid.`);
        validateScaleResolutionDownTo(encodings, what, 'OperationError');
        if (encodings.length === 0) encodings = null;
        else if (kind === 'audio') encodings = encodings.slice(0, 1);
        else encodings = encodings.slice(0, 10);
        if (encodings) {
          encodings = encodings.map((e) => {
            const o = { active: e.active === undefined ? true : e.active };
            if (kind === 'audio') o.adaptivePtime = false;
            for (const k of ENC_KEYS) if (k !== 'active' && e[k] !== undefined && !(kind === 'audio' && k === 'rid')) o[k] = e[k];
            return o;
          });
          if (encodings.length === 1) delete encodings[0].rid;
          if (kind === 'video') {
            // Absent scale factors: 1 beside given ones, else descending powers of two.
            const any = encodings.some((e) => e.scaleResolutionDownBy !== undefined);
            encodings.forEach((e, i) => {
              if (e.scaleResolutionDownBy === undefined) e.scaleResolutionDownBy = any ? 1 : 2 ** (encodings.length - 1 - i);
            });
          }
        }
      }
      if (P.closed) throw closedError();
      const T = makeTransceiver(P, kind, track, uniqueStreams(streams), direction, encodings);
      P.transceivers.push(T);
      updateNegotiationNeeded(P);
      return T.obj;
    }
    createDataChannel(label, dataChannelDict = undefined) {
      const P = getPc(this, 'createDataChannel');
      const what = "Failed to execute 'createDataChannel' on 'RTCPeerConnection'";
      if (arguments.length < 1) throw new TypeErrorC(`${what}: 1 argument required, but only 0 present.`);
      const d = toDict(dataChannelDict, what);
      const lab = String(label).toWellFormed ? String(label).toWellFormed() : String(label);
      // USVString: a lone surrogate becomes U+FFFD, like the label (WebIDL; Chrome: dc.protocol === '\uFFFD').
      const rawProtocol = d.protocol === undefined ? '' : String(d.protocol);
      const protocol = rawProtocol.toWellFormed ? rawProtocol.toWellFormed() : rawProtocol;
      const enc = new TextEncoder();
      if (enc.encode(lab).length > 65535) throw new TypeErrorC(`${what}: RTCDataChannel label too long.`);
      if (enc.encode(protocol).length > 65535) throw new TypeErrorC(`${what}: RTCDataChannel protocol too long.`);
      const init = {
        ordered: d.ordered === undefined ? true : !!d.ordered,
        maxPacketLifeTime: d.maxPacketLifeTime === undefined ? null : toUnsigned(d.maxPacketLifeTime, 16, `${what}: Failed to read the 'maxPacketLifeTime' property`, true),
        maxRetransmits: d.maxRetransmits === undefined ? null : toUnsigned(d.maxRetransmits, 16, `${what}: Failed to read the 'maxRetransmits' property`, true),
        protocol, negotiated: d.negotiated === undefined ? false : !!d.negotiated,
        id: d.id === undefined ? null : toUnsigned(d.id, 16, `${what}: Failed to read the 'id' property`, true),
        priority: d.priority === undefined ? 'low' : toEnum(d.priority, PRIORITIES, what),
      };
      // [[DataChannelId]] only exists for a negotiated channel (createDataChannel step 15); otherwise `id` is
      // ignored (after the range conversion above) and stays null until the SCTP transport picks one.
      if (!init.negotiated) init.id = null;
      if (P.closed) throw closedError();
      if (init.maxPacketLifeTime !== null && init.maxRetransmits !== null) throw new TypeErrorC(`${what}: Both maxPacketLifeTime and maxRetransmits cannot be set.`);
      if (init.negotiated && init.id === null) throw new TypeErrorC(`${what}: negotiated channels need an id.`);
      if (init.negotiated && init.id === 65535) throw new TypeErrorC(`${what}: The id 65535 is reserved.`);
      if (init.id !== null && P.channelIds.has(init.id)) throw dom(`${what}: A data channel with this id exists.`, 'OperationError');
      if (P.channels.size >= MAX_CHANNELS) throw dom(`${what}: Too many data channels on this peer connection.`, 'NotSupportedError');
      const ch = new RTCDataChannel(token, P, lab, init);
      if (P.dtlsRole && P.sctp && !init.negotiated && init.id === null) {
        channels.get(ch).id = allocDcId(P);
      }
      P.channels.add(ch);
      if (init.id !== null) P.channelIds.add(init.id);
      if (P.dataSeq === null) P.dataSeq = P.seq++;
      updateNegotiationNeeded(P);
      if (P.sctp && sctpTransports.get(P.sctp).state === 'connected') {
        task(() => openSingleDataChannel(P, ch));
      }
      return ch;
    }
    close() {
      const P = getPc(this, 'close');
      if (P.closed) return;
      P.closed = true;
      loopbackPeers.delete(P);
      if (P.mediaTimer) { clearInterval(P.mediaTimer); P.mediaTimer = null; }
      releasePc(P.gcState);
      if (pcGone) prim.unregister(pcGone, P.gcState);
      P.signalingState = 'closed';
      P.nnFlag = false;
      for (const T of P.transceivers) {
        T.stopped = true;
        T.stopping = false;
        T.currentDirection = null;
        if (T.receiver && T.receiver.track && T.receiver.track.readyState === 'live') {
          ms().endTrackByUA(T.receiver.track);
        }
      }
      const open = Array.from(P.channels);
      P.channels.clear();
      P.channelIds.clear();
      for (const ch of open) {
        const c = channels.get(ch);
        if (c.state !== 'closed') {
          c.state = 'closed';
          P.dcClosed++;
          task(() => ch.dispatchEvent(new EventC('close')));
        }
      }
      P.iceConnectionState = 'closed';
      P.connectionState = 'closed';
      for (const t of P.transports.values()) {
        iceTransports.get(t.ice).state = 'closed';
        dtlsTransports.get(t.dtls).state = 'closed';
      }
      if (P.sctp) sctpTransports.get(P.sctp).state = 'closed';
      const Q = P.peer;
      P.peer = null;
      if (Q && !Q.closed && Q.peer === P) {
        Q.peer = null;
        if (Q.mediaTimer) { clearInterval(Q.mediaTimer); Q.mediaTimer = null; }
        task(() => {
          if (Q.closed) return;
          for (const t of Q.transports.values()) {
            const ice = iceTransports.get(t.ice);
            if (ice.state === 'connected' || ice.state === 'completed') {
              ice.state = 'disconnected';
              fire(t.ice, new EventC('statechange'));
            }
            const dtls = dtlsTransports.get(t.dtls);
            if (dtls.state === 'connected' || dtls.state === 'connecting') {
              dtls.state = 'closed';
              fire(t.dtls, new EventC('statechange'));
            }
          }
          if (Q.sctp && sctpTransports.get(Q.sctp).state !== 'closed') {
            sctpTransports.get(Q.sctp).state = 'closed';
            fire(Q.sctp, new EventC('statechange'));
          }
          for (const qch of Array.from(Q.channels)) {
            const qc = channels.get(qch);
            if (qc && qc.state !== 'closed') {
              if (qc.state === 'open') {
                fire(qch, new RTCErrorEvent('error', { error: new RTCError({ errorDetail: 'sctp-failure', sctpCauseCode: 12 }, 'User-Initiated Abort') }));
              }
              finishDcClose(qch, true);
            }
          }
          if (Q.connectionState === 'connected' || Q.connectionState === 'connecting') {
            Q.connectionState = 'closed';
            fire(Q.obj, new EventC('connectionstatechange'));
          }
          if (Q.iceConnectionState === 'connected' || Q.iceConnectionState === 'completed') {
            Q.iceConnectionState = 'disconnected';
            fire(Q.obj, new EventC('iceconnectionstatechange'));
          }
          for (const T of Q.transceivers) {
            if (T.receiver && T.receiver.track && !T.receiver.track.muted && T.receiver.track.readyState === 'live') {
              ms().setTrackMuted(T.receiver.track, true);
            }
          }
        });
      }
    }
  }
  staticIdl(RTCPeerConnection, ['generateCertificate']);
  for (const n of ['negotiationneeded', 'icecandidate', 'icecandidateerror', 'signalingstatechange', 'iceconnectionstatechange', 'icegatheringstatechange',
    'connectionstatechange', 'track', 'datachannel']) {
    handler(RTCPeerConnection, n, (o) => getPc(o, 'on' + n));
  }
  idl(RTCPeerConnection, 'RTCPeerConnection');
  O.defineProperty(RTCPeerConnection, 'length', { value: 0, configurable: true });

  const canTransferDataChannel = (v) => {
    const p = dcProxies.get(v);
    if (p) {
      if (p.detached || p.state !== 'connecting') throw dom('RTCDataChannel is not transferable.', 'DataCloneError');
      return 'DC';
    }
    const c = channels.get(v);
    if (!c) return undefined;
    if (c.detached || c.transferLocked || (c.state !== 'connecting' && !c.transferableInEvent)) {
      throw dom('RTCDataChannel is not transferable.', 'DataCloneError');
    }
    return 'DC';
  };
  const prepareDataChannelTransfer = (v) => {
    const p = dcProxies.get(v);
    if (p) {
      if (p.detached || p.state !== 'connecting') return undefined;
      p.detached = true;
      p.port.onmessage = null;
      const snap = JSON.stringify({
        label: p.label, ordered: p.ordered, maxPacketLifeTime: p.maxPacketLifeTime,
        maxRetransmits: p.maxRetransmits, protocol: p.protocol, negotiated: p.negotiated,
        id: p.id, readyState: p.state, maxMsg: p.maxMsg, threshold: p.threshold, binaryType: p.binaryType,
      });
      return [snap, p.port];
    }
    const c = channels.get(v);
    if (!c || c.detached || c.transferLocked || (c.state !== 'connecting' && !c.transferableInEvent)) return undefined;
    const initialState = c.transferableInEvent ? 'connecting' : c.state;
    const mc = new MessageChannel();
    c.detached = true;
    c.bridgePort = mc.port1;
    mc.port1.onmessage = (ev) => {
      const m = ev.data;
      if (!m || typeof m !== 'object') return;
      if (m.t === 'send') {
        if (c.state !== 'open') return;
        let item;
        if (m.kind === 'string') {
          item = { kind: 'string', text: m.text, size: m.size };
        } else if (m.kind === 'blob') {
          item = { kind: 'blob', blob: m.blob, size: m.size, ready: false, reading: false, ab: null };
        } else {
          item = { kind: 'binary', ab: m.ab, size: m.size };
        }
        c.buffered += item.size;
        c.messagesSent++;
        c.bytesSent += item.size;
        c.queue.push(item);
        deliverDcQueue(c.obj);
      } else if (m.t === 'close') {
        if (c.state === 'closing' || c.state === 'closed') return;
        c.state = 'closing';
        c.closingPending = true;
        if (!c.draining && !c.queue.length) {
          task(() => finishDcClose(c.obj));
        } else {
          deliverDcQueue(c.obj);
        }
      }
    };
    mc.port1.start();
    const snap = JSON.stringify({
      label: c.label, ordered: c.ordered, maxPacketLifeTime: c.maxPacketLifeTime,
      maxRetransmits: c.maxRetransmits, protocol: c.protocol, negotiated: c.negotiated,
      id: c.id, priority: c.priority, readyState: initialState, maxMsg: c.P.sctp ? sctpTransports.get(c.P.sctp).max : SCTP_CAN_SEND,
      threshold: c.threshold, binaryType: c.binaryType,
    });
    return [snap, mc.port2];
  };
  const completeDataChannelTransfer = (snapJson, port) => {
    const snap = JSON.parse(snapJson);
    return new RTCDataChannel(token, { __proxy: true, snap, port });
  };
  const certParts = (v) => {
    const ci = certInfo.get(v);
    if (!ci) return undefined;
    return [ci.expires, ci.der, ci.fingerprint, ci.origin || ''];
  };
  const certFromParts = (parts) => new RTCCertificate(token, {
    priv: null,
    der: parts[1],
    fingerprint: parts[2] == null ? parts[2] : String(parts[2]),
    expires: parts[0],
    origin: parts[3],
  });

  return {
    RTCPeerConnection, RTCSessionDescription, RTCIceCandidate, RTCIceCandidatePair, RTCRtpSender, RTCRtpReceiver, RTCRtpTransceiver, RTCDtlsTransport,
    RTCIceTransport, RTCSctpTransport, RTCDataChannel, RTCDataChannelEvent, RTCTrackEvent, RTCPeerConnectionIceEvent,
    RTCPeerConnectionIceErrorEvent, RTCError, RTCErrorEvent, RTCCertificate, RTCDTMFSender, RTCDTMFToneChangeEvent, MediaStreamEvent, RTCStatsReport,
    RTCEncodedVideoFrame, RTCEncodedAudioFrame, RTCRtpScriptTransform, RTCIdentityAssertion,
    canTransferDataChannel, prepareDataChannelTransfer, completeDataChannelTransfer, certParts, certFromParts,
  };
});
