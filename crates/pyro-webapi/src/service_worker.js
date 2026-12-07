// navigator.serviceWorker, ServiceWorkerRegistration and ServiceWorker for
// one realm, made on its first use of one of them (service_worker.rs). The
// browser thread owns the registrations; this realm keeps one object per
// registration and per worker version, so identity holds across calls.
//   native.register(id, scriptURL, scope, type, updateViaCache), trustedScriptURL(value)
//   native.blocked(): the context blocks registration (serviceWorkers: 'block')
//   native.getRegistration(id, clientURL), getRegistrations(id)
//   native.unregister(id, registrationId), update(id, registrationId), preload(id, registrationId, op, value)
//     each settles request `id` later through settle(id, ok, json, name, message)
//   native.postMessage(versionId, message, options) serializes now.
// The browser thread calls, each in its own task:
//   registration(json, updateFound): a registration's new state
//   worker(json): a version no registration holds any more became redundant
//   controller(json, fire): the new controller (controllerchange if fire)
//   message(versionJson, nativeMessageEvent)
// `initial`: {controller, ready, clientId, url} (JSON strings or null).
(function (native, initial) {
  'use strict';
  const token = Symbol('pyro');
  const O = Object;
  const defineProperty = O.defineProperty;
  const parse = JSON.parse;
  const PromiseC = Promise;
  const EventTargetC = EventTarget;
  const EventC = Event;
  const DOMExceptionC = DOMException;
  const TypeErrorC = TypeError;
  const setTimeoutC = typeof setTimeout === 'function' ? setTimeout : undefined;
  const addListener = EventTargetC.prototype.addEventListener;
  const dispatchEvent = EventTargetC.prototype.dispatchEvent;
  const illegal = (name) => new TypeErrorC(`Failed to construct '${name}': Illegal constructor`);
  const tag = (C, name) => defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  // WebIDL: regular operations and attributes of an interface are enumerable.
  const enumerable = (C) => {
    for (const key of Reflect.ownKeys(C.prototype)) {
      if (key === 'constructor' || key === Symbol.toStringTag) continue;
      defineProperty(C.prototype, key, { enumerable: true });
    }
  };
  const ownTag = (o, name) => defineProperty(o, Symbol.toStringTag, { value: name, configurable: true });

  // `on<type>` attributes: the stored handler runs from one listener.
  const handlers = new WeakMap();
  const handler = (C, type) => {
    const get = function () {
      if (!(this instanceof C)) throw new TypeErrorC('Illegal invocation');
      const map = handlers.get(this);
      return (map && map[type]) || null;
    };
    const set = function (value) {
      if (!(this instanceof C)) throw new TypeErrorC('Illegal invocation');
      let map = handlers.get(this);
      if (!map) handlers.set(this, (map = {}));
      const had = type in map;
      map[type] = typeof value === 'function' || (value !== null && typeof value === 'object') ? value : null;
      if (!had) {
        addListener.call(this, type, (event) => {
          const f = map[type];
          if (typeof f === 'function') {
            const result = f.call(this, event);
            if (result === false) event.preventDefault();
          }
        });
      }
      if (C === ServiceWorkerContainer && type === 'message' && map[type] !== null) startMessages();
    };
    defineProperty(get, 'name', { value: 'get on' + type, configurable: true });
    defineProperty(set, 'name', { value: 'set on' + type, configurable: true });
    defineProperty(C.prototype, 'on' + type, {
      get,
      set,
      enumerable: true,
      configurable: true,
    });
  };

  // -- Requests to the browser thread ---------------------------------------
  const pending = new Map();
  let nextRequest = 1;
  const request = (method, ...args) =>
    new PromiseC((resolve, reject) => {
      const id = nextRequest++;
      pending.set(id, { resolve, reject });
      try {
        native[method](id, ...args);
      } catch (e) {
        pending.delete(id);
        throw e;
      }
    });
  function settle(id, ok, json, name, message) {
    const p = pending.get(id);
    if (!p) return;
    pending.delete(id);
    if (!ok) {
      p.reject(name === 'TypeError' ? new TypeErrorC(message) : new DOMExceptionC(message, name));
      return;
    }
    const value = parse(json);
    if ('reg' in value) p.resolve(value.reg === null ? undefined : registrationOf(value.reg, false));
    else if ('regs' in value) p.resolve(value.regs.map((r) => registrationOf(r, false)));
    else p.resolve(value.value);
  }

  // -- ServiceWorker ----------------------------------------------------------
  const workers = new Map();
  const workerData = new WeakMap();
  class ServiceWorker extends EventTargetC {
    constructor() {
      const [t, v] = arguments; // WebIDL: the interface object's length is 0
      if (t !== token) throw illegal('ServiceWorker');
      super();
      ownTag(this, 'ServiceWorker');
      workerData.set(this, { id: v.id, scriptURL: v.scriptURL, state: v.state });
    }
    get scriptURL() {
      return workerData.get(this).scriptURL;
    }
    get state() {
      return workerData.get(this).state;
    }
    postMessage(message, options = undefined) {
      if (arguments.length === 0) {
        throw new TypeErrorC("Failed to execute 'postMessage' on 'ServiceWorker': 1 argument required, but only 0 present.");
      }
      const d = workerData.get(this);
      // A message to a redundant worker is dropped silently (no exception, as Chrome and the spec's
      // "Run Service Worker" steps: there is no worker to run).
      if (d.state === 'redundant') return;
      native.postMessage(d.id, message, options);
    }
  }
  tag(ServiceWorker, 'ServiceWorker');
  handler(ServiceWorker, 'statechange');
  handler(ServiceWorker, 'error');
  // The realm's object for version `v`; its state follows `v` (statechange).
  const workerOf = (v) => {
    if (v === null || v === undefined) return null;
    let worker = workers.get(v.id);
    if (!worker) {
      worker = new ServiceWorker(token, v);
      workers.set(v.id, worker);
      return worker;
    }
    const d = workerData.get(worker);
    if (d.state !== v.state) {
      d.state = v.state;
      dispatchEvent.call(worker, new EventC('statechange'));
    }
    if (v.state === 'redundant') workers.delete(v.id);
    return worker;
  };

  // -- ServiceWorkerRegistration -------------------------------------------------
  const registrations = new Map();
  const registrationData = new WeakMap();
  // The registration's navigation preload state lives on the browser thread (`native.preload`).
  const managerData = new WeakMap();
  const preloadOp = (manager, op, value) => {
    try {
      const d = managerData.get(manager);
      if (!d) throw new TypeErrorC('Illegal invocation');
      return request('preload', d.id, op, value);
    } catch (e) {
      return PromiseC.reject(e);
    }
  };
  class NavigationPreloadManager {
    constructor() {
      const [t, id] = arguments;
      if (t !== token) throw illegal('NavigationPreloadManager');
      managerData.set(this, { id });
    }
    enable() {
      return preloadOp(this, 'enable');
    }
    disable() {
      return preloadOp(this, 'disable');
    }
    setHeaderValue(value) {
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
    getState() {
      return preloadOp(this, 'getState');
    }
  }
  tag(NavigationPreloadManager, 'NavigationPreloadManager');

  class ServiceWorkerRegistration extends EventTargetC {
    constructor() {
      const [t, r] = arguments;
      if (t !== token) throw illegal('ServiceWorkerRegistration');
      super();
      ownTag(this, 'ServiceWorkerRegistration');
      // Keep both the factory and its result in the receiver's realm. The
      // same-origin private slot also recognizes receivers from another Window.
      let cookies;
      native.registrationCookies.set(this, () => cookies ??= native.cookieManager(r.id, r.scope));
      registrationData.set(this, {
        id: r.id, seq: -1, scope: r.scope, updateViaCache: r.updateViaCache,
        installing: null, waiting: null, active: null, preload: new NavigationPreloadManager(token, r.id),
        notifications: [], pushManager: null, sync: null, periodicSync: null, backgroundFetch: null,
        paymentManager: null, bgFetches: new Map(),
      });
    }
    get scope() {
      return registrationData.get(this).scope;
    }
    get updateViaCache() {
      return registrationData.get(this).updateViaCache;
    }
    get installing() {
      return registrationData.get(this).installing;
    }
    get waiting() {
      return registrationData.get(this).waiting;
    }
    get active() {
      return registrationData.get(this).active;
    }
    get cookies() {
      const get = native.registrationCookies.get(this);
      if (!get) throw illegal('ServiceWorkerRegistration.cookies');
      return get();
    }
    get navigationPreload() {
      return registrationData.get(this).preload;
    }
    get pushManager() {
      const d = registrationData.get(this);
      if (!d) throw illegal('ServiceWorkerRegistration.pushManager');
      if (!d.pushManager) {
        const reg = this;
        const pm = Object.create(globalThis.PushManager ? globalThis.PushManager.prototype : Object.prototype);
        defineProperty(pm, 'subscribe', {
          value: function subscribe(options = undefined) {
            return native.whenActivated(() => {
              try {
                const opts = options === undefined || options === null ? {} : options;
                if (typeof opts !== 'object') {
                  return PromiseC.reject(new TypeErrorC("Failed to execute 'subscribe' on 'PushManager': parameter 1 is not an object."));
                }
                if (opts.applicationServerKey !== undefined && opts.applicationServerKey !== null) {
                  const key = opts.applicationServerKey;
                  let bytes;
                  if (typeof key === 'string') {
                    if (key.length === 0) {
                      return PromiseC.reject(new DOMExceptionC("Failed to execute 'subscribe' on 'PushManager': applicationServerKey is empty.", 'InvalidAccessError'));
                    }
                    if (!/^[A-Za-z0-9_-]+={0,2}$/.test(key) || key.length % 4 === 1) {
                      return PromiseC.reject(new DOMExceptionC("Failed to execute 'subscribe' on 'PushManager': applicationServerKey is not valid base64url.", 'InvalidCharacterError'));
                    }
                    const b64 = key.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - (key.length % 4)) % 4);
                    let raw;
                    try {
                      raw = globalThis.atob(b64);
                    } catch {
                      return PromiseC.reject(new DOMExceptionC("Failed to execute 'subscribe' on 'PushManager': applicationServerKey is not valid base64url.", 'InvalidCharacterError'));
                    }
                    bytes = new Uint8Array(raw.length);
                    for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
                  } else if (key instanceof ArrayBuffer) {
                    bytes = new Uint8Array(key);
                  } else if (ArrayBuffer.isView(key)) {
                    bytes = new Uint8Array(key.buffer, key.byteOffset, key.byteLength);
                  } else {
                    return PromiseC.reject(new TypeErrorC("Failed to execute 'subscribe' on 'PushManager': invalid applicationServerKey."));
                  }
                  // P-256 uncompressed public key: 65 bytes starting with 0x04.
                  if (bytes.length !== 65 || bytes[0] !== 0x04) {
                    return PromiseC.reject(new DOMExceptionC("Failed to execute 'subscribe' on 'PushManager': The provided applicationServerKey is not valid.", 'InvalidAccessError'));
                  }
                }
                void reg;
                return PromiseC.reject(new DOMExceptionC("Registration failed - push service not available.", 'AbortError'));
              } catch (e) {
                return PromiseC.reject(e);
              }
            });
          },
          configurable: true,
          writable: true,
          enumerable: true,
        });
        defineProperty(pm, 'getSubscription', {
          value: function getSubscription() { return native.whenActivated(() => PromiseC.resolve(null)); },
          configurable: true,
          writable: true,
          enumerable: true,
        });
        defineProperty(pm, 'permissionState', {
          value: function permissionState() { return native.whenActivated(() => PromiseC.resolve('prompt')); },
          configurable: true,
          writable: true,
          enumerable: true,
        });
        d.pushManager = pm;
      }
      return d.pushManager;
    }
    get sync() {
      const d = registrationData.get(this);
      if (!d) throw illegal('ServiceWorkerRegistration.sync');
      if (!d.sync) {
        const sm = Object.create(globalThis.SyncManager ? globalThis.SyncManager.prototype : Object.prototype);
        defineProperty(sm, 'register', {
          value: function register(tag) {
            if (arguments.length < 1) return PromiseC.reject(new TypeErrorC("Failed to execute 'register' on 'SyncManager': 1 argument required."));
            void String(tag);
            return native.whenActivated(() => PromiseC.resolve(undefined));
          },
          configurable: true, writable: true, enumerable: true,
        });
        defineProperty(sm, 'getTags', {
          value: function getTags() { return PromiseC.resolve([]); },
          configurable: true, writable: true, enumerable: true,
        });
        d.sync = sm;
      }
      return d.sync;
    }
    get periodicSync() {
      const d = registrationData.get(this);
      if (!d) throw illegal('ServiceWorkerRegistration.periodicSync');
      if (!d.periodicSync) {
        const psm = Object.create(globalThis.PeriodicSyncManager ? globalThis.PeriodicSyncManager.prototype : Object.prototype);
        defineProperty(psm, 'register', {
          value: function register(tag, options = undefined) {
            if (arguments.length < 1) return PromiseC.reject(new TypeErrorC("Failed to execute 'register' on 'PeriodicSyncManager': 1 argument required."));
            void String(tag);
            void options;
            return native.whenActivated(() => {
              if (d.active === null) {
                return PromiseC.reject(new DOMExceptionC("Failed to execute 'register' on 'PeriodicSyncManager': No active worker.", 'InvalidStateError'));
              }
              return PromiseC.resolve(undefined);
            });
          },
          configurable: true, writable: true, enumerable: true,
        });
        defineProperty(psm, 'getTags', {
          value: function getTags() { return PromiseC.resolve([]); },
          configurable: true, writable: true, enumerable: true,
        });
        defineProperty(psm, 'unregister', {
          value: function unregister(tag) {
            if (arguments.length < 1) return PromiseC.reject(new TypeErrorC("Failed to execute 'unregister' on 'PeriodicSyncManager': 1 argument required."));
            void String(tag);
            return PromiseC.resolve(undefined);
          },
          configurable: true, writable: true, enumerable: true,
        });
        d.periodicSync = psm;
      }
      return d.periodicSync;
    }
    get backgroundFetch() {
      const d = registrationData.get(this);
      if (!d) throw illegal('ServiceWorkerRegistration.backgroundFetch');
      if (!d.backgroundFetch) {
        const bfm = Object.create(globalThis.BackgroundFetchManager ? globalThis.BackgroundFetchManager.prototype : Object.prototype);
        defineProperty(bfm, 'fetch', {
          value: function fetch(id, requests, options = undefined) {
            if (arguments.length < 2) return PromiseC.reject(new TypeErrorC("Failed to execute 'fetch' on 'BackgroundFetchManager': 2 arguments required."));
            const idStr = String(id);
            if (!idStr) return PromiseC.reject(new TypeErrorC("Failed to execute 'fetch' on 'BackgroundFetchManager': id cannot be empty."));
            return native.whenActivated(() => {
              if (d.active === null) {
                return PromiseC.reject(new TypeErrorC("Failed to execute 'fetch' on 'BackgroundFetchManager': No active worker."));
              }
              const opts = options == null ? {} : options;
              const downloadTotal = opts.downloadTotal === undefined ? 0 : Number(opts.downloadTotal) || 0;
              const entry = {
                id: idStr,
                uploadTotal: 0,
                uploaded: 0,
                downloadTotal,
                downloaded: 0,
                result: '',
                failureReason: '',
                recordsAvailable: true,
              };
              d.bgFetches.set(idStr, entry);
              const makeReg = () => {
                const r = Object.create(globalThis.BackgroundFetchRegistration ? globalThis.BackgroundFetchRegistration.prototype : Object.prototype);
                for (const [k, v] of Object.entries(entry)) {
                  defineProperty(r, k, { get: () => entry[k], enumerable: true, configurable: true });
                }
                defineProperty(r, 'abort', {
                  value: () => { d.bgFetches.delete(idStr); return PromiseC.resolve(true); },
                  enumerable: true, configurable: true, writable: true,
                });
                defineProperty(r, 'match', { value: () => PromiseC.resolve(undefined), enumerable: true, configurable: true, writable: true });
                defineProperty(r, 'matchAll', { value: () => PromiseC.resolve([]), enumerable: true, configurable: true, writable: true });
                return r;
              };
              void requests;
              return PromiseC.resolve(makeReg());
            });
          },
          configurable: true, writable: true, enumerable: true,
        });
        defineProperty(bfm, 'get', {
          value: function get(id) {
            if (arguments.length < 1) return PromiseC.reject(new TypeErrorC("Failed to execute 'get' on 'BackgroundFetchManager': 1 argument required."));
            const idStr = String(id);
            if (!idStr) return PromiseC.reject(new TypeErrorC("Failed to execute 'get' on 'BackgroundFetchManager': id cannot be empty."));
            const entry = d.bgFetches.get(idStr);
            if (!entry) return PromiseC.resolve(undefined);
            const r = Object.create(globalThis.BackgroundFetchRegistration ? globalThis.BackgroundFetchRegistration.prototype : Object.prototype);
            for (const k of Object.keys(entry)) {
              defineProperty(r, k, { get: () => entry[k], enumerable: true, configurable: true });
            }
            defineProperty(r, 'abort', {
              value: () => { d.bgFetches.delete(idStr); return PromiseC.resolve(true); },
              enumerable: true, configurable: true, writable: true,
            });
            defineProperty(r, 'match', { value: () => PromiseC.resolve(undefined), enumerable: true, configurable: true, writable: true });
            defineProperty(r, 'matchAll', { value: () => PromiseC.resolve([]), enumerable: true, configurable: true, writable: true });
            return PromiseC.resolve(r);
          },
          configurable: true, writable: true, enumerable: true,
        });
        defineProperty(bfm, 'getIds', {
          value: function getIds() {
            return PromiseC.resolve(Array.from(d.bgFetches.keys()));
          },
          configurable: true, writable: true, enumerable: true,
        });
        d.backgroundFetch = bfm;
      }
      return d.backgroundFetch;
    }
    get paymentManager() {
      const d = registrationData.get(this);
      if (!d) throw illegal('ServiceWorkerRegistration.paymentManager');
      if (!d.paymentManager) {
        d.paymentManager = Object.create(globalThis.PaymentManager ? globalThis.PaymentManager.prototype : Object.prototype);
      }
      return d.paymentManager;
    }
    get index() {
      const d = registrationData.get(this);
      if (!d) throw illegal('ServiceWorkerRegistration.index');
      if (!d.index) {
        d.index = native.makeContentIndex({
          scope: d.scope,
          baseURL: globalThis.location ? globalThis.location.href : d.scope,
          add(entry) {
            if (!d.active) {
              return PromiseC.reject(new TypeErrorC("Failed to execute 'add' on 'ContentIndex': No active registration available."));
            }
            native.contentIndexAdd(d.id, entry.id, JSON.stringify(entry));
            return PromiseC.resolve(undefined);
          },
          delete(id) {
            native.contentIndexDelete(d.id, id);
            return PromiseC.resolve(undefined);
          },
          getAll() {
            return PromiseC.resolve(JSON.parse(native.contentIndexGetAll(d.id)));
          },
        });
      }
      return d.index;
    }
    update() {
      const d = registrationData.get(this);
      if (!d) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      return request('update', d.id);
    }
    unregister() {
      const d = registrationData.get(this);
      if (!d) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      d.notifications.length = 0;
      native.clearNotifications(d.id);
      return request('unregister', d.id);
    }
    showNotification(title, options = undefined) {
      const d = registrationData.get(this);
      if (!d) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      if (arguments.length < 1) {
        return PromiseC.reject(new TypeErrorC("Failed to execute 'showNotification' on 'ServiceWorkerRegistration': 1 argument required, but only 0 present."));
      }
      if (!globalThis.Notification || globalThis.Notification.permission !== 'granted') {
        return PromiseC.reject(new TypeErrorC("Failed to execute 'showNotification' on 'ServiceWorkerRegistration': No notification permission has been granted for this origin."));
      }
      try {
        const n = new globalThis.Notification(title, options);
        const opts = {
          dir: n.dir, lang: n.lang, body: n.body, tag: n.tag,
          timestamp: n.timestamp, renotify: n.renotify, silent: n.silent,
          requireInteraction: n.requireInteraction,
        };
        if (n.image) opts.image = n.image;
        if (n.icon) opts.icon = n.icon;
        if (n.badge) opts.badge = n.badge;
        if (n.navigate) opts.navigate = n.navigate;
        if (n.actions && n.actions.length) opts.actions = Array.from(n.actions);
        native.addNotification(d.id, n.title, n.tag, JSON.stringify(opts), n.data);
        for (const url of [n.icon, n.image, n.badge]) {
          if (url) {
            PromiseC.resolve(native.fetchImage(url, { mode: 'no-cors', credentials: 'include' })).catch(() => {});
          }
        }
        return PromiseC.resolve(undefined);
      } catch (e) {
        return PromiseC.reject(e);
      }
    }
    getNotifications(filter = undefined) {
      const d = registrationData.get(this);
      if (!d) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      const tag = filter != null && filter.tag !== undefined ? String(filter.tag) : '';
      const stored = native.listNotifications(d.id, tag);
      const out = stored.map((item) => {
        const n = new globalThis.Notification(item.title, item.options);
        const origClose = n.close;
        defineProperty(n, 'close', {
          value: function close() {
            native.removeNotification(d.id, item.id);
            if (typeof origClose === 'function') return origClose.call(this);
          },
          configurable: true,
          writable: true,
        });
        return n;
      });
      return PromiseC.resolve(out);
    }
  }
  defineProperty(ServiceWorkerRegistration.prototype, 'cookies', { enumerable: true });
  defineProperty(ServiceWorkerRegistration.prototype, 'index', { enumerable: true });
  tag(ServiceWorkerRegistration, 'ServiceWorkerRegistration');
  handler(ServiceWorkerRegistration, 'updatefound');

  // Applies snapshot `r` (newer ones only) and returns the realm's object.
  function registrationOf(r, updateFound) {
    let registration = registrations.get(r.id);
    if (!registration) {
      registration = new ServiceWorkerRegistration(token, r);
      registrations.set(r.id, registration);
    }
    const d = registrationData.get(registration);
    if (r.seq > d.seq) {
      d.seq = r.seq;
      d.updateViaCache = r.updateViaCache;
      d.installing = workerOf(r.installing);
      d.waiting = workerOf(r.waiting);
      d.active = workerOf(r.active);
      if (r.matches && d.active !== null) resolveReady(registration);
    }
    // The job promise can already have applied this snapshot. Its event
    // is a separate task, delivered after the promise reaction.
    if (updateFound && d.seq === r.seq && d.installing !== null) {
      dispatchEvent.call(registration, new EventC('updatefound'));
    }
    return registration;
  }

  // -- ServiceWorkerContainer ----------------------------------------------------
  let controller = null;
  let readyResolve;
  const ready = new PromiseC((resolve) => {
    readyResolve = resolve;
  });
  let readyDone = false;
  const resolveReady = (registration) => {
    if (readyDone) return;
    readyDone = true;
    readyResolve(registration);
  };
  // The client message queue (ServiceWorker spec): disabled until `startMessages()`, an `onmessage`
  // assignment or the end of DOMContentLoaded; enabling it queues a task that dispatches what waits, so
  // the microtasks of the script that enabled it run first, and so do the other DOMContentLoaded listeners.
  let messagesEnabled = Boolean(initial.started);
  let flushing = false;
  const queued = [];
  function flush() {
    flushing = false;
    const list = queued.splice(0);
    for (const event of list) native.deliverMessage(container, event);
  }
  function startMessages() {
    if (messagesEnabled) return;
    messagesEnabled = true;
    if (queued.length === 0) return;
    flushing = true;
    if (setTimeoutC !== undefined) setTimeoutC(flush, 0);
    else flush();
  }

  class ServiceWorkerContainer extends EventTargetC {
    constructor() {
      if (arguments[0] !== token) throw illegal('ServiceWorkerContainer');
      super();
      ownTag(this, 'ServiceWorkerContainer');
    }
    get controller() {
      if (this !== container) throw new TypeErrorC('Illegal invocation');
      // A document whose frame was removed is no client any more (it has no controller).
      return native.detached() ? null : controller;
    }
    get ready() {
      if (this !== container) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
      return ready;
    }
    register(scriptURL, options = undefined) {
      if (this !== container) {
        const other = native.containers.get(this);
        if (!other) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
        return other.register(scriptURL, options, arguments.length);
      }
      return registerHere(scriptURL, options, arguments.length);
    }
    getRegistration(clientURL = undefined) {
      if (this !== container) {
        const other = native.containers.get(this);
        if (!other) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
        return other.getRegistration(clientURL);
      }
      return getRegistrationHere(clientURL);
    }
    getRegistrations() {
      if (this !== container) {
        const other = native.containers.get(this);
        if (!other) return PromiseC.reject(new TypeErrorC('Illegal invocation'));
        return other.getRegistrations();
      }
      return request('getRegistrations');
    }
    startMessages() {
      if (this !== container) {
        const other = native.containers.get(this);
        if (!other) throw new TypeErrorC('Illegal invocation');
        return other.startMessages();
      }
      startMessages();
    }
  }
  function registerHere(scriptURL, options, argc) {
    // What Playwright's `serviceWorkers: 'block'` init script makes
    // `register` in Chrome: no checks, a warning, undefined.
    if (native.blocked()) {
      return (async () => {
        console.warn('Service Worker registration blocked by Playwright');
      })();
    }
    if (argc === 0) {
      return PromiseC.reject(new TypeErrorC("Failed to execute 'register' on 'ServiceWorkerContainer': 1 argument required, but only 0 present."));
    }
    const o = options === undefined || options === null ? {} : options;
    if (typeof o !== 'object' && typeof o !== 'function') {
      return PromiseC.reject(new TypeErrorC("Failed to execute 'register' on 'ServiceWorkerContainer': The provided value is not of type 'RegistrationOptions'."));
    }
    try {
      const scope = o.scope === undefined ? undefined : String(o.scope);
      const type = o.type === undefined ? 'classic' : String(o.type);
      if (type !== 'classic' && type !== 'module') {
        throw new TypeErrorC(`Failed to execute 'register' on 'ServiceWorkerContainer': The provided value '${type}' is not a valid enum value of type WorkerType.`);
      }
      const updateViaCache = o.updateViaCache === undefined ? 'imports' : String(o.updateViaCache);
      if (!['imports', 'all', 'none'].includes(updateViaCache)) {
        throw new TypeErrorC(`Failed to execute 'register' on 'ServiceWorkerContainer': The provided value '${updateViaCache}' is not a valid enum value of type ServiceWorkerUpdateViaCache.`);
      }
      return request('register', native.trustedScriptURL(scriptURL), scope, type, updateViaCache);
    } catch (e) {
      return PromiseC.reject(e);
    }
  }
  function getRegistrationHere(clientURL) {
    try {
      return request('getRegistration', clientURL === undefined ? undefined : String(clientURL));
    } catch (e) {
      return PromiseC.reject(e);
    }
  }
  tag(ServiceWorkerContainer, 'ServiceWorkerContainer');
  handler(ServiceWorkerContainer, 'controllerchange');
  handler(ServiceWorkerContainer, 'message');
  handler(ServiceWorkerContainer, 'messageerror');
  const container = new ServiceWorkerContainer(token);
  native.containers.set(container, {
    register: registerHere,
    getRegistration: getRegistrationHere,
    getRegistrations: () => request('getRegistrations'),
    startMessages,
  });

  if (initial.controller !== null) controller = workerOf(parse(initial.controller));
  if (initial.ready !== null) registrationOf(parse(initial.ready), false);
  // The client message queue starts by itself once the document has loaded.
  if (typeof document === 'object' && document !== null) {
    if (document.readyState === 'loading') {
      addListener.call(document, 'DOMContentLoaded', startMessages, { once: true });
    } else {
      messagesEnabled = true;
    }
  }

  for (const C of [ServiceWorker, NavigationPreloadManager, ServiceWorkerRegistration, ServiceWorkerContainer]) enumerable(C);

  const deliver = (event) => {
    // Behind a flush that is still to run: in order.
    if (messagesEnabled && !flushing) native.deliverMessage(container, event);
    else queued.push(event);
  };

  return {
    container,
    ServiceWorker,
    ServiceWorkerContainer,
    ServiceWorkerRegistration,
    NavigationPreloadManager,
    settle,
    registration(json, updateFound) {
      registrationOf(parse(json), updateFound);
    },
    worker(json) {
      workerOf(parse(json));
    },
    controller(json, fire) {
      controller = json === null ? null : workerOf(parse(json));
      if (fire) dispatchEvent.call(container, new EventC('controllerchange'));
    },
    message(json, event) {
      defineProperty(event, 'source', { value: workerOf(parse(json)), configurable: true });
      deliver(event);
    },
    startMessages() {
      startMessages();
    },
  };
})
