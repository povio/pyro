// requestIdleCallback's IdleDeadline (w3c/requestidlecallback), made on a
// window's first idle callback or first read of `IdleDeadline`. `now` is the
// window's performance.now() clock; `make(start, length, didTimeout)` makes the
// argument of one callback for an idle period of `length` ms that began at `start`.
// `brands` is a WeakMap of the engine's root context, shared by every window of the agent: a deadline is branded
// there, not with a private field of this module's class, so `IdleDeadline.prototype.timeRemaining.call(deadline)`
// of another window's interface works on it, with the clock of the window the deadline was made in. (It lives in the
// root context, which no page reaches, and an entry goes with its deadline.)
(function (now, cap, brands) {
  "use strict";
  const token = Symbol("IdleDeadline");
  class IdleDeadline {
    constructor(key, start, length, didTimeout) {
      if (key !== token) throw new TypeError("Illegal constructor");
      brands.set(this, { now, cap, start, length, didTimeout });
    }
    timeRemaining() {
      const d = brands.get(this);
      if (d === undefined) throw new TypeError("Illegal invocation");
      if (d.didTimeout) return 0;
      // length - elapsed, not (start + length) - now: the sum rounds, and a
      // result a few ulps above the 50 ms cap breaks `timeRemaining() <= 50`.
      // Also clamp dynamically against newly scheduled timers / rAF frames.
      const elapsed = d.now() - d.start;
      const remaining = Math.min(d.length - (elapsed > 0 ? elapsed : 0), d.cap());
      return remaining > 0 ? remaining : 0;
    }
    get didTimeout() {
      const d = brands.get(this);
      if (d === undefined) throw new TypeError("Illegal invocation");
      return d.didTimeout;
    }
  }
  const proto = IdleDeadline.prototype;
  // WebIDL: operations and attributes are enumerable; no constructor.
  for (const key of ["timeRemaining", "didTimeout"]) {
    const desc = Object.getOwnPropertyDescriptor(proto, key);
    desc.enumerable = true;
    Object.defineProperty(proto, key, desc);
  }
  Object.defineProperty(proto, Symbol.toStringTag, { value: "IdleDeadline", configurable: true });
  Object.defineProperty(IdleDeadline, "length", { value: 0 });
  return {
    IdleDeadline,
    make: (start, length, didTimeout) => new IdleDeadline(token, start, length, didTimeout),
  };
})
