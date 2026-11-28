// IdleDetector for one realm (Idle Detection, https://wicg.github.io/idle-detection/): a window or a dedicated worker.
// idle_detection.rs gives this module:
//   native.active()               the realm's document is fully active
//   native.allowed()              its permissions policy allows `idle-detection` (reports a violation when not)
//   native.permission()           'granted' | 'denied' | 'prompt' for the `idle-detection` permission
//   native.consumeActivation()    the document had transient activation, now consumed (a window only)
//   native.lastInput()            the `performance.now()` time of the document's last trusted user input, or 0
//   native.timer(ms, fn) / native.clearTimer(id)  a host timer that takes no setTimeout id and does not keep the page
//                                 busy; -1 when the realm has none (a worker: setTimeout stands in)
// The user is idle when no trusted input reached the document for `threshold` ms (a headless browser has no other
// user to ask), the screen is never locked (it has none). Nothing runs unless a detector was started: a started one
// keeps exactly one timer, set for the moment its user state would change (active) or once a second to notice input
// (idle), and a stopped one (its signal aborted) none.
(function (native) {
  'use strict';
  const O = Object;
  const PromiseC = Promise;
  const DOMExceptionC = DOMException;
  const TypeErrorC = TypeError;
  const EventC = Event;
  const EventTargetC = EventTarget;
  const AbortSignalC = typeof AbortSignal === 'function' ? AbortSignal : null;
  const WeakMapC = WeakMap;
  const apply = Reflect.apply;
  const defineProperty = O.defineProperty;
  const dispatch = EventTargetC.prototype.dispatchEvent;
  const addListener = EventTargetC.prototype.addEventListener;
  const removeListener = EventTargetC.prototype.removeEventListener;
  const perf = globalThis.performance;
  const nowOf = perf.now;
  const now = () => apply(nowOf, perf, []);
  const setTimeoutC = globalThis.setTimeout;
  const clearTimeoutC = globalThis.clearTimeout;
  const isWindow = typeof Window === 'function' && globalThis instanceof Window;

  const MIN_THRESHOLD = 60000;
  // How often an idle detector looks for the input that makes the user active again (Chrome polls at this rate).
  const POLL_MS = 1000;
  // The longest delay a timer takes (a 32-bit signed count of milliseconds).
  const MAX_DELAY = 2147483647;

  const states = new WeakMapC();
  const need = (self, what) => {
    const st = states.get(self);
    if (st === undefined) throw new TypeErrorC(`Failed to execute '${what}' on 'IdleDetector': Illegal invocation`);
    return st;
  };
  const dom = (message, name) => new DOMExceptionC(message, name);

  // `host`: on the host timer (the page may go idle with it pending), else a plain timer (a task that must run).
  const setTimer = (st, ms, fn, host = true) => {
    const id = host ? native.timer(ms, fn) : -1;
    if (id >= 0) { st.timer = id; st.hostTimer = true; return; }
    st.timer = apply(setTimeoutC, globalThis, [fn, ms]);
    st.hostTimer = false;
  };
  const clearTimer = (st) => {
    if (st.timer === 0) return;
    if (st.hostTimer) native.clearTimer(st.timer);
    else apply(clearTimeoutC, globalThis, [st.timer]);
    st.timer = 0;
  };

  // The user state now: idle once `threshold` ms went by with no trusted input (the document's start counts as the
  // last activity before the first one).
  const idleFor = () => now() - native.lastInput();

  const stop = (st) => {
    st.phase = 'stopped';
    clearTimer(st);
  };

  // Looks at the user state, fires `change` when it differs from the last one, and sets the timer for the next look.
  const watch = (st) => {
    st.timer = 0;
    if (st.phase !== 'started') return;
    const idle = idleFor();
    const user = idle >= st.threshold ? 'idle' : 'active';
    if (user !== st.user) {
      st.user = user;
      apply(dispatch, st.owner, [new EventC('change')]);
      if (st.phase !== 'started') return;
    }
    // Active: nothing can change before the threshold is reached with no input (input only moves it later, which
    // the next look sees). Idle: input may come at any time.
    const wait = user === 'active' ? Math.max(st.threshold - idle, 1) : POLL_MS;
    setTimer(st, Math.min(wait, MAX_DELAY), () => watch(st));
  };

  class IdleDetector extends EventTargetC {
    constructor() {
      super();
      states.set(this, { owner: this, phase: 'new', user: null, screen: null, threshold: MIN_THRESHOLD, timer: 0, hostTimer: false, handler: null });
    }
    get userState() { return need(this, 'userState').user; }
    get screenState() { return need(this, 'screenState').screen; }
    get onchange() { return need(this, 'onchange').handler; }
    set onchange(f) {
      const st = need(this, 'onchange');
      if (st.handler) apply(removeListener, this, ['change', st.handler]);
      if (typeof f === 'function') {
        st.handler = f;
        apply(addListener, this, ['change', f]);
      } else {
        st.handler = null;
      }
    }

    start(options = {}) {
      let st;
      try { st = need(this, 'start'); } catch (e) { return PromiseC.reject(e); }
      // IdleOptions, read in the dictionary's order (signal, threshold) with the conversions of the IDL: a
      // [EnforceRange] unsigned long long threshold, an AbortSignal, whose failures reject the promise.
      let threshold = MIN_THRESHOLD, signal;
      try {
        if (options !== undefined && options !== null && typeof options !== 'object' && typeof options !== 'function') {
          throw new TypeErrorC("Failed to execute 'start' on 'IdleDetector': The provided value is not of type 'IdleOptions'.");
        }
        if (options !== undefined && options !== null) {
          signal = options.signal;
          if (signal !== undefined && !(AbortSignalC !== null && signal instanceof AbortSignalC)) {
            throw new TypeErrorC("Failed to execute 'start' on 'IdleDetector': Failed to read the 'signal' property from 'IdleOptions': Failed to convert value to 'AbortSignal'.");
          }
          const raw = options.threshold;
          if (raw !== undefined) {
            const n = +raw;
            if (!Number.isFinite(n)) throw new TypeErrorC("Failed to execute 'start' on 'IdleDetector': Failed to read the 'threshold' property from 'IdleOptions': Value is not of type 'unsigned long long'.");
            const t = Math.trunc(n);
            if (t < 0 || t >= 18446744073709551616) throw new TypeErrorC("Failed to execute 'start' on 'IdleDetector': Failed to read the 'threshold' property from 'IdleOptions': Value is outside the 'unsigned long long' value range.");
            threshold = t;
          }
        }
        // Idle Detection start(): a threshold under one minute would let a page tell more than the user agrees to.
        if (threshold < MIN_THRESHOLD) throw new TypeErrorC("Failed to execute 'start' on 'IdleDetector': Minimum threshold is 60000 ms.");
      } catch (e) {
        return PromiseC.reject(e);
      }
      if (!native.active()) return PromiseC.reject(dom('The document is not fully active.', 'InvalidStateError'));
      if (!native.allowed()) return PromiseC.reject(dom('Idle detection is disabled in this document by permissions policy.', 'SecurityError'));
      if (native.permission() !== 'granted') return PromiseC.reject(dom('Idle detection permission is not granted.', 'NotAllowedError'));
      if (st.phase !== 'new') return PromiseC.reject(dom('Idle detector is already started.', 'InvalidStateError'));
      if (signal !== undefined && signal.aborted) return PromiseC.reject(signal.reason);
      st.phase = 'starting';
      st.threshold = threshold;
      return new PromiseC((resolve, reject) => {
        let onAbort = null;
        if (signal !== undefined) {
          onAbort = () => {
            const wasStarting = st.phase === 'starting';
            stop(st);
            if (wasStarting) reject(signal.reason);
          };
          apply(addListener, signal, ['abort', onAbort, { once: true }]);
        }
        // The first state is read in a task of its own: start() never fires an event synchronously.
        setTimer(st, 0, () => {
          st.timer = 0;
          if (st.phase !== 'starting') return;
          if (!native.active()) { stop(st); reject(dom('The document is not fully active.', 'InvalidStateError')); return; }
          st.phase = 'started';
          st.screen = 'unlocked';
          resolve();
          watch(st);
        }, false);
      });
    }
  }

  if (isWindow) {
    // [Exposed=Window] static: the permission the page would be asked for. A prompt cannot be shown and its answer
    // is not known, so the state stays what it was; asking for it without transient activation is refused.
    const statics = {
      requestPermission() {
        if (!native.active()) return PromiseC.reject(dom('The document is not fully active.', 'InvalidStateError'));
        if (!native.allowed()) return PromiseC.reject(dom('Idle detection is disabled in this document by permissions policy.', 'SecurityError'));
        const state = native.permission();
        if (state === 'prompt' && !native.consumeActivation()) {
          return PromiseC.reject(dom('Requesting the idle-detection permission needs a user gesture.', 'NotAllowedError'));
        }
        return PromiseC.resolve(state);
      },
    };
    defineProperty(IdleDetector, 'requestPermission', { value: statics.requestPermission, writable: true, enumerable: true, configurable: true });
  }

  // WebIDL: attributes and operations are enumerable, the interface prototype object is tagged.
  defineProperty(IdleDetector.prototype, Symbol.toStringTag, { value: 'IdleDetector', configurable: true });
  for (const k of O.getOwnPropertyNames(IdleDetector.prototype)) {
    if (k === 'constructor') continue;
    const d = O.getOwnPropertyDescriptor(IdleDetector.prototype, k);
    d.enumerable = true;
    defineProperty(IdleDetector.prototype, k, d);
  }

  return { IdleDetector };
});
