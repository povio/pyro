// Remote Playback (https://w3c.github.io/remote-playback/): `RemotePlayback`, the `remote` of an
// HTMLMediaElement. A headless browser has no cast or Presentation-capable display, as headless
// Chrome: availability is `false` for the whole life of a watch, the state stays "disconnected" and
// `prompt()` finds no device. What is observable is validated as the spec and Chrome do:
// `disableRemotePlayback`, the callback ids, the order "the promise resolves, then the callback runs".
// `native.info(media)` -> bits: 1 `disableremoteplayback` present, 2 the media element's document is
// fully active, 4 that document has transient activation ("allowed to show a popup").
(function (native) {
  'use strict';
  const token = Symbol('pyro');
  const O = Object;
  const PromiseC = Promise;
  const DOMExceptionC = DOMException;
  const TypeErrorC = TypeError;
  const EventTargetC = EventTarget;
  const setTimeoutC = globalThis.setTimeout;
  const reject = (e) => PromiseC.reject(e);
  const illegal = () => new TypeErrorC("Failed to construct 'RemotePlayback': Illegal constructor");
  const invocation = (what) => new TypeErrorC(`Failed to execute '${what}' on 'RemotePlayback': Illegal invocation`);
  const dom = (message, name) => new DOMExceptionC(message, name);
  const disabled = (what) =>
    dom(`Failed to execute '${what}' on 'RemotePlayback': disableRemotePlayback attribute is present.`, 'InvalidStateError');

  // Per object: the media element and the availability callbacks ({id -> callback}) in id order.
  const slots = new WeakMap();
  const handlers = new WeakMap();
  const remotes = new WeakMap();
  const INFO_DISABLED = 1;

  class RemotePlayback extends EventTargetC {
    // length 0: the interface has no constructor; only the module's own `remoteOf` can make one.
    constructor(...args) {
      if (args[0] !== token) throw illegal();
      super();
      slots.set(this, { media: args[1], callbacks: new Map(), nextId: 1 });
    }
    watchAvailability(callback) {
      const st = slots.get(this);
      if (!st) return reject(invocation('watchAvailability'));
      if (arguments.length < 1) {
        return reject(new TypeErrorC("Failed to execute 'watchAvailability' on 'RemotePlayback': 1 argument required, but only 0 present."));
      }
      // The callback is a Web IDL callback function: anything not callable is a TypeError.
      if (typeof callback !== 'function') {
        return reject(new TypeErrorC("Failed to execute 'watchAvailability' on 'RemotePlayback': parameter 1 is not of type 'Function'."));
      }
      // Step 2: the disableRemotePlayback attribute forbids watching.
      if (native.info(st.media) & INFO_DISABLED) {
        return reject(disabled('watchAvailability'));
      }
      const id = st.nextId++;
      st.callbacks.set(id, callback);
      // "Queue a task to run the callback with the current availability": after the promise below has
      // resolved and its reactions have run (a timer task follows the microtask checkpoint). The
      // availability is false: no device is reachable. The task skips a callback cancelled meanwhile.
      try {
        setTimeoutC(() => {
          if (st.callbacks.get(id) === callback) callback.call(undefined, false);
        }, 0);
      } catch (e) {
        // The document is no longer fully active: no task runs for it (the realm's setTimeout throws).
      }
      return PromiseC.resolve(id);
    }
    // `optional long id`: the function's length is 0.
    cancelWatchAvailability(...args) {
      const id = args[0];
      const st = slots.get(this);
      if (!st) return reject(invocation('cancelWatchAvailability'));
      if (native.info(st.media) & INFO_DISABLED) {
        return reject(disabled('cancelWatchAvailability'));
      }
      if (id === undefined) {
        st.callbacks.clear();
        return PromiseC.resolve();
      }
      // `long`: ToInt32.
      const key = id | 0;
      if (!st.callbacks.delete(key)) {
        return reject(dom('A callback with the given id is not found.', 'NotFoundError'));
      }
      return PromiseC.resolve();
    }
    get state() {
      if (!slots.has(this)) throw invocation('state');
      return 'disconnected';
    }
    prompt() {
      const st = slots.get(this);
      if (!st) return reject(invocation('prompt'));
      const info = native.info(st.media);
      if (info & INFO_DISABLED) {
        return reject(disabled('prompt'));
      }
      // Step 4: the algorithm must be allowed to show a popup (the document is fully active and has
      // transient activation); a detached document never is.
      if (!(info & 2)) {
        return reject(dom("Failed to execute 'prompt' on 'RemotePlayback': RemotePlayback::prompt() does not work in a detached window.", 'InvalidAccessError'));
      }
      if (!(info & 4)) {
        return reject(dom("Failed to execute 'prompt' on 'RemotePlayback': RemotePlayback::prompt() requires user gesture.", 'InvalidAccessError'));
      }
      native.consumeActivation(st.media);
      // No remote playback device exists to pick.
      return reject(dom('No remote playback devices found.', 'NotFoundError'));
    }
  }
  for (const name of ['connecting', 'connect', 'disconnect']) {
    const attr = 'on' + name;
    // An object literal's accessor pair, so the functions are named `get onconnecting` / `set onconnecting`.
    const pair = {
      get [attr]() {
        if (!slots.has(this)) throw invocation(attr);
        return handlers.get(this)?.[name] ?? null;
      },
      set [attr](f) {
        if (!slots.has(this)) throw invocation(attr);
        let h = handlers.get(this);
        if (!h) handlers.set(this, (h = {}));
        if (h[name]) this.removeEventListener(name, h[name]);
        if (typeof f === 'function' || (f !== null && typeof f === 'object')) {
          h[name] = f;
          this.addEventListener(name, f);
        } else {
          h[name] = null;
        }
      },
    };
    O.defineProperty(RemotePlayback.prototype, attr, { ...O.getOwnPropertyDescriptor(pair, attr), configurable: true, enumerable: true });
  }
  O.defineProperty(RemotePlayback.prototype, Symbol.toStringTag, { value: 'RemotePlayback', configurable: true });
  for (const k of O.getOwnPropertyNames(RemotePlayback.prototype)) {
    if (k === 'constructor') continue;
    const d = O.getOwnPropertyDescriptor(RemotePlayback.prototype, k);
    d.enumerable = true;
    O.defineProperty(RemotePlayback.prototype, k, d);
  }

  // `media.remote` ([SameObject]): one RemotePlayback per element.
  const remoteOf = (media) => {
    let r = remotes.get(media);
    if (!r) remotes.set(media, (r = new RemotePlayback(token, media)));
    return r;
  };
  return { RemotePlayback, remoteOf };
});
