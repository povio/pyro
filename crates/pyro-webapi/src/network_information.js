// Network Information and Save-Data for one realm, window or worker (https://wicg.github.io/netinfo/,
// https://wicg.github.io/savedata/): `navigator.connection`. A headless browser has no radio to
// ask and no data-saver setting, so the connection is what desktop Chrome reports when it has no
// measurement: effectiveType "4g", rtt 100, downlink 1.6 (Mbit/s), saveData false; and, which Chrome
// leaves out on desktop, the spec's answers for a connection of unknown kind: type "unknown",
// downlinkMax Infinity. The values never change, so `change` is never fired.
(function () {
  'use strict';
  const token = Symbol('pyro');
  const O = Object;
  const TypeErrorC = TypeError;
  const WeakMapC = WeakMap;
  const apply = Reflect.apply;
  const target = EventTarget.prototype;
  const add = target.addEventListener;
  const slots = new WeakMapC();
  const state = (o) => {
    const s = slots.get(o);
    if (s === undefined) throw new TypeErrorC('Illegal invocation');
    return s;
  };

  class NetworkInformation extends EventTarget {
    // No declared parameter: a constructor-less interface object has length 0 (WebIDL).
    constructor(...args) {
      if (args[0] !== token) throw new TypeErrorC("Failed to construct 'NetworkInformation': Illegal constructor");
      super();
      slots.set(this, { handler: null, listener: null });
    }
    // The spec's values for a connection the user agent cannot tell the kind of: "unknown" and an unbounded
    // maximum downlink (desktop Chrome leaves both attributes out, the IDL has them).
    get type() { state(this); return 'unknown'; }
    get effectiveType() { state(this); return '4g'; }
    get downlinkMax() { state(this); return Infinity; }
    get downlink() { state(this); return 1.6; }
    get rtt() { state(this); return 100; }
    get saveData() { state(this); return false; }
    get onchange() { return state(this).handler; }
    set onchange(value) {
      const s = state(this);
      s.handler = (typeof value === 'object' && value !== null) || typeof value === 'function' ? value : null;
      // One listener serves the attribute, registered when it is first set (event handler IDL
      // attribute: it runs in the order it was first assigned among the other listeners).
      if (s.handler !== null && s.listener === null) {
        s.listener = (event) => {
          const h = s.handler;
          if (typeof h === 'function') apply(h, this, [event]);
        };
        apply(add, this, ['change', s.listener]);
      }
    }
  }
  for (const k of O.getOwnPropertyNames(NetworkInformation.prototype)) {
    if (k === 'constructor') continue;
    const d = O.getOwnPropertyDescriptor(NetworkInformation.prototype, k);
    d.enumerable = true;
    O.defineProperty(NetworkInformation.prototype, k, d);
  }
  O.defineProperty(NetworkInformation.prototype, Symbol.toStringTag, { value: 'NetworkInformation', configurable: true });

  return { NetworkInformation, connection: new NetworkInformation(token) };
});
