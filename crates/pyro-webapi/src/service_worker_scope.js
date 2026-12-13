// The ServiceWorkerGlobalScope's script-level part, made once when a service
// worker's realm is created (service workers are rare, so this costs nothing
// for pages). `native` crosses to the browser thread or answers fetches:
//   query(kind, a, b) -> id: an asynchronous browser-thread request
//     ('skipWaiting', 'claim', 'matchAll' (includeUncontrolled, type), 'get'
//     (clientId), 'unregister', 'update', 'preload' (op, value: the registration's
//     NavigationPreloadManager)), answered by reply(id, ok, json).
//   postToClient(clientId, message, options) structured-serializes now.
//   respondCheck(value) -> 'ok' | 'not-response' | 'error' | 'used': what `respondWith` may do with it.
//   respondHead(fetchId, response), respondChunk(fetchId, bytes), respondEnd(fetchId): the response
//   to an intercepted request, event by event (a worker that goes away between head and end
//   truncates the body). The head (type, status, status text, URL, headers) is read from the
//   Response's own native state, never from properties script can replace.
//   respondOpaque(fetchId, response) -> whether the native side relays the body of an opaque
//   response itself (head, bytes, end): its bytes never become a script-visible value.
//   passthrough(fetchId), failFetch(fetchId, reason), startRace(fetchId) (the static router's
//   race source: the network request starts now, the first good response wins)
//   startPreload(fetchId): the navigation preload request of a job with `preload` (the header
//   value) starts; preloadDone(id, response) / preloadFailed(id, message) are called back
//   hasFetchHandler(): whether the global has a `fetch` listener (addRoutes needs one for some sources)
//   done(kind, ok): the install or activate event's lifetime promises settled.
// `info`: {scope, scriptURL, registrationId, versionId, updateViaCache, registration (the registration's
// snapshot JSON when the version started)}. postToVersion(versionId, message, options): another version
// of the registration, through the browser thread.
(function (native, info) {
  'use strict';
  const token = Symbol('pyro');
  const O = Object;
  const defineProperty = O.defineProperty;
  const freeze = O.freeze;
  const parse = JSON.parse;
  const PromiseC = Promise;
  const all = PromiseC.all.bind(PromiseC);
  const resolved = (v) => PromiseC.resolve(v);
  const queueMicrotaskC = typeof queueMicrotask === 'function' ? queueMicrotask : (f) => { PromiseC.resolve().then(f); };
  const EventC = Event;
  const EventTargetC = EventTarget;
  const DOMExceptionC = DOMException;
  const TypeErrorC = TypeError;
  const ResponseC = Response;
  const RequestC = Request;
  const URLPatternC = typeof URLPattern === 'function' ? URLPattern : undefined;
  const responseBody = O.getOwnPropertyDescriptor(ResponseC.prototype, 'body').get;
  const getReader = ReadableStream.prototype.getReader;
  const readerRead = ReadableStreamDefaultReader.prototype.read;
  const readerCancel = ReadableStreamDefaultReader.prototype.cancel;
  const illegal = (name) => new TypeErrorC(`Failed to construct '${name}': Illegal constructor`);
  const tag = (C, name) => defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  const global = (name, value) =>
    defineProperty(self, name, { value, writable: true, enumerable: false, configurable: true });

  // -- Browser-thread queries -------------------------------------------------
  const pending = new Map();
  const query = (kind, a, b, c, d) =>
    new PromiseC((resolve, reject) => {
      const id = native.query(kind, a, b, c, d);
      pending.set(id, { resolve, reject });
    });
  function reply(id, ok, json, name, message) {
    const p = pending.get(id);
    if (!p) return;
    pending.delete(id);
    if (ok) p.resolve(json === undefined || json === '' ? undefined : parse(json));
    else p.reject(name === 'TypeError' ? new TypeErrorC(message) : new DOMExceptionC(message, name));
  }
  function replyValue(id, value) {
    const p = pending.get(id);
    if (!p) return;
    pending.delete(id);
    p.resolve(value);
  }

  // -- Events -------------------------------------------------------------------
  const extendData = new WeakMap();
  class ExtendableEvent extends EventC {
    constructor(type) {
      const [, init] = arguments;
      super(type, init);
      extendData.set(this, { promises: [], dispatching: false, pendingCount: 0 });
    }
    waitUntil(promise) {
      const d = extendData.get(this);
      if (!d) throw new TypeErrorC("Illegal invocation");
      if (arguments.length === 0) throw new TypeErrorC("Failed to execute 'waitUntil' on 'ExtendableEvent': 1 argument required, but only 0 present.");
      // Events this scope dispatches are made here (script-constructed, so
      // `isTrusted` reads false); one a page script made cannot be extended.
      if (!d.internal) throw new DOMExceptionC("Failed to execute 'waitUntil' on 'ExtendableEvent': The event is not trusted.", 'InvalidStateError');
      if (!d.dispatching && d.pendingCount === 0) {
        throw new DOMExceptionC("Failed to execute 'waitUntil' on 'ExtendableEvent': The event handler is already finished and no extend lifetime promises are outstanding.", 'InvalidStateError');
      }
      const trackActivity = this.type !== 'install' && this.type !== 'activate';
      if (trackActivity && d.pendingCount === 0) native.eventActivity(1);
      d.pendingCount++;
      const p = resolved(promise);
      // "Upon fulfillment or rejection of promise, queue a microtask to decrement the pending
      // promises count": a waitUntil() made by a handler of the same settlement still sees it.
      const done = () => {
        queueMicrotaskC(() => {
          d.pendingCount--;
          if (trackActivity && d.pendingCount === 0) native.eventActivity(-1);
        });
      };
      p.then(done, done);
      d.promises.push(p);
    }
  }
  tag(ExtendableEvent, 'ExtendableEvent');

  const fetchData = new WeakMap();
  class FetchEvent extends ExtendableEvent {
    constructor(type, init) {
      if (arguments.length < 2) throw new TypeErrorC("Failed to construct 'FetchEvent': 2 arguments required, but only " + arguments.length + ' present.');
      if (init === null || typeof init !== 'object' || !(init.request instanceof RequestC)) {
        throw new TypeErrorC("Failed to construct 'FetchEvent': Failed to read the 'request' property from 'FetchEventInit': Required member is undefined.");
      }
      super(type, init);
      // `handled` is the page's promise when the init gives one; this scope's events own theirs
      // and settle it when the response is known (see `settleFetch`).
      let handled = init.handled;
      let handledSettlers = null;
      if (!(handled instanceof PromiseC)) {
        handled = new PromiseC((resolve, reject) => { handledSettlers = { resolve, reject }; });
        // Rejected for a network error, never an unhandled rejection of the worker.
        handled.then(undefined, () => {});
      }
      fetchData.set(this, {
        request: init.request,
        clientId: init.clientId === undefined ? '' : String(init.clientId),
        resultingClientId: init.resultingClientId === undefined ? '' : String(init.resultingClientId),
        handled,
        handledSettlers,
        preloadResponse: init.preloadResponse === undefined ? resolved(undefined) : resolved(init.preloadResponse),
        response: null,
        responded: false,
        event: this,
      });
    }
    get request() { const d = fetchData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.request; }
    get clientId() { const d = fetchData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.clientId; }
    get resultingClientId() { const d = fetchData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.resultingClientId; }
    get replacesClientId() {
      if (!fetchData.has(this)) throw new TypeErrorC('Illegal invocation');
      return '';
    }
    get handled() { const d = fetchData.get(this); if (!d) return PromiseC.reject(new TypeErrorC('Illegal invocation')); return d.handled; }
    get preloadResponse() { const d = fetchData.get(this); if (!d) return PromiseC.reject(new TypeErrorC('Illegal invocation')); return d.preloadResponse; }
    respondWith(r) {
      const d = fetchData.get(this);
      const e = extendData.get(this);
      if (!d) throw new TypeErrorC('Illegal invocation');
      if (arguments.length === 0) throw new TypeErrorC("Failed to execute 'respondWith' on 'FetchEvent': 1 argument required, but only 0 present.");
      if (!e.dispatching) {
        throw new DOMExceptionC("Failed to execute 'respondWith' on 'FetchEvent': The event handler is already finished.", 'InvalidStateError');
      }
      if (d.responded) {
        throw new DOMExceptionC("Failed to execute 'respondWith' on 'FetchEvent': The event has already been responded to.", 'InvalidStateError');
      }
      d.responded = true;
      this.preventDefault();
      const p = resolved(r);
      d.response = p;
      this.waitUntil(p);
      this.stopImmediatePropagation();
    }
  }
  tag(FetchEvent, 'FetchEvent');

  // -- Static routing API (InstallEvent.addRoutes) ---------------------------------
  // https://w3c.github.io/ServiceWorker/#dom-installevent-addroutes . The rules live in this
  // worker's realm, so they belong to this version (a new version registers its own).
  const ROUTER_MAX_DEPTH = 10;
  const ROUTER_MAX_COUNT = 1024;
  const ROUTER_MODES = ['navigate', 'same-origin', 'no-cors', 'cors'];
  const ROUTER_DESTINATIONS = ['', 'audio', 'audioworklet', 'document', 'embed', 'font', 'frame', 'iframe', 'image', 'json', 'manifest', 'object', 'paintworklet', 'report', 'script', 'sharedworker', 'style', 'track', 'video', 'worker', 'xslt'];
  const ROUTER_STATUSES = ['running', 'not-running'];
  const ROUTER_METHODS = ['DELETE', 'GET', 'HEAD', 'OPTIONS', 'POST', 'PUT'];
  const TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
  const routerRules = [];
  let routerCount = 0;

  const routerEnum = (value, allowed, what) => {
    const v = String(value);
    if (!allowed.includes(v)) throw new TypeErrorC(`Failed to execute 'addRoutes' on 'InstallEvent': The provided value '${v}' is not a valid enum value of type ${what}.`);
    return v;
  };
  const routerMethod = (value) => {
    const v = String(value);
    for (let i = 0; i < v.length; i++) {
      if (v.charCodeAt(i) > 0xff) throw new TypeErrorC("Failed to execute 'addRoutes' on 'InstallEvent': The provided requestMethod is not a ByteString.");
    }
    if (!TOKEN.test(v)) throw new TypeErrorC('Failed to execute \'addRoutes\' on \'InstallEvent\': requestMethod is not a valid HTTP method token.');
    const upper = v.toUpperCase();
    if (upper === 'CONNECT' || upper === 'TRACE' || upper === 'TRACK') throw new TypeErrorC(`Failed to execute 'addRoutes' on 'InstallEvent': '${v}' is a forbidden method.`);
    return ROUTER_METHODS.includes(upper) ? upper : v;
  };
  // A URLPattern a string or dictionary denotes is relative to the worker's script URL; one
  // that is constructed already is used as it is.
  const routerPattern = (value) => {
    if (URLPatternC === undefined) throw new TypeErrorC('URLPattern is not supported');
    if (value instanceof URLPatternC) return value;
    if (value !== null && typeof value === 'object') {
      const init = {};
      for (const key of ['baseURL', 'hash', 'hostname', 'password', 'pathname', 'port', 'protocol', 'search', 'username']) {
        if (value[key] !== undefined) init[key] = value[key];
      }
      if (init.baseURL === undefined) init.baseURL = info.scriptURL;
      return new URLPatternC(init);
    }
    return new URLPatternC(String(value), info.scriptURL);
  };

  // A condition as a function of (request, runningStatus). `budget.left` counts the
  // conditions the registry may still take.
  function routerCondition(raw, depth, budget) {
    if (raw === null || typeof raw !== 'object') throw new TypeErrorC("Failed to execute 'addRoutes' on 'InstallEvent': a condition must be a dictionary.");
    if (depth > ROUTER_MAX_DEPTH) throw new TypeErrorC("Failed to execute 'addRoutes' on 'InstallEvent': the condition nests deeper than the limit.");
    if (--budget.left < 0) throw new TypeErrorC("Failed to execute 'addRoutes' on 'InstallEvent': too many router conditions.");
    const has = (key) => raw[key] !== undefined;
    const tests = [];
    const request = ['urlPattern', 'requestMethod', 'requestMode', 'requestDestination', 'runningStatus'].filter(has);
    if (has('or') || has('not')) {
      if (request.length > 0 || (has('or') && has('not'))) {
        throw new TypeErrorC("Failed to execute 'addRoutes' on 'InstallEvent': 'or' and 'not' cannot be combined with other conditions.");
      }
      if (has('or')) {
        if (raw.or === null || typeof raw.or[Symbol.iterator] !== 'function') throw new TypeErrorC("Failed to execute 'addRoutes' on 'InstallEvent': 'or' must be a sequence.");
        const subs = Array.from(raw.or, (sub) => routerCondition(sub, depth + 1, budget));
        return (r, status) => subs.some((sub) => sub(r, status));
      }
      const sub = routerCondition(raw.not, depth + 1, budget);
      return (r, status) => !sub(r, status);
    }
    if (request.length === 0) throw new TypeErrorC("Failed to execute 'addRoutes' on 'InstallEvent': a condition must have at least one member.");
    if (has('urlPattern')) {
      const pattern = routerPattern(raw.urlPattern);
      tests.push((r) => pattern.test(r.url));
    }
    if (has('requestMethod')) {
      const method = routerMethod(raw.requestMethod);
      tests.push((r) => r.method === method);
    }
    if (has('requestMode')) {
      const mode = routerEnum(raw.requestMode, ROUTER_MODES, 'RequestMode');
      tests.push((r) => r.mode === mode);
    }
    if (has('requestDestination')) {
      const destination = routerEnum(raw.requestDestination, ROUTER_DESTINATIONS, 'RequestDestination');
      tests.push((r) => r.destination === destination);
    }
    if (has('runningStatus')) {
      const wanted = routerEnum(raw.runningStatus, ROUTER_STATUSES, 'RunningStatus');
      tests.push((r, status) => status === wanted);
    }
    return (r, status) => tests.every((test) => test(r, status));
  }

  function routerSource(raw) {
    if (raw === undefined) throw new TypeErrorC("Failed to execute 'addRoutes' on 'InstallEvent': a rule needs a source.");
    if (raw !== null && typeof raw === 'object') {
      return { type: 'cache', cacheName: raw.cacheName === undefined ? undefined : String(raw.cacheName) };
    }
    const v = String(raw);
    switch (v) {
      case 'network': return { type: 'network' };
      case 'cache': return { type: 'cache', cacheName: undefined };
      case 'fetch-event':
      case 'race-network-and-fetch-handler':
        // These need the worker's fetch handler.
        if (!native.hasFetchHandler()) throw new TypeErrorC(`Failed to execute 'addRoutes' on 'InstallEvent': the '${v}' source needs a fetch event handler.`);
        return { type: v === 'fetch-event' ? 'fetch-event' : 'race' };
      default:
        throw new TypeErrorC(`Failed to execute 'addRoutes' on 'InstallEvent': The provided value '${v}' is not a valid router source.`);
    }
  }

  class InstallEvent extends ExtendableEvent {
    constructor(type) {
      const [, init] = arguments;
      super(type, init);
    }
    addRoutes(rules) {
      try {
        if (!extendData.has(this) || !(this instanceof InstallEvent)) throw new TypeErrorC('Illegal invocation');
        if (arguments.length === 0) throw new TypeErrorC("Failed to execute 'addRoutes' on 'InstallEvent': 1 argument required, but only 0 present.");
        if (!extendData.get(this).internal || workerData.get(me).state !== 'installing') {
          throw new DOMExceptionC("Failed to execute 'addRoutes' on 'InstallEvent': Router rules can only be added while the service worker is installing.", 'InvalidStateError');
        }
        let list;
        if (rules !== null && typeof rules === 'object' && typeof rules[Symbol.iterator] === 'function') list = Array.from(rules);
        else if (rules === undefined || rules === null || typeof rules === 'object') list = [rules === null ? undefined : rules];
        else throw new TypeErrorC("Failed to execute 'addRoutes' on 'InstallEvent': The provided value is not a RouterRule or a sequence of them.");
        const budget = { left: ROUTER_MAX_COUNT - routerCount };
        const parsed = list.map((rule) => {
          if (rule === undefined || rule === null || typeof rule !== 'object' || rule.condition === undefined) {
            throw new TypeErrorC("Failed to execute 'addRoutes' on 'InstallEvent': a rule needs a condition and a source.");
          }
          const condition = routerCondition(rule.condition, 0, budget);
          return { matches: condition, source: routerSource(rule.source) };
        });
        // All or none of the rules register.
        for (const rule of parsed) routerRules.push(rule);
        routerCount = ROUTER_MAX_COUNT - budget.left;
        return resolved(undefined);
      } catch (error) {
        return PromiseC.reject(error);
      }
    }
  }
  tag(InstallEvent, 'InstallEvent');

  const messageData = new WeakMap();
  class ExtendableMessageEvent extends ExtendableEvent {
    constructor(type) {
      const [, init] = arguments;
      super(type, init);
      const i = init || {};
      // WebIDL: `(Client or ServiceWorker or MessagePort)? source = null`, `sequence<MessagePort> ports = []`.
      const source = i.source === undefined ? null : i.source;
      if (source !== null && !(clientData.has(source) || workerData.has(source) || source instanceof MessagePort)) {
        throw new TypeErrorC("Failed to construct 'ExtendableMessageEvent': Failed to read the 'source' property from 'ExtendableMessageEventInit': The provided value is neither a Client, a ServiceWorker nor a MessagePort.");
      }
      let ports = [];
      if (i.ports !== undefined) {
        if (i.ports === null || typeof i.ports !== 'object' || typeof i.ports[Symbol.iterator] !== 'function') {
          throw new TypeErrorC("Failed to construct 'ExtendableMessageEvent': Failed to read the 'ports' property from 'ExtendableMessageEventInit': The provided value cannot be converted to a sequence.");
        }
        ports = Array.from(i.ports);
        for (const port of ports) {
          if (!(port instanceof MessagePort)) {
            throw new TypeErrorC("Failed to construct 'ExtendableMessageEvent': Failed to read the 'ports' property from 'ExtendableMessageEventInit': Failed to convert a value to 'MessagePort'.");
          }
        }
      }
      messageData.set(this, {
        data: i.data === undefined ? null : i.data,
        origin: i.origin === undefined ? '' : String(i.origin),
        lastEventId: i.lastEventId === undefined ? '' : String(i.lastEventId),
        source,
        ports: freeze(ports),
      });
    }
    get data() { const d = messageData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.data; }
    get origin() { const d = messageData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.origin; }
    get lastEventId() { const d = messageData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.lastEventId; }
    get source() { const d = messageData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.source; }
    get ports() { const d = messageData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.ports; }
  }
  tag(ExtendableMessageEvent, 'ExtendableMessageEvent');

  // -- Clients ------------------------------------------------------------------
  const clientData = new WeakMap();
  class Client {
    constructor() {
      const [t, c] = arguments;
      if (t !== token) throw illegal('Client');
      clientData.set(this, c);
    }
    get id() { const d = clientData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.id; }
    get url() { const d = clientData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.url; }
    get type() { const d = clientData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.type; }
    get frameType() { const d = clientData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.frameType; }
    get lifecycleState() { if (!clientData.has(this)) throw new TypeErrorC('Illegal invocation'); return 'active'; }
    postMessage(message) {
      const options = arguments[1];
      const d = clientData.get(this);
      if (!d) throw new TypeErrorC('Illegal invocation');
      if (arguments.length === 0) {
        throw new TypeErrorC("Failed to execute 'postMessage' on 'Client': 1 argument required, but only 0 present.");
      }
      native.postToClient(d.id, message, options, Boolean(d.reserved));
    }
  }
  tag(Client, 'Client');
  const windowClientAncestors = new WeakMap();
  class WindowClient extends Client {
    constructor() {
      const [t, c] = arguments;
      super(t, c);
      windowClientAncestors.set(this, freeze(Array.isArray(c.ancestorOrigins) ? c.ancestorOrigins.slice() : []));
    }
    get visibilityState() { const d = clientData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.visibilityState; }
    get focused() { const d = clientData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.focused; }
    get ancestorOrigins() {
      if (!windowClientAncestors.has(this)) throw new TypeErrorC('Illegal invocation');
      return windowClientAncestors.get(this);
    }
    focus() {
      if (!windowClientAncestors.has(this)) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      return PromiseC.reject(new DOMExceptionC("Failed to execute 'focus' on 'WindowClient': Not allowed to focus a window.", 'InvalidAccessError'));
    }
    navigate(url) {
      if (!windowClientAncestors.has(this)) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      if (arguments.length === 0) {
        return PromiseC.reject(new TypeErrorC("Failed to execute 'navigate' on 'WindowClient': 1 argument required, but only 0 present."));
      }
      let parsed;
      try {
        parsed = new URL(String(url), self.location.href);
      } catch (e) {
        return PromiseC.reject(new TypeErrorC("Failed to execute 'navigate' on 'WindowClient': Invalid URL."));
      }
      if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
        return PromiseC.reject(new TypeErrorC("Failed to execute 'navigate' on 'WindowClient': Cannot navigate to " + parsed.href));
      }
      return query('navigate', clientData.get(this).id, parsed.href)
        .then(c => (c === null ? null : new WindowClient(token, c)));
    }
  }
  tag(WindowClient, 'WindowClient');
  const client = (c) => (c === null ? undefined : c.type === 'window' ? new WindowClient(token, c) : new Client(token, c));

  class Clients {
    constructor() {
      const [t] = arguments;
      if (t !== token) throw illegal('Clients');
    }
    get(id) {
      if (this !== clients) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      if (arguments.length === 0) {
        return PromiseC.reject(new TypeErrorC("Failed to execute 'get' on 'Clients': 1 argument required, but only 0 present."));
      }
      return query('get', String(id)).then(client);
    }
    matchAll(options = undefined) {
      if (this !== clients) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      const o = options === undefined || options === null ? {} : options;
      const type = o.type === undefined ? 'window' : String(o.type);
      if (!['window', 'worker', 'sharedworker', 'all'].includes(type)) {
        return PromiseC.reject(new TypeErrorC(`Failed to execute 'matchAll' on 'Clients': The provided value '${type}' is not a valid enum value of type ClientType.`));
      }
      return query('matchAll', !!o.includeUncontrolled, type).then((list) => list.map(client));
    }
    openWindow(url) {
      if (this !== clients) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      if (arguments.length === 0) return PromiseC.reject(new TypeErrorC("Failed to execute 'openWindow' on 'Clients': 1 argument required, but only 0 present."));
      void url;
      return PromiseC.reject(new TypeErrorC("Failed to execute 'openWindow' on 'Clients': Opening windows is not supported."));
    }
    claim() {
      if (this !== clients) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      return query('claim').then(() => undefined);
    }
  }
  tag(Clients, 'Clients');
  const clients = new Clients(token);

  // -- The worker's own objects ---------------------------------------------------
  const workerData = new WeakMap();
  class ServiceWorker extends EventTargetC {
    constructor() {
      const [t, d] = arguments; // WebIDL: the interface object's length is 0
      if (t !== token) throw illegal('ServiceWorker');
      super();
      defineProperty(this, Symbol.toStringTag, { value: 'ServiceWorker', configurable: true });
      workerData.set(this, d);
    }
    get scriptURL() { const d = workerData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.scriptURL; }
    get state() { const d = workerData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.state; }
    postMessage(message) {
      const [, options] = arguments;
      const d = workerData.get(this);
      if (d === undefined) throw new TypeErrorC('Illegal invocation');
      if (arguments.length === 0) throw new TypeErrorC("ServiceWorker.postMessage requires a message.");
      if (d.id === info.versionId) native.postToSelf(message, options);
      // Another version of this registration, through the browser thread; a redundant one is gone.
      else if (d.state !== 'redundant') native.postToVersion(d.id, message, options);
    }
  }
  for (const k of ['scriptURL', 'state']) {
    defineProperty(ServiceWorker.prototype, k, { enumerable: true });
  }
  tag(ServiceWorker, 'ServiceWorker');
  const me = new ServiceWorker(token, { id: info.versionId, scriptURL: info.scriptURL, state: 'parsed' });

  const managers = new WeakMap();
  let pushMgr = null;
  let indexManager = null;
  let paymentMgr = null;
  class ServiceWorkerRegistration extends EventTargetC {
    constructor() {
      const [t] = arguments;
      if (t !== token) throw illegal('ServiceWorkerRegistration');
      super();
      defineProperty(this, Symbol.toStringTag, { value: 'ServiceWorkerRegistration', configurable: true });
    }
    get cookies() {
      if (this !== registration) throw illegal('ServiceWorkerRegistration.cookies');
      if (!managers.has(this)) managers.set(this, native.cookieManager());
      return managers.get(this);
    }
    get scope() { if (this !== registration) throw new TypeErrorC('Illegal invocation'); return info.scope; }
    get updateViaCache() { if (this !== registration) throw new TypeErrorC('Illegal invocation'); return info.updateViaCache; }
    get installing() { if (this !== registration) throw new TypeErrorC('Illegal invocation'); return slots.installing; }
    get waiting() { if (this !== registration) throw new TypeErrorC('Illegal invocation'); return slots.waiting; }
    get active() { if (this !== registration) throw new TypeErrorC('Illegal invocation'); return slots.active; }
    get navigationPreload() { if (this !== registration) throw new TypeErrorC('Illegal invocation'); return navigationPreload; }
    get backgroundFetch() { if (this !== registration) throw illegal('ServiceWorkerRegistration.backgroundFetch'); return null; }
    get sync() { if (this !== registration) throw illegal('ServiceWorkerRegistration.sync'); return null; }
    get periodicSync() { if (this !== registration) throw illegal('ServiceWorkerRegistration.periodicSync'); return null; }
    get pushManager() {
      if (this !== registration) throw illegal('ServiceWorkerRegistration.pushManager');
      if (!pushMgr) pushMgr = native.makePushManager();
      return pushMgr;
    }
    get paymentManager() {
      if (this !== registration) throw illegal('ServiceWorkerRegistration.paymentManager');
      if (!paymentMgr) {
        paymentMgr = O.create(O.prototype);
        defineProperty(paymentMgr, Symbol.toStringTag, { value: 'PaymentManager', configurable: true });
      }
      return paymentMgr;
    }
    get index() {
      if (this !== registration) throw illegal('ServiceWorkerRegistration.index');
      if (!indexManager) {
        indexManager = native.makeContentIndex({
          scope: info.scope,
          baseURL: self.location ? self.location.href : info.scope,
          add(entry) {
            if (!slots.active) {
              return PromiseC.reject(new TypeErrorC("Failed to execute 'add' on 'ContentIndex': No active registration available."));
            }
            return query('contentIndexAdd', entry.id, JSON.stringify(entry)).then(() => undefined);
          },
          delete(id) {
            return query('contentIndexDelete', id).then(() => undefined);
          },
          getAll() {
            return query('contentIndexGetAll').then((list) => (Array.isArray(list) ? list : []));
          },
        });
      }
      return indexManager;
    }
    update() {
      if (this !== registration) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      return query('update').then(() => registration);
    }
    unregister() {
      if (this !== registration) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      return query('unregister');
    }
    showNotification(title, options = undefined) {
      if (this !== registration) return PromiseC.reject(illegal('ServiceWorkerRegistration.showNotification'));
      if (arguments.length < 1) {
        return PromiseC.reject(new TypeErrorC("Failed to execute 'showNotification' on 'ServiceWorkerRegistration': 1 argument required, but only 0 present."));
      }
      const t = String(title);
      const o = options == null ? {} : options;
      const opts = {
        dir: o.dir === undefined ? 'auto' : String(o.dir),
        lang: o.lang === undefined ? '' : String(o.lang),
        body: o.body === undefined ? '' : String(o.body),
        tag: o.tag === undefined ? '' : String(o.tag),
        timestamp: o.timestamp === undefined ? Date.now() : +o.timestamp,
        renotify: !!o.renotify,
        silent: o.silent == null ? null : !!o.silent,
        requireInteraction: !!o.requireInteraction,
      };
      if (o.image !== undefined) opts.image = String(o.image);
      if (o.icon !== undefined) opts.icon = String(o.icon);
      if (o.badge !== undefined) opts.badge = String(o.badge);
      if (o.navigate !== undefined) opts.navigate = String(o.navigate);
      if (o.actions !== undefined && typeof o.actions[Symbol.iterator] === 'function') {
        opts.actions = Array.from(o.actions, (act) => {
          const entry = { action: String(act.action ?? ''), title: String(act.title ?? '') };
          if (act.icon !== undefined) entry.icon = String(act.icon);
          if (act.navigate !== undefined) entry.navigate = String(act.navigate);
          return entry;
        });
      }
      return query('showNotification', t, opts.tag, JSON.stringify(opts), o.data).then(() => undefined);
    }
    getNotifications(filter = undefined) {
      if (this !== registration) return PromiseC.reject(illegal('ServiceWorkerRegistration.getNotifications'));
      const tag = filter != null && filter.tag !== undefined ? String(filter.tag) : '';
      return query('getNotifications', tag).then((result) => {
        const stored = Array.isArray(result) ? result : [];
        const proto = globalThis.Notification ? globalThis.Notification.prototype : O.prototype;
        return stored.map((item) => {
          const opts = item.options || {};
          const n = O.create(proto);
          const props = {
            title: item.title,
            dir: opts.dir ?? 'auto',
            lang: opts.lang ?? '',
            body: opts.body ?? '',
            navigate: opts.navigate ?? '',
            tag: opts.tag ?? '',
            image: opts.image ?? '',
            icon: opts.icon ?? '',
            badge: opts.badge ?? '',
            timestamp: opts.timestamp ?? 0,
            renotify: !!opts.renotify,
            silent: opts.silent ?? null,
            requireInteraction: !!opts.requireInteraction,
            data: opts.data === undefined ? null : opts.data,
            actions: O.freeze(Array.isArray(opts.actions) ? opts.actions.map((a) => O.freeze({ ...a })) : []),
          };
          for (const k of O.keys(props)) {
            defineProperty(n, k, { value: props[k], enumerable: true, configurable: true });
          }
          let closed = false;
          defineProperty(n, 'close', {
            value: function close() {
              if (closed) return;
              closed = true;
              query('closeNotification', item.id).catch(() => {});
              queueMicrotaskC(() => {
                const d = dispatch(new NotificationEvent('notificationclose', { notification: n }));
                queueMicrotaskC(closeDispatch);
                settled(d).catch(() => {});
              });
            },
            configurable: true,
            writable: true,
          });
          return n;
        });
      });
    }
  }
  for (const k of ['cookies', 'backgroundFetch', 'sync', 'periodicSync', 'pushManager', 'paymentManager', 'index', 'showNotification', 'getNotifications']) {
    defineProperty(ServiceWorkerRegistration.prototype, k, { enumerable: true });
  }
  tag(ServiceWorkerRegistration, 'ServiceWorkerRegistration');
  const registration = new ServiceWorkerRegistration(token);
  const slots = { installing: null, waiting: null, active: null };
  const dispatchEventC = EventTargetC.prototype.dispatchEvent;
  // The ServiceWorker objects of this realm by version id (this worker's own is `me`): the slots of
  // `registration` and the `source` of a message from another version.
  const versions = new Map([[info.versionId, me]]);
  const versionOf = (v) => {
    if (v === null || v === undefined) return null;
    let worker = versions.get(v.id);
    if (worker === undefined) {
      worker = new ServiceWorker(token, { id: v.id, scriptURL: v.scriptURL, state: v.state });
      versions.set(v.id, worker);
    }
    return worker;
  };
  // The browser thread's snapshot of the registration (Registration::json): installing, waiting and
  // active are what `registration` shows, the workers whose state moved fire `statechange` (after
  // every slot is in place), and `updatefound` follows when a worker started installing. The
  // worker's own first state change (parsed -> installing) is silent: nothing can listen yet, as
  // a page's new ServiceWorker object has none.
  let snapshotSeq = -1;
  function registrationState(json, updateFound) {
    const r = parse(json);
    if (r.seq < snapshotSeq) return;
    snapshotSeq = r.seq;
    const moved = [];
    const present = new Set();
    for (const slot of ['installing', 'waiting', 'active']) {
      const v = r[slot];
      const worker = versionOf(v);
      slots[slot] = worker;
      if (worker === null) continue;
      present.add(worker);
      const d = workerData.get(worker);
      if (d.state !== v.state) {
        const was = d.state;
        d.state = v.state;
        if (was !== 'parsed') moved.push(worker);
      }
    }
    // A version no slot holds any more (replaced, or failed to install) is redundant.
    for (const [id, worker] of versions) {
      if (worker === me || present.has(worker)) continue;
      const d = workerData.get(worker);
      if (d.state !== 'redundant') {
        d.state = 'redundant';
        moved.push(worker);
      }
      versions.delete(id);
    }
    for (const worker of moved) dispatchEventC.call(worker, new EventC('statechange'));
    if (updateFound) dispatchEventC.call(registration, new EventC('updatefound'));
  }
  registrationState(info.registration, false);
  // `registration.navigationPreload`: the registration's state lives on the browser thread
  // (queries), as the page's manager reaches it.
  const preloadOp = (manager, op, value) => {
    if (manager !== navigationPreload) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
    return query('preload', op, value).then((state) => state);
  };
  class NavigationPreloadManager {
    constructor() {
      const [t] = arguments;
      if (t !== token) throw illegal('NavigationPreloadManager');
    }
    enable() { return preloadOp(this, 'enable'); }
    disable() { return preloadOp(this, 'disable'); }
    setHeaderValue(value) {
      if (this !== navigationPreload) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      if (arguments.length === 0) {
        return PromiseC.reject(new TypeErrorC("Failed to execute 'setHeaderValue' on 'NavigationPreloadManager': 1 argument required, but only 0 present."));
      }
      // ByteString, and a header value: no NUL, CR or LF.
      const v = String(value);
      for (let i = 0; i < v.length; i++) {
        const c = v.charCodeAt(i);
        if (c > 0xff || c === 0 || c === 10 || c === 13) {
          return PromiseC.reject(new TypeErrorC("Failed to execute 'setHeaderValue' on 'NavigationPreloadManager': The provided value is not a valid header value."));
        }
      }
      return preloadOp(this, 'setHeaderValue', v);
    }
    getState() { return preloadOp(this, 'getState'); }
  }
  tag(NavigationPreloadManager, 'NavigationPreloadManager');
  const navigationPreload = new NavigationPreloadManager(token);

  // -- Dispatch -------------------------------------------------------------------
  // An event's dispatch flag stays set until the microtask checkpoint after its listeners ran
  // (respondWith() and waitUntil() are allowed from a microtask of the handler); Rust calls
  // `closeDispatch` once the call that dispatched returned, which drained the microtasks.
  let open = [];
  const dispatch = (event, trusted = false, originKey = undefined) => {
    const d = extendData.get(event);
    d.internal = true;
    d.dispatching = true;
    open.push(d);
    if (trusted) native.dispatchTrustedEvent(event, originKey);
    else self.dispatchEvent(event);
    return d;
  };
  function closeEntry(d) {
    d.dispatching = false;
    if (d.after !== undefined) {
      const after = d.after;
      d.after = undefined;
      after();
    }
  }
  function closeDispatch() {
    const list = open;
    open = [];
    for (const d of list) {
      closeEntry(d);
    }
  }
  // Lifetime promises, including ones added while they settle: wait for ALL to settle
  // before deciding whether any rejected (SW spec "Wait Until").
  const settled = (d) => {
    const check = (idx, failed) => {
      if (idx >= d.promises.length) {
        return failed ? PromiseC.reject() : resolved(undefined);
      }
      const batch = d.promises.slice(idx);
      let anyFailed = failed;
      return all(batch.map(p => p.then(() => {}, () => { anyFailed = true; })))
        .then(() => check(idx + batch.length, anyFailed));
    };
    return check(0, false);
  };

  let activePending = null;
  function lifecycle(kind) {
    const d = dispatch(kind === 'install' ? new InstallEvent(kind) : new ExtendableEvent(kind));
    const done = settled(d).then(() => native.done(kind, true), () => native.done(kind, kind === 'activate'));
    if (kind === 'activate') {
      activePending = done;
      done.finally(() => { if (activePending === done) activePending = null; });
    }
  }

  // -- The fetch pipeline ----------------------------------------------------------
  // `dispatchFetch(job)` is called by Rust (`service_worker_scope::fetch`) for each
  // request a controlled client (or a navigation) sends through this worker:
  //   job = {id, request, clientId, resultingClientId, isNavigation, preload}
  // `request` is a `Request`; `id` is the key of the native `FetchJob` (answered by
  // `native.respondHead/respondChunk/respondEnd`, `passthrough` or `failFetch`).
  // Three stages, each a hook for the lanes that build on this:
  //   route(job)       -> a source: 'network' | 'cache' | 'fetch-event' | 'race'
  //                       (sw-1: the static router's rules; sw-3 decides here whether the
  //                       navigation preload starts: it needs `job.preload`, `native.fetchRoute(id)`
  //                       is the hook for natives it adds)
  //   fire(job)        -> builds the FetchEvent, dispatches it, returns its fetchData record
  //                       (sw-2: FetchEvent semantics: handled, preloadResponse from job.preload,
  //                       event init, waitUntil lifetime of the event past the response)
  //   settle(job, d)   -> turns d.response into native calls (sw-2: stream the body with
  //                       respondChunk as the Response's reader yields instead of `arrayBuffer`,
  //                       and failFetch after the head means a truncated body: Rust's Drop of the job)
  // The browser-side half is `LoadRoute::dispatch` (service_worker.rs), which builds the
  // native `FetchJob`; sw-3 adds `preload` to `LoadRoute`/`FetchJob` there.
  // The head is the Response's own: its type, status, status text, URL and headers come from its
  // native state (an opaque-redirect response hides its redirect from script, not from the
  // navigation it answers, which follows the `Location` it names), whatever properties, prototypes
  // or Proxies script put around it.
  const sendHead = (id, response) => { native.respondHead(id, response); };

  // Response bodies being streamed to the page, by fetch id: the page cancelling its side
  // (`cancelFetch`, from the browser thread) cancels the body's reader here.
  const streaming = new Map();
  function cancelFetch(id) {
    const entry = streaming.get(id);
    if (entry === undefined) return;
    streaming.delete(id);
    entry.cancelled = true;
    if (entry.reader === null) return;
    try { readerCancel.call(entry.reader).then(undefined, () => {}); } catch (e) { /* already released */ }
  }

  // The body, chunk by chunk as the Response's reader yields: head first, then each Uint8Array,
  // then the end. A chunk of another type errors the page's body (`failFetch` after the head is
  // a truncated body, not a network error before it). The reader is taken before the head goes,
  // so a locked body is the network error `respondWith` wants.
  function stream(id, response) {
    // An opaque response has no `body` for script, but its bytes are the page's: the native side
    // sends the head, the bytes once they have arrived, and the end (a page that cancels drops the
    // job, which ends it). No script-visible value holds them.
    if (native.respondOpaque(id, response)) return;
    const body = responseBody.call(response);
    const reader = body === null ? null : getReader.call(body);
    sendHead(id, response);
    if (reader === null) {
      native.respondEnd(id);
      return;
    }
    const entry = { reader, cancelled: false };
    streaming.set(id, entry);
    (async () => {
      for (;;) {
        const result = await readerRead.call(reader);
        if (entry.cancelled) return;
        if (result.done) break;
        const chunk = result.value;
        if (!(chunk instanceof Uint8Array)) throw new TypeErrorC('respondWith() was given a Response whose body has a chunk that is not a Uint8Array');
        if (chunk.byteLength > 0) native.respondChunk(id, chunk);
      }
      streaming.delete(id);
      native.respondEnd(id);
    })().then(undefined, (error) => {
      if (entry.cancelled) return;
      streaming.delete(id);
      try { readerCancel.call(reader, error).then(undefined, () => {}); } catch (e) { /* released */ }
      native.failFetch(id, String(error && error.message || error));
    });
  }

  // Which source answers `job`: the first static router rule (addRoutes) its request matches, in
  // registration order; without one, the fetch handlers. Always evaluated here, with or without a
  // fetch handler. This worker is running, since it is evaluating.
  function route(job) {
    for (const rule of routerRules) {
      if (rule.matches(job.request, 'running')) return { source: rule.source, matched: true };
    }
    return { source: { type: 'fetch-event' }, matched: false };
  }

  // The 'cache' source: a match in the (named) cache answers; no entry or a failing lookup is the
  // network's, not the fetch handler's.
  function fromCache(job, source) {
    const options = source.cacheName === undefined ? {} : { cacheName: source.cacheName };
    native.setRouterTiming(job.id, 'cache', 'cache', true, true);
    self.caches.match(job.request, options).then((response) => {
      if (response === undefined) {
        native.setRouterTiming(job.id, 'cache', 'network', true, true);
        native.passthrough(job.id);
      } else {
        settle(job, { response: resolved(response) });
      }
    }, () => {
      native.setRouterTiming(job.id, 'cache', 'network', true, true);
      native.passthrough(job.id);
    });
  }

  // The `fetch` event for `job`, dispatched; null when it cannot be made (the request
  // then goes to the network). The record returned is the event's `fetchData`.
  function fire(job, preloadResponse) {
    let event;
    try {
      event = new FetchEvent('fetch', { request: job.request, clientId: job.clientId, resultingClientId: job.resultingClientId, preloadResponse, cancelable: true });
    } catch (e) {
      return null;
    }
    dispatch(event);
    return fetchData.get(event);
  }

  // The navigation preload (https://w3c.github.io/ServiceWorker/#navigation-preload): `job.preload`
  // is the header value when the registration has it enabled for this GET navigation, and then the
  // network request starts now, beside the handler (`native.startPreload`); `preloadResponse` is the
  // promise of its Response (a network error rejects it), undefined when there is no preload.
  const preloads = new Map();
  function startPreload(job) {
    if (typeof job.preload !== 'string' || !native.hasFetchHandler()) return resolved(undefined);
    const promise = new PromiseC((resolve, reject) => { preloads.set(job.id, { resolve, reject }); });
    if (!native.startPreload(job.id)) {
      preloads.delete(job.id);
      return resolved(undefined);
    }
    // A preload nobody asked for that failed is not the worker's unhandled rejection.
    promise.then(undefined, () => {});
    return promise;
  }
  function preloadDone(id, response) {
    const entry = preloads.get(id);
    if (entry === undefined) return;
    preloads.delete(id);
    entry.resolve(response);
  }
  function preloadFailed(id, message) {
    const entry = preloads.get(id);
    if (entry === undefined) return;
    preloads.delete(id);
    entry.reject(new DOMExceptionC(message, 'NetworkError'));
  }

  // Shared race-network response for `fetch(event.request)` inside a `race-network-and-fetch-handler`
  // fetch handler so unmodified requests reuse the racing network fetch instead of hitting the server twice.
  const raceRequests = new WeakMap();
  const raceWaiters = new Map();
  function takeRaceResponse(id) {
    const ready = native.takeRaceResponse(id);
    if (ready !== null) {
      return ready.ok ? resolved(ready.response) : rejected(new TypeErrorC(ready.error));
    }
    return new PromiseC((resolve, reject) => {
      raceWaiters.set(id, { resolve, reject });
    });
  }
  function raceDone(id, response) {
    const entry = raceWaiters.get(id);
    if (entry === undefined) return;
    raceWaiters.delete(id);
    entry.resolve(response);
  }
  function raceFailed(id, message) {
    const entry = raceWaiters.get(id);
    if (entry === undefined) return;
    raceWaiters.delete(id);
    entry.reject(new TypeErrorC(message));
  }
  const reflectApply = Reflect.apply;
  const workerProto = typeof WorkerGlobalScope === 'function' ? WorkerGlobalScope.prototype : null;
  const fetchDesc = workerProto ? O.getOwnPropertyDescriptor(workerProto, 'fetch') : null;
  const origFetch = fetchDesc && typeof fetchDesc.value === 'function' ? fetchDesc.value : globalThis.fetch;
  if (typeof origFetch === 'function') {
    const wrappedFetch = function fetch(input) {
      if (arguments.length === 1 && raceRequests.has(input) && (this === undefined || this === globalThis || this instanceof WorkerGlobalScope)) {
        const id = raceRequests.get(input);
        raceRequests.delete(input);
        return takeRaceResponse(id);
      }
      return reflectApply(origFetch, this, arguments);
    };
    if (workerProto && fetchDesc) {
      defineProperty(workerProto, 'fetch', {
        value: wrappedFetch,
        writable: fetchDesc.writable,
        enumerable: fetchDesc.enumerable,
        configurable: fetchDesc.configurable,
      });
    } else {
      globalThis.fetch = wrappedFetch;
    }
  }

  // `FetchEvent.handled`: resolved when the event's outcome is known and good, rejected for a
  // network error (a canceled event nobody answered, an invalid or rejected `respondWith` value).
  function handledSettled(d, error) {
    const settlers = d.handledSettlers;
    if (!settlers) return;
    d.handledSettlers = null;
    if (error === undefined) settlers.resolve(undefined);
    else settlers.reject(error);
  }

  // The `respondWith` promise's response, handed to the native side.
  function settle(job, d) {
    const id = job.id;
    native.observeFetch(id);
    d.response.then(
      (response) => {
        // `respondHead` / `respondOpaque` decide again on the Response's native state at that moment;
        // this only refuses early, before the worker takes the body's reader.
        const check = native.respondCheck(response);
        if (check === 'not-response') throw new TypeErrorC('respondWith() was given a value that is not a Response');
        if (check === 'error') throw new TypeErrorC('respondWith() was given a network error');
        if (check === 'used') throw new TypeErrorC('respondWith() was given a Response whose body was used');
        handledSettled(d);
        stream(id, response);
      },
    ).then(undefined, (error) => {
      handledSettled(d, error);
      native.failFetch(id, String(error && error.message || error));
    });
  }

  // What the handlers' outcome means once the microtask checkpoint after them is over (a
  // `respondWith()` call may come from a microtask): the response, a network error when the event
  // was canceled and nobody answered, otherwise the network's answer.
  function decide(job, d) {
    if (d.responded) {
      settle(job, d);
    } else if (d.event.defaultPrevented) {
      handledSettled(d, new TypeErrorC('The fetch event was canceled without a response'));
      native.failFetch(job.id, 'The fetch event was canceled without a response');
    } else {
      if (job.bodyFromStream) {
        const reqBody = job.request && job.request.body;
        if (reqBody !== null && reqBody !== undefined) {
          if (job.request.bodyUsed || reqBody.locked) {
            handledSettled(d, new TypeErrorC('The fetch event fell back to network with a used request body'));
            native.failFetch(job.id, 'The fetch event fell back to network with a used request body');
            return;
          }
          reqBody.cancel().then(() => {}, () => {});
        }
      }
      handledSettled(d);
      native.passthrough(job.id);
    }
  }

  function dispatchFetch(job) {
    if (activePending !== null) {
      activePending.then(() => {
        dispatchFetch(job);
        if (open.length > 0) {
          const batch = open.splice(0, open.length);
          PromiseC.resolve().then(() => {
            for (const d of batch) closeEntry(d);
          });
        }
      });
      return;
    }
    native.markFetchStart(job.id);
    const { source, matched } = route(job);
    const hasRules = routerRules.length > 0;
    if (source.type === 'network') {
      if (hasRules) native.setRouterTiming(job.id, 'network', 'network', false, true);
      native.passthrough(job.id);
      return;
    }
    if (source.type === 'cache') {
      fromCache(job, source);
      return;
    }
    if (hasRules) {
      const matchedName = !matched ? '' : source.type === 'race' ? 'race-network-and-fetch-handler' : 'fetch-event';
      const finalName = !matched ? '' : 'fetch-event';
      native.setRouterTiming(job.id, matchedName, finalName, false, false);
    }
    // 'race': the network request starts before the handler runs (it may run long); the native
    // side answers with the first good response, and `passthrough` below means "the network's".
    if (source.type === 'race') {
      native.startRace(job.id);
      raceRequests.set(job.request, job.id);
    }
    const d = fire(job, startPreload(job));
    if (source.type === 'race') {
      raceRequests.delete(job.request);
      native.dropRaceResponse(job.id);
    }
    if (d === null) {
      native.passthrough(job.id);
      return;
    }
    extendData.get(d.event).after = () => decide(job, d);
  }

  // null: this worker itself; {worker}: another version of the registration; else a client.
  const sourceOf = (source) => (source === null ? me : source.worker !== undefined ? versionOf(source.worker) : client(source));

  function dispatchMessage(data, ports, source, origin, originKey) {
    const event = new ExtendableMessageEvent('message', {
      data,
      origin,
      ports: ports || [],
      source: sourceOf(source),
    });
    dispatch(event, true, originKey);
  }

  function dispatchMessageError(source, origin, originKey) {
    const event = new ExtendableMessageEvent('messageerror', { origin, source: sourceOf(source) });
    dispatch(event, true, originKey);
  }

  // Background Fetch & Payment Handler ExtendableEvent subclasses
  const bgFetchEventData = new WeakMap();
  class BackgroundFetchEvent extends ExtendableEvent {
    constructor(type, init) {
      if (arguments.length < 2) throw new TypeErrorC(`Failed to construct 'BackgroundFetchEvent': 2 arguments required, but only ${arguments.length} present.`);
      if (init === null || init === undefined || typeof init !== 'object' || !init.registration) {
        throw new TypeErrorC("Failed to construct 'BackgroundFetchEvent': Required member 'registration' is missing.");
      }
      super(type, init);
      defineProperty(this, Symbol.toStringTag, { value: 'BackgroundFetchEvent', configurable: true });
      bgFetchEventData.set(this, init.registration);
    }
    get registration() {
      const r = bgFetchEventData.get(this);
      if (r === undefined) throw new TypeErrorC("Failed to execute 'registration' on 'BackgroundFetchEvent': Illegal invocation");
      return r;
    }
  }
  tag(BackgroundFetchEvent, 'BackgroundFetchEvent');

  const bgFetchUiUpdated = new WeakSet();
  class BackgroundFetchUpdateUIEvent extends BackgroundFetchEvent {
    constructor(type, init) {
      if (arguments.length < 2) throw new TypeErrorC(`Failed to construct 'BackgroundFetchUpdateUIEvent': 2 arguments required, but only ${arguments.length} present.`);
      super(type, init);
      defineProperty(this, Symbol.toStringTag, { value: 'BackgroundFetchUpdateUIEvent', configurable: true });
    }
    updateUI(options = undefined) {
      if (!(this instanceof BackgroundFetchUpdateUIEvent)) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      const d = extendData.get(this);
      if (!d || !d.internal || (!d.dispatching && d.pendingCount === 0)) {
        return PromiseC.reject(new DOMExceptionC("Failed to execute 'updateUI' on 'BackgroundFetchUpdateUIEvent': The event is not active.", 'InvalidStateError'));
      }
      if (bgFetchUiUpdated.has(this)) {
        return PromiseC.reject(new DOMExceptionC("Failed to execute 'updateUI' on 'BackgroundFetchUpdateUIEvent': updateUI() may only be called once.", 'InvalidStateError'));
      }
      bgFetchUiUpdated.add(this);
      void options;
      return PromiseC.resolve(undefined);
    }
  }
  tag(BackgroundFetchUpdateUIEvent, 'BackgroundFetchUpdateUIEvent');

  const bgStripUrl = (url, ignoreSearch) => {
    const hashIdx = url.indexOf('#');
    const noHash = hashIdx === -1 ? url : url.slice(0, hashIdx);
    if (!ignoreSearch) return noHash;
    const qIdx = noHash.indexOf('?');
    return qIdx === -1 ? noHash : noHash.slice(0, qIdx);
  };
  const makeSwBgRecord = (rec) => {
    const reqInit = { method: rec.reqMethod, headers: rec.reqHeaders };
    if (rec.reqBody !== null && rec.reqMethod !== 'GET' && rec.reqMethod !== 'HEAD') {
      reqInit.body = rec.reqBody;
    }
    const request = new RequestC(rec.reqUrl, reqInit);
    let cachedResponseReady = null;
    return native.makeBackgroundFetchRecord({
      request,
      get responseReady() {
        if (!cachedResponseReady) {
          cachedResponseReady = rec.ok
            ? PromiseC.resolve(native.makeBgResponse(rec.resUrl, rec.resStatus, rec.resStatusText, rec.resKind, rec.resHeaders, rec.resBody))
            : PromiseC.reject(rec.aborted
                ? new DOMExceptionC('The fetch was aborted.', 'AbortError')
                : new TypeErrorC('Failed to fetch'));
        }
        return cachedResponseReady;
      },
    });
  };
  const matchSwBgRecords = (records, request, options, single) => {
    const opts = options || {};
    const ignoreSearch = !!opts.ignoreSearch;
    const ignoreMethod = !!opts.ignoreMethod;
    let targetUrl = null;
    let targetMethod = 'GET';
    if (request !== undefined) {
      const targetReq = new RequestC(request);
      targetUrl = bgStripUrl(targetReq.url, ignoreSearch);
      targetMethod = targetReq.method;
    }
    const out = [];
    for (const rec of records) {
      if (targetUrl !== null) {
        if (bgStripUrl(rec.reqUrl, ignoreSearch) !== targetUrl) continue;
        if (!ignoreMethod && rec.reqMethod !== targetMethod) continue;
      }
      const record = makeSwBgRecord(rec);
      if (single) return record;
      out.push(record);
    }
    return single ? undefined : out;
  };
  function dispatchBackgroundFetch(meta, rawRecords) {
    const state = {
      id: meta.id,
      uploadTotal: meta.uploadTotal,
      uploaded: meta.uploaded,
      downloadTotal: meta.downloadTotal,
      downloaded: meta.downloaded,
      result: meta.result,
      failureReason: meta.failureReason,
      recordsAvailable: true,
      abort: () => false,
      match: (request, options) => matchSwBgRecords(rawRecords, request, options, true),
      matchAll: (request, options) => matchSwBgRecords(rawRecords, request, options, false),
    };
    const reg = native.makeBackgroundFetchRegistration(state);
    const event = meta.eventType === 'backgroundfetchabort'
      ? new BackgroundFetchEvent(meta.eventType, { registration: reg })
      : new BackgroundFetchUpdateUIEvent(meta.eventType, { registration: reg });
    const d = dispatch(event, true);
    settled(d).then(
      () => native.bgFetchDone(meta.regId, meta.id),
      () => native.bgFetchDone(meta.regId, meta.id),
    );
  }

  class CanMakePaymentEvent extends ExtendableEvent {
    constructor(type, init = undefined) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'CanMakePaymentEvent': 1 argument required.");
      super(type, init);
      defineProperty(this, Symbol.toStringTag, { value: 'CanMakePaymentEvent', configurable: true });
    }
    respondWith(response) {
      if (!(this instanceof CanMakePaymentEvent)) throw new TypeErrorC('Illegal invocation');
      if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'respondWith' on 'CanMakePaymentEvent': 1 argument required.");
      if (!this.isTrusted) throw new DOMExceptionC("Failed to execute 'respondWith' on 'CanMakePaymentEvent': The event is not trusted.", 'InvalidStateError');
      void response;
    }
  }
  tag(CanMakePaymentEvent, 'CanMakePaymentEvent');

  const paymentReqEventData = new WeakMap();
  class PaymentRequestEvent extends ExtendableEvent {
    constructor(type, init = undefined) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'PaymentRequestEvent': 1 argument required.");
      super(type, init);
      defineProperty(this, Symbol.toStringTag, { value: 'PaymentRequestEvent', configurable: true });
      const o = init && typeof init === 'object' ? init : {};
      paymentReqEventData.set(this, {
        topOrigin: o.topOrigin !== undefined ? String(o.topOrigin) : '',
        paymentRequestOrigin: o.paymentRequestOrigin !== undefined ? String(o.paymentRequestOrigin) : '',
        paymentRequestId: o.paymentRequestId !== undefined ? String(o.paymentRequestId) : '',
        methodData: Object.freeze(Array.isArray(o.methodData) ? o.methodData.slice() : []),
        total: o.total ?? null,
        modifiers: Object.freeze(Array.isArray(o.modifiers) ? o.modifiers.slice() : []),
        paymentOptions: o.paymentOptions ?? null,
        shippingOptions: o.shippingOptions !== undefined ? Object.freeze(Array.isArray(o.shippingOptions) ? o.shippingOptions.slice() : []) : null,
      });
    }
    get topOrigin() { const d = paymentReqEventData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.topOrigin; }
    get paymentRequestOrigin() { const d = paymentReqEventData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.paymentRequestOrigin; }
    get paymentRequestId() { const d = paymentReqEventData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.paymentRequestId; }
    get methodData() { const d = paymentReqEventData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.methodData; }
    get total() { const d = paymentReqEventData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.total; }
    get modifiers() { const d = paymentReqEventData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.modifiers; }
    get paymentOptions() { const d = paymentReqEventData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.paymentOptions; }
    get shippingOptions() { const d = paymentReqEventData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.shippingOptions; }
    openWindow(url) {
      if (!paymentReqEventData.has(this)) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      if (arguments.length < 1) return PromiseC.reject(new TypeErrorC("Failed to execute 'openWindow' on 'PaymentRequestEvent': 1 argument required."));
      if (!this.isTrusted) return PromiseC.reject(new DOMExceptionC("Failed to execute 'openWindow' on 'PaymentRequestEvent': The event is not trusted.", 'InvalidStateError'));
      void url;
      return PromiseC.resolve(null);
    }
    changePaymentMethod(methodName, methodDetails = null) { if (!paymentReqEventData.has(this)) return PromiseC.reject(new TypeErrorC('Illegal invocation')); if (arguments.length < 1) return PromiseC.reject(new TypeErrorC("Failed to execute 'changePaymentMethod' on 'PaymentRequestEvent': 1 argument required.")); void methodName; void methodDetails; return PromiseC.resolve(null); }
    changeShippingAddress(addr = undefined) { if (!paymentReqEventData.has(this)) return PromiseC.reject(new TypeErrorC('Illegal invocation')); void addr; return PromiseC.resolve(null); }
    changeShippingOption(opt) { if (!paymentReqEventData.has(this)) return PromiseC.reject(new TypeErrorC('Illegal invocation')); if (arguments.length < 1) return PromiseC.reject(new TypeErrorC("Failed to execute 'changeShippingOption' on 'PaymentRequestEvent': 1 argument required.")); void opt; return PromiseC.resolve(null); }
    respondWith(p) {
      if (!paymentReqEventData.has(this)) throw new TypeErrorC('Illegal invocation');
      if (arguments.length < 1) throw new TypeErrorC('1 argument required.');
      if (!this.isTrusted) throw new DOMExceptionC("Failed to execute 'respondWith' on 'PaymentRequestEvent': The event is not trusted.", 'InvalidStateError');
      void p;
    }
  }
  tag(PaymentRequestEvent, 'PaymentRequestEvent');

  const notifEventData = new WeakMap();
  class NotificationEvent extends ExtendableEvent {
    constructor(type, init) {
      if (arguments.length < 2) throw new TypeErrorC(`Failed to construct 'NotificationEvent': 2 arguments required, but only ${arguments.length} present.`);
      super(type, init);
      if (init === null || typeof init !== 'object' || (globalThis.Notification && !(init.notification instanceof globalThis.Notification))) {
        throw new TypeErrorC("Failed to construct 'NotificationEvent': Failed to read the 'notification' property from 'NotificationEventInit': Required member is not of type 'Notification'.");
      }
      defineProperty(this, Symbol.toStringTag, { value: 'NotificationEvent', configurable: true });
      notifEventData.set(this, {
        notification: init.notification,
        action: init.action === undefined ? '' : String(init.action),
      });
    }
    get notification() { const d = notifEventData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.notification; }
    get action() { const d = notifEventData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.action; }
  }
  tag(NotificationEvent, 'NotificationEvent');

  const contentIndexEventData = new WeakMap();
  class ContentIndexEvent extends ExtendableEvent {
    constructor(type, init) {
      if (arguments.length < 2) throw new TypeErrorC(`Failed to construct 'ContentIndexEvent': 2 arguments required, but only ${arguments.length} present.`);
      if (init == null || typeof init !== 'object') throw new TypeErrorC("Failed to construct 'ContentIndexEvent': The provided value is not of type 'ContentIndexEventInit'.");
      if (init.id === undefined) throw new TypeErrorC("Failed to construct 'ContentIndexEvent': Failed to read the 'id' property from 'ContentIndexEventInit': Required member is undefined.");
      super(type, init);
      defineProperty(this, Symbol.toStringTag, { value: 'ContentIndexEvent', configurable: true });
      contentIndexEventData.set(this, String(init.id));
    }
    get id() {
      const id = contentIndexEventData.get(this);
      if (id === undefined) throw new TypeErrorC('Illegal invocation');
      return id;
    }
  }
  tag(ContentIndexEvent, 'ContentIndexEvent');

  const Uint8ArrayC = Uint8Array;
  const ArrayBufferC = ArrayBuffer;
  const isView = ArrayBufferC.isView;
  const toPushBytes = (data) => {
    if (data instanceof ArrayBufferC) return new Uint8ArrayC(data).slice();
    if (isView(data)) return new Uint8ArrayC(data.buffer, data.byteOffset, data.byteLength).slice();
    return new TextEncoder().encode(String(data));
  };

  const pushMessageData = new WeakMap();
  class PushMessageData {
    constructor() {
      const [t, bytes] = arguments;
      if (t !== token) throw illegal('PushMessageData');
      defineProperty(this, Symbol.toStringTag, { value: 'PushMessageData', configurable: true });
      pushMessageData.set(this, bytes);
    }
    arrayBuffer() {
      const bytes = pushMessageData.get(this);
      if (bytes === undefined) throw new TypeErrorC('Illegal invocation');
      return bytes.slice().buffer;
    }
    blob() {
      const bytes = pushMessageData.get(this);
      if (bytes === undefined) throw new TypeErrorC('Illegal invocation');
      return new Blob([bytes]);
    }
    bytes() {
      const bytes = pushMessageData.get(this);
      if (bytes === undefined) throw new TypeErrorC('Illegal invocation');
      return bytes.slice();
    }
    json() {
      const bytes = pushMessageData.get(this);
      if (bytes === undefined) throw new TypeErrorC('Illegal invocation');
      return parse(new TextDecoder().decode(bytes));
    }
    text() {
      const bytes = pushMessageData.get(this);
      if (bytes === undefined) throw new TypeErrorC('Illegal invocation');
      return new TextDecoder().decode(bytes);
    }
  }
  tag(PushMessageData, 'PushMessageData');

  const pushEventData = new WeakMap();
  class PushEvent extends ExtendableEvent {
    constructor(type, init = undefined) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'PushEvent': 1 argument required, but only 0 present.");
      if (init !== undefined && init !== null && typeof init !== 'object' && typeof init !== 'function') {
        throw new TypeErrorC("Failed to construct 'PushEvent': The provided value is not of type 'PushEventInit'.");
      }
      super(type, init);
      defineProperty(this, Symbol.toStringTag, { value: 'PushEvent', configurable: true });
      const o = init ?? {};
      const data = o.data === undefined || o.data === null ? null : new PushMessageData(token, toPushBytes(o.data));
      let notification = null;
      if (o.notification !== undefined && o.notification !== null) {
        if (globalThis.Notification && !(o.notification instanceof globalThis.Notification)) {
          throw new TypeErrorC("Failed to construct 'PushEvent': Failed to read the 'notification' property from 'PushEventInit': Failed to convert value to 'Notification'.");
        }
        notification = o.notification;
      }
      pushEventData.set(this, { data, notification });
    }
    get data() { const d = pushEventData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.data; }
    get notification() { const d = pushEventData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.notification; }
  }
  tag(PushEvent, 'PushEvent');

  const pushSubChangeEventData = new WeakMap();
  class PushSubscriptionChangeEvent extends ExtendableEvent {
    constructor(type, init = undefined) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'PushSubscriptionChangeEvent': 1 argument required, but only 0 present.");
      if (init !== undefined && init !== null && typeof init !== 'object' && typeof init !== 'function') {
        throw new TypeErrorC("Failed to construct 'PushSubscriptionChangeEvent': The provided value is not of type 'PushSubscriptionChangeEventInit'.");
      }
      super(type, init);
      defineProperty(this, Symbol.toStringTag, { value: 'PushSubscriptionChangeEvent', configurable: true });
      const o = init ?? {};
      const checkSub = (val, prop) => {
        if (val === undefined || val === null) return null;
        if (globalThis.PushSubscription && !(val instanceof globalThis.PushSubscription)) {
          throw new TypeErrorC(`Failed to construct 'PushSubscriptionChangeEvent': Failed to read the '${prop}' property from 'PushSubscriptionChangeEventInit': Failed to convert value to 'PushSubscription'.`);
        }
        return val;
      };
      pushSubChangeEventData.set(this, {
        newSubscription: checkSub(o.newSubscription, 'newSubscription'),
        oldSubscription: checkSub(o.oldSubscription, 'oldSubscription'),
      });
    }
    get newSubscription() { const d = pushSubChangeEventData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.newSubscription; }
    get oldSubscription() { const d = pushSubChangeEventData.get(this); if (!d) throw new TypeErrorC('Illegal invocation'); return d.oldSubscription; }
  }
  tag(PushSubscriptionChangeEvent, 'PushSubscriptionChangeEvent');

  const eventHandlers = new WeakMap();
  const defineEventHandler = (C, type) => {
    const get = function () {
      if (!(this instanceof C)) throw new TypeErrorC('Illegal invocation');
      const map = eventHandlers.get(this);
      return (map && map[type]) || null;
    };
    const set = function (value) {
      if (!(this instanceof C)) throw new TypeErrorC('Illegal invocation');
      let map = eventHandlers.get(this);
      if (!map) eventHandlers.set(this, (map = Object.create(null)));
      const had = type in map;
      map[type] = typeof value === 'function' || (value !== null && typeof value === 'object') ? value : null;
      if (!had) {
        this.addEventListener(type, (event) => {
          const f = map[type];
          if (typeof f === 'function') f.call(this, event);
        });
      }
    };
    defineProperty(get, 'name', { value: 'get on' + type, configurable: true });
    defineProperty(set, 'name', { value: 'set on' + type, configurable: true });
    defineProperty(C.prototype, 'on' + type, { get, set, enumerable: true, configurable: true });
  };
  defineEventHandler(ServiceWorker, 'statechange');
  defineEventHandler(ServiceWorkerRegistration, 'updatefound');

  for (const C of [
    ExtendableEvent, InstallEvent, FetchEvent, ExtendableMessageEvent,
    Client, WindowClient, Clients, ServiceWorker, ServiceWorkerRegistration, NavigationPreloadManager,
    BackgroundFetchEvent, BackgroundFetchUpdateUIEvent, CanMakePaymentEvent, PaymentRequestEvent,
    NotificationEvent, ContentIndexEvent, PushMessageData, PushEvent, PushSubscriptionChangeEvent,
  ]) {
    for (const k of Object.getOwnPropertyNames(C.prototype)) {
      if (k === 'constructor') continue;
      defineProperty(C.prototype, k, { enumerable: true });
    }
  }

  for (const [name, C] of [
    ['ExtendableEvent', ExtendableEvent], ['InstallEvent', InstallEvent], ['FetchEvent', FetchEvent],
    ['ExtendableMessageEvent', ExtendableMessageEvent], ['Client', Client], ['WindowClient', WindowClient],
    ['Clients', Clients], ['ServiceWorker', ServiceWorker], ['ServiceWorkerRegistration', ServiceWorkerRegistration],
    ['NavigationPreloadManager', NavigationPreloadManager],
    ['BackgroundFetchEvent', BackgroundFetchEvent], ['BackgroundFetchUpdateUIEvent', BackgroundFetchUpdateUIEvent],
    ['CanMakePaymentEvent', CanMakePaymentEvent], ['PaymentRequestEvent', PaymentRequestEvent],
    ['NotificationEvent', NotificationEvent],
    ['ContentIndexEvent', ContentIndexEvent],
    ['PushMessageData', PushMessageData], ['PushEvent', PushEvent],
    ['PushSubscriptionChangeEvent', PushSubscriptionChangeEvent],
  ]) {
    global(name, C);
  }

  return {
    clients,
    ExtendableEvent,
    dispatchCookieChange(event) {
      const d = dispatch(event, true);
      settled(d).catch(error => { self.reportError(error); });
    },
    registration,
    serviceWorker: me,
    skipWaiting: () => query('skipWaiting').then(() => undefined),
    registrationState,
    install: () => lifecycle('install'),
    activate: () => lifecycle('activate'),
    dispatchFetch,
    closeDispatch,
    cancelFetch,
    preloadDone,
    preloadFailed,
    raceDone,
    raceFailed,
    dispatchMessage,
    dispatchMessageError,
    dispatchBackgroundFetch,
    reply,
    replyValue,
  };
})
