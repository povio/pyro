// navigator.mediaDevices for one realm (Media Capture and Streams, MediaDevices). pyro exposes no
// capture device: without the embedder's fake devices enumerateDevices() resolves with an empty list
// and getUserMedia() rejects with NotFoundError, as a browser on a machine without cameras or
// microphones does (media_stream.js has the rest). `native.active()` tells whether the realm's
// document is fully active.
(function (native) {
  'use strict';
  const token = Symbol('pyro');
  const O = Object;
  const PromiseC = Promise;
  const DOMExceptionC = DOMException;
  const TypeErrorC = TypeError;
  const EventTargetC = EventTarget;
  const ArrayC = Array;
  const resolve = (v) => PromiseC.resolve(v);
  const reject = (e) => PromiseC.reject(e);
  const illegal = () => new TypeErrorC("Failed to construct 'MediaDevices': Illegal constructor");
  const devices = new WeakSet();
  const handlers = new WeakMap();
  const isActive = () => {
    try {
      return native.active();
    } catch (_) {
      return false;
    }
  };
  const check = (self, what) => {
    if (!devices.has(self)) throw new TypeErrorC(`Failed to execute '${what}' on 'MediaDevices': Illegal invocation`);
    if (!isActive()) throw new DOMExceptionC('The document is not fully active.', 'InvalidStateError');
  };
  class MediaDevices extends EventTargetC {
    constructor(t) {
      if (t !== token) throw illegal();
      super();
      devices.add(this);
    }
    enumerateDevices() {
      try {
        if (!devices.has(this)) throw new TypeErrorC("Failed to execute 'enumerateDevices' on 'MediaDevices': Illegal invocation");
        if (!isActive()) return new PromiseC(() => {});
        return resolve(native.whenActivated(() => native.stream('enumerate')));
      } catch (e) {
        return reject(e);
      }
    }
    getSupportedConstraints() {
      if (!devices.has(this)) throw new TypeErrorC("Failed to execute 'getSupportedConstraints' on 'MediaDevices': Illegal invocation");
      return native.stream('supportedConstraints');
    }
    getUserMedia(constraints = {}) {
      try {
        check(this, 'getUserMedia');
        // Constraint validation, the Permissions Policy check (camera/microphone, before any device lookup),
        // the device choice and the stream are media_stream.js's; without the embedder's fake devices it
        // rejects NotFoundError, as a machine without devices does.
        return native.resolveInTask(native.whenActivated(() => native.stream('getUserMedia', constraints)));
      } catch (e) {
        return reject(e);
      }
    }
    getDisplayMedia(options = {}) {
      try {
        check(this, 'getDisplayMedia');
        // Screen Capture: the Web IDL conversion, the `display-capture` policy, transient activation and the
        // capture itself are media_stream.js's (the page's own viewport is what there is to share).
        return resolve(native.stream('getDisplayMedia', options));
      } catch (e) {
        return reject(e);
      }
    }
    selectAudioOutput(options = {}) {
      try {
        check(this, 'selectAudioOutput');
        return resolve(native.stream('selectAudioOutput', options));
      } catch (e) {
        return reject(e);
      }
    }
    setCaptureHandleConfig(config = {}) {
      if (!devices.has(this)) throw new TypeErrorC("Failed to execute 'setCaptureHandleConfig' on 'MediaDevices': Illegal invocation");
      if (globalThis.top !== globalThis) {
        throw new DOMExceptionC("Failed to execute 'setCaptureHandleConfig' on 'MediaDevices': Can only be called from top-level browsing context.", 'InvalidStateError');
      }
      if (config !== undefined && config !== null) {
        if (typeof config !== 'object') {
          throw new TypeErrorC("Failed to execute 'setCaptureHandleConfig' on 'MediaDevices': parameter 1 is not of type 'CaptureHandleConfig'.");
        }
        if (config.handle !== undefined) {
          const handle = String(config.handle);
          if (handle.length > 1024) {
            throw new TypeErrorC("Failed to execute 'setCaptureHandleConfig' on 'MediaDevices': Handle length exceeds 1024 characters.");
          }
        }
        if (config.permittedOrigins !== undefined) {
          const origins = ArrayC.from(config.permittedOrigins, String);
          let hasWildcard = false;
          for (const origin of origins) {
            if (origin === '*') {
              if (hasWildcard || origins.length > 1) {
                throw new DOMExceptionC("Failed to execute 'setCaptureHandleConfig' on 'MediaDevices': Invalid permittedOrigins.", 'NotSupportedError');
              }
              hasWildcard = true;
            } else {
              let parsed;
              try {
                parsed = new URL(origin);
              } catch (_) {
                throw new DOMExceptionC("Failed to execute 'setCaptureHandleConfig' on 'MediaDevices': Invalid origin.", 'NotSupportedError');
              }
              if ((parsed.protocol !== 'http:' && parsed.protocol !== 'https:') || parsed.origin === 'null') {
                throw new DOMExceptionC("Failed to execute 'setCaptureHandleConfig' on 'MediaDevices': Invalid origin.", 'NotSupportedError');
              }
            }
          }
        }
      }
    }
  }
  const ondevicechangeGet = function () {
    if (!devices.has(this)) throw new TypeErrorC("Failed to read the 'ondevicechange' property from 'MediaDevices': Illegal invocation");
    return handlers.get(this) ?? null;
  };
  const ondevicechangeSet = function (f) {
    if (!devices.has(this)) throw new TypeErrorC("Failed to set the 'ondevicechange' property from 'MediaDevices': Illegal invocation");
    const old = handlers.get(this);
    if (old) this.removeEventListener('devicechange', old);
    if (typeof f === 'function' || (f !== null && typeof f === 'object')) {
      handlers.set(this, f);
      this.addEventListener('devicechange', f);
    } else {
      handlers.delete(this);
    }
  };
  O.defineProperty(ondevicechangeGet, 'name', { value: 'get ondevicechange', configurable: true });
  O.defineProperty(ondevicechangeSet, 'name', { value: 'set ondevicechange', configurable: true });
  O.defineProperty(MediaDevices.prototype, 'ondevicechange', {
    configurable: true, enumerable: true, get: ondevicechangeGet, set: ondevicechangeSet,
  });
  O.defineProperty(MediaDevices, 'length', { value: 0, configurable: true });
  O.defineProperty(MediaDevices.prototype, Symbol.toStringTag, { value: 'MediaDevices', configurable: true });
  for (const k of O.getOwnPropertyNames(MediaDevices.prototype)) {
    if (k === 'constructor') continue;
    const d = O.getOwnPropertyDescriptor(MediaDevices.prototype, k);
    d.enumerable = true;
    O.defineProperty(MediaDevices.prototype, k, d);
  }
  return { MediaDevices, mediaDevices: new MediaDevices(token) };
});
