// Presentation API, controlling user agent (https://w3c.github.io/presentation-api/) for one window realm:
// Presentation (`navigator.presentation`), PresentationRequest, PresentationAvailability, PresentationConnection
// and the two connection events. A headless Pyro has no presentation display (no Cast or DIAL discovery, no
// second screen, no receiving browsing context), so what is real here is the API's own state machine as headless
// Chrome runs it with no display: every display availability is `false` and never changes, start() rejects
// NotFoundError once a user gesture has asked for a chooser, and no presentation exists to reconnect to. A
// PresentationConnection can therefore never be created by this realm (its constructor is illegal and neither
// start() nor reconnect() ever resolves); the interface exists as the type of `connectionavailable` events.
//   native.active() -> fully active;
//   native.activation() -> transient user activation; native.resolve(...urls) -> the constructor's verdict (a number,
//   see presentation.rs): script here only maps it to the exception, because everything this file captures is what the
//   page left of its intrinsics.
(function (native) {
  'use strict';
  const token = Symbol('pyro');
  const O = Object;
  const TypeErrorC = TypeError;
  const PromiseC = Promise;
  const DOMExceptionC = DOMException;
  const EventC = Event;
  const EventTargetC = EventTarget;
  const apply = Reflect.apply;
  const iterator = Symbol.iterator;
  const dom = (message, name) => new DOMExceptionC(message, name);
  const illegal = (name) => new TypeErrorC(`Failed to construct '${name}': Illegal constructor`);
  const invocation = (what, cls) => new TypeErrorC(`Failed to execute '${what}' on '${cls}': Illegal invocation`);
  const isObj = (v) => v !== null && (typeof v === 'object' || typeof v === 'function');
  // WebIDL members are enumerable; class syntax makes them not.
  const idl = (cls) => {
    for (const k of O.getOwnPropertyNames(cls.prototype)) {
      if (k === 'constructor') continue;
      const d = O.getOwnPropertyDescriptor(cls.prototype, k);
      d.enumerable = true;
      O.defineProperty(cls.prototype, k, d);
    }
    O.defineProperty(cls.prototype, Symbol.toStringTag, { value: cls.name, configurable: true });
  };
  // The internal slots of an instance, or the TypeError a method called on anything else throws.
  const slots = (map, self, what, cls) => {
    const d = isObj(self) ? map.get(self) : undefined;
    if (d === undefined) throw invocation(what, cls);
    return d;
  };
  const getterSlots = (map, self, name, cls) => {
    const d = isObj(self) ? map.get(self) : undefined;
    if (d === undefined) throw new TypeErrorC(`Failed to read the '${name}' property from '${cls}': Illegal invocation`);
    return d;
  };
  // Event handler IDL attributes: one listener per object, holding the handler's current value.
  function handler(proto, type, map, cls) {
    const handlers = new WeakMap();
    O.defineProperty(proto, 'on' + type, O.getOwnPropertyDescriptor({
      get ['on' + type]() { getterSlots(map, this, 'on' + type, cls); return handlers.get(this)?.value ?? null; },
      set ['on' + type](v) {
        getterSlots(map, this, 'on' + type, cls);
        const old = handlers.get(this);
        if (!isObj(v)) {
          if (old) { this.removeEventListener(type, old.fn); handlers.delete(this); }
        } else if (old) old.value = v;
        else {
          const entry = { value: v, fn: (e) => { if (typeof entry.value === 'function') apply(entry.value, this, [e]); } };
          handlers.set(this, entry);
          this.addEventListener(type, entry.fn);
        }
      },
    }, 'on' + type));
  }

  // ---- PresentationAvailability -------------------------------------------------------------------------
  // `value` is "the presentation display availability for the request's URLs": with no display to discover
  // it is false, and no `change` event can follow.
  const availabilities = new WeakMap();
  class PresentationAvailability extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('PresentationAvailability');
      super();
      availabilities.set(this, { value: false });
    }
    get value() { return getterSlots(availabilities, this, 'value', 'PresentationAvailability').value; }
  }
  handler(PresentationAvailability.prototype, 'change', availabilities, 'PresentationAvailability');

  // ---- PresentationConnection ---------------------------------------------------------------------------
  const connections = new WeakMap();
  const BINARY_TYPES = ['blob', 'arraybuffer'];
  class PresentationConnection extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('PresentationConnection');
      super();
      connections.set(this, { id: '', url: '', state: 'connecting', binaryType: 'arraybuffer' });
    }
    get id() { return getterSlots(connections, this, 'id', 'PresentationConnection').id; }
    get url() { return getterSlots(connections, this, 'url', 'PresentationConnection').url; }
    get state() { return getterSlots(connections, this, 'state', 'PresentationConnection').state; }
    get binaryType() { return getterSlots(connections, this, 'binaryType', 'PresentationConnection').binaryType; }
    set binaryType(v) {
      const st = getterSlots(connections, this, 'binaryType', 'PresentationConnection');
      v = String(v);
      if (BINARY_TYPES.includes(v)) st.binaryType = v; // an invalid enum value is ignored
    }
    // "Closing a presentation connection": only a connecting or connected connection closes.
    close() {
      const st = slots(connections, this, 'close', 'PresentationConnection');
      if (st.state !== 'connecting' && st.state !== 'connected') return;
      st.state = 'closed';
      this.dispatchEvent(new PresentationConnectionCloseEvent('close', { reason: 'closed', message: '' }));
    }
    // "Terminating a presentation": only a connected connection terminates.
    terminate() {
      const st = slots(connections, this, 'terminate', 'PresentationConnection');
      if (st.state !== 'connected') return;
      st.state = 'terminated';
      this.dispatchEvent(new EventC('terminate'));
    }
    send(data) {
      const st = slots(connections, this, 'send', 'PresentationConnection');
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'send' on 'PresentationConnection': 1 argument required, but only 0 present.");
      // "send a message": a connection that is not `connected` throws InvalidStateError. (A connected one needs
      // a session with a presentation display, which this realm never has.)
      if (st.state !== 'connected') throw dom("Failed to execute 'send' on 'PresentationConnection': The presentation connection is not connected.", 'InvalidStateError');
    }
  }
  for (const type of ['connect', 'close', 'terminate', 'message']) {
    handler(PresentationConnection.prototype, type, connections, 'PresentationConnection');
  }

  // ---- events -------------------------------------------------------------------------------------------
  const availableEvents = new WeakMap(), closeEvents = new WeakMap();
  class PresentationConnectionAvailableEvent extends EventC {
    constructor(type, eventInitDict) {
      const what = "Failed to construct 'PresentationConnectionAvailableEvent'";
      if (arguments.length < 2) throw new TypeErrorC(`${what}: 2 arguments required, but only ${arguments.length} present.`);
      if (!isObj(eventInitDict)) throw new TypeErrorC(`${what}: The provided value is not of type 'PresentationConnectionAvailableEventInit'.`);
      const connection = eventInitDict.connection;
      if (connection === undefined) throw new TypeErrorC(`${what}: Failed to read the 'connection' property from 'PresentationConnectionAvailableEventInit': Required member is undefined.`);
      if (!isObj(connection) || !connections.has(connection)) throw new TypeErrorC(`${what}: Failed to read the 'connection' property from 'PresentationConnectionAvailableEventInit': Failed to convert value to 'PresentationConnection'.`);
      super(type, eventInitDict);
      availableEvents.set(this, { connection });
    }
    get connection() { return getterSlots(availableEvents, this, 'connection', 'PresentationConnectionAvailableEvent').connection; }
  }
  const CLOSE_REASONS = ['error', 'closed', 'wentaway'];
  class PresentationConnectionCloseEvent extends EventC {
    constructor(type, eventInitDict) {
      const what = "Failed to construct 'PresentationConnectionCloseEvent'";
      if (arguments.length < 2) throw new TypeErrorC(`${what}: 2 arguments required, but only ${arguments.length} present.`);
      if (!isObj(eventInitDict)) throw new TypeErrorC(`${what}: The provided value is not of type 'PresentationConnectionCloseEventInit'.`);
      if (eventInitDict.reason === undefined) throw new TypeErrorC(`${what}: Failed to read the 'reason' property from 'PresentationConnectionCloseEventInit': Required member is undefined.`);
      const reason = String(eventInitDict.reason);
      if (!CLOSE_REASONS.includes(reason)) throw new TypeErrorC(`${what}: Failed to read the 'reason' property from 'PresentationConnectionCloseEventInit': The provided value '${reason}' is not a valid enum value of type PresentationConnectionCloseReason.`);
      const message = eventInitDict.message === undefined ? '' : String(eventInitDict.message);
      super(type, eventInitDict);
      closeEvents.set(this, { reason, message });
    }
    get reason() { return getterSlots(closeEvents, this, 'reason', 'PresentationConnectionCloseEvent').reason; }
    get message() { return getterSlots(closeEvents, this, 'message', 'PresentationConnectionCloseEvent').message; }
  }

  // ---- PresentationRequest ------------------------------------------------------------------------------
  const requests = new WeakMap();
  class PresentationRequest extends EventTargetC {
    constructor(urls) {
      const what = "Failed to construct 'PresentationRequest'";
      if (arguments.length < 1) throw new TypeErrorC(`${what}: 1 argument required, but only 0 present.`);
      // WebIDL overload: an iterable object is the sequence<USVString>, anything else is converted to USVString.
      // (At most 1001 entries are read: the native verdict is NotSupportedError for more than 1000.)
      const list = [];
      if (isObj(urls) && typeof urls[iterator] === 'function') {
        for (const u of urls) {
          list[list.length] = u;
          if (list.length > 1000) break;
        }
      } else {
        list[0] = urls;
      }
      // 6.2.1: sandbox, empty list, parsing, the supported schemes and mixed content, all decided natively.
      switch (native.resolve(...list)) {
        case 0: break;
        case 1: throw dom(`${what}: a URL can't be resolved to a valid URL.`, 'SyntaxError');
        case 2: throw dom(`${what}: Presentation of an insecure URL from a secure context is prohibited.`, 'SecurityError');
        case 4: throw dom(`${what}: The document is sandboxed and lacks the 'allow-presentation' flag.`, 'SecurityError');
        default: throw dom(`${what}: No supported presentation URL was provided.`, 'NotSupportedError');
      }
      super();
      requests.set(this, { availability: null });
    }
    // 6.3.3 start(): the steps up to the display chooser.
    start() {
      let st;
      try { st = slots(requests, this, 'start', 'PresentationRequest'); } catch (e) { return PromiseC.reject(e); }
      if (!native.active()) return PromiseC.reject(dom("Failed to execute 'start' on 'PresentationRequest': The document is not fully active.", 'InvalidStateError'));
      // Step 3: the algorithm must be triggered by user activation.
      if (!native.activation()) return PromiseC.reject(dom("Failed to execute 'start' on 'PresentationRequest': PresentationRequest::start() requires user gesture.", 'InvalidAccessError'));
      // The chooser lists presentation displays; with none "the user agent rejects with NotFoundError".
      return PromiseC.reject(dom("Failed to execute 'start' on 'PresentationRequest': There is no presentation display available.", 'NotFoundError'));
    }
    // 6.3.4 reconnect(): a presentation is reconnectable only if a connection to it was made; none was.
    reconnect(presentationId) {
      let st;
      try { st = slots(requests, this, 'reconnect', 'PresentationRequest'); } catch (e) { return PromiseC.reject(e); }
      if (arguments.length < 1) return PromiseC.reject(new TypeErrorC("Failed to execute 'reconnect' on 'PresentationRequest': 1 argument required, but only 0 present."));
      String(presentationId);
      if (!native.active()) return PromiseC.reject(dom("Failed to execute 'reconnect' on 'PresentationRequest': The document is not fully active.", 'InvalidStateError'));
      return PromiseC.reject(dom("Failed to execute 'reconnect' on 'PresentationRequest': Cannot reconnect to a presentation that does not exist.", 'NotFoundError'));
    }
    // 6.3.5 getAvailability(): a new promise per call, all resolving with the request's one availability object.
    getAvailability() {
      let st;
      try { st = slots(requests, this, 'getAvailability', 'PresentationRequest'); } catch (e) { return PromiseC.reject(e); }
      if (!native.active()) return PromiseC.reject(dom("Failed to execute 'getAvailability' on 'PresentationRequest': The document is not fully active.", 'InvalidStateError'));
      if (st.availability === null) st.availability = new PresentationAvailability(token);
      return PromiseC.resolve(st.availability);
    }
  }
  handler(PresentationRequest.prototype, 'connectionavailable', requests, 'PresentationRequest');

  // ---- Presentation -------------------------------------------------------------------------------------
  const presentations = new WeakMap();
  class Presentation {
    constructor(...args) {
      if (args[0] !== token) throw illegal('Presentation');
      presentations.set(this, { defaultRequest: null });
    }
    get defaultRequest() { return getterSlots(presentations, this, 'defaultRequest', 'Presentation').defaultRequest; }
    set defaultRequest(v) {
      const st = getterSlots(presentations, this, 'defaultRequest', 'Presentation');
      if (v === undefined || v === null) st.defaultRequest = null;
      else if (isObj(v) && requests.has(v)) st.defaultRequest = v;
      else throw new TypeErrorC("Failed to set the 'defaultRequest' property on 'Presentation': The provided value is not of type 'PresentationRequest'.");
    }
    // A controlling browsing context has no receiver.
    get receiver() { getterSlots(presentations, this, 'receiver', 'Presentation'); return null; }
  }

  // The receiving side's interfaces exist in Chrome's controlling pages too; no instance can be made, and
  // `navigator.presentation.receiver` is null outside a receiving browsing context.
  const receivers = new WeakMap(), lists = new WeakMap();
  class PresentationReceiver {
    constructor(...args) {
      if (args[0] !== token) throw illegal('PresentationReceiver');
      receivers.set(this, {});
    }
    get connectionList() { getterSlots(receivers, this, 'connectionList', 'PresentationReceiver'); return PromiseC.reject(dom('Not a receiving browsing context.', 'InvalidStateError')); }
  }
  class PresentationConnectionList extends EventTargetC {
    constructor(...args) {
      if (args[0] !== token) throw illegal('PresentationConnectionList');
      super();
      lists.set(this, { connections: O.freeze([]) });
    }
    get connections() { return getterSlots(lists, this, 'connections', 'PresentationConnectionList').connections; }
  }
  handler(PresentationConnectionList.prototype, 'connectionavailable', lists, 'PresentationConnectionList');

  for (const C of [PresentationReceiver, PresentationConnectionList, Presentation, PresentationRequest, PresentationAvailability, PresentationConnection,
    PresentationConnectionAvailableEvent, PresentationConnectionCloseEvent]) idl(C);

  return {
    presentation: new Presentation(token),
    Presentation, PresentationRequest, PresentationAvailability, PresentationConnection,
    PresentationConnectionAvailableEvent, PresentationConnectionCloseEvent, PresentationReceiver, PresentationConnectionList,
  };
})
