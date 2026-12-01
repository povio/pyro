// Cache Storage's script-level part (`caches`, `CacheStorage`, `Cache`), made
// on a realm's first use of one of them. The entries live natively
// (cache_storage.rs), shared by the context's documents and workers of one
// origin; `native`:
//   storage(op, name): 'get' -> handle | null, 'open' -> handle, 'has',
//     'delete' -> boolean, 'keys' -> names in creation order.
//   match(handle | null, url | null, method, headers, ignoreSearch,
//     ignoreMethod, ignoreVary, first) -> new Responses (null: every cache).
//   keys(handle, url | null, method, headers, ...options) -> [[url, method, [[n, v]]]].
//   request(input, init) -> a Request (a genuine one as it is, anything else through `new Request`).
//   requestInfo(request) -> [url, method, [name, value, ...], scheme] from the Request's own state.
//   fetch(request) -> the engine's own fetch (not the global one, which script can replace).
//   stage(request, response, 'put' | 'add', handle) -> promise of an opaque `PutOp` (for that cache, used once): the checks of the
//     operation and everything stored (type, URL, status, headers, bytes) are read from the
//     Request's and Response's native state, never from properties script can replace.
//   batch(handle, operations) -> whether each delete removed something; a put is a `PutOp`.
// Headers cross as flat [name, value, ...] lists. Nothing here takes a Response's or Request's
// type, URL, status, headers or body from a JS property.
(function (native) {
  'use strict';
  const token = Symbol('pyro');
  const O = Object;
  const PromiseC = Promise;
  const TypeErrorC = TypeError;
  const all = PromiseC.all.bind(PromiseC);
  const illegal = (name) => new TypeErrorC(`Failed to construct '${name}': Illegal constructor`);
  const tag = (C, name) => O.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  // Runs `f` in a promise: a throw rejects it.
  const run = (f) => new PromiseC((resolve) => resolve(f()));
  const need = (count, wanted, iface, method) => {
    if (count < wanted) {
      throw new TypeErrorC(`Failed to execute '${method}' on '${iface}': ${wanted} argument${wanted > 1 ? 's' : ''} required, but only ${count} present.`);
    }
  };
  const options = (o) => {
    if (o === undefined || o === null) return { ignoreSearch: false, ignoreMethod: false, ignoreVary: false };
    if (typeof o !== 'object' && typeof o !== 'function') {
      throw new TypeErrorC("The provided value is not of type 'CacheQueryOptions'.");
    }
    return {
      ignoreSearch: !!o.ignoreSearch,
      ignoreMethod: !!o.ignoreMethod,
      ignoreVary: !!o.ignoreVary,
    };
  };
  // Cache names are DOMStrings: the native side keeps Rust strings, so a lone
  // surrogate crosses as U+10FFFF + its four hex digits, and a literal U+10FFFF
  // as U+10FFFF + 'x'; `unname` undoes it.
  const MARK = '\u{10FFFF}';
  const name = (v) => String(v).replace(/[\uD800-\uDFFF]|\u{10FFFF}/gu, (c) => (c === MARK ? MARK + 'x' : MARK + c.charCodeAt(0).toString(16)));
  const unname = (v) => v.replace(/\u{10FFFF}(x|[0-9a-f]{4})/gu, (_, e) => (e === 'x' ? MARK : String.fromCharCode(parseInt(e, 16))));
  // RequestInfo: a Request as it is, anything else through `new Request`; its key (what the cache
  // compares) read from the Request's native state.
  const toRequest = (r) => native.request(r);
  const keyOf = (request) => native.requestInfo(request);
  const httpScheme = (scheme) => scheme === 'http' || scheme === 'https';

  // The matching responses (`first`: at most one) of cache `h` (null: all).
  const lookup = (h, request, o, first, backend = native) => {
    if (request === undefined) return backend.match(h, null, 'GET', [], false, false, false, first);
    const k = keyOf(toRequest(request));
    if (k[1] !== 'GET' && !o.ignoreMethod) return [];
    return backend.match(h, k[0], k[1], k[2], o.ignoreSearch, o.ignoreMethod, o.ignoreVary, first);
  };

  const handles = new WeakMap();
  const handle = (cache) => {
    const h = handles.get(cache);
    if (h === undefined) throw new TypeErrorC('Illegal invocation');
    return h;
  };

  class Cache {
    constructor() {
      const [t, h] = arguments; // WebIDL: the interface object's length is 0
      if (t !== token) throw illegal('Cache');
      handles.set(this, h);
    }
    match(request, opts = undefined) {
      return run(() => {
        const h = handle(this);
        need(arguments.length, 1, 'Cache', 'match');
        return lookup(h, request, options(opts), true)[0];
      });
    }
    matchAll(request = undefined, opts = undefined) {
      return run(() => lookup(handle(this), request, options(opts), false));
    }
    add(request) {
      return run(() => {
        handle(this);
        need(arguments.length, 1, 'Cache', 'add');
        return this.addAll([request]).then(() => undefined);
      });
    }
    addAll(requests) {
      return run(() => {
        const h = handle(this);
        need(arguments.length, 1, 'Cache', 'addAll');
        if (requests === null || typeof requests !== 'object' || typeof requests[Symbol.iterator] !== 'function') {
          throw new TypeErrorC("Failed to execute 'addAll' on 'Cache': The provided value cannot be converted to a sequence.");
        }
        const list = Array.from(requests, (input) => {
          const r = toRequest(input);
          const k = keyOf(r);
          if (!httpScheme(k[3])) throw new TypeErrorC(`Failed to execute 'addAll' on 'Cache': Request scheme '${k[3]}' is unsupported`);
          if (k[1] !== 'GET') throw new TypeErrorC(`Failed to execute 'addAll' on 'Cache': Request method '${k[1]}' is unsupported`);
          return r;
        });
        return all(list.map((r) => native.fetch(r).then((response) => native.stage(r, response, 'add', h)))).then((ops) => {
          native.batch(h, ops);
        });
      });
    }
    put(request, response) {
      return run(() => {
        const h = handle(this);
        need(arguments.length, 2, 'Cache', 'put');
        // The checks (a Response, a GET Request, an http(s) URL, not 206, no `Vary: *`, an unused
        // body) and the snapshot of the pair are one native step over their internal state.
        return native.stage(request, response, 'put', h).then((op) => {
          native.batch(h, [op]);
        });
      });
    }
    delete(request, opts = undefined) {
      return run(() => {
        const h = handle(this);
        need(arguments.length, 1, 'Cache', 'delete');
        const o = options(opts);
        const k = keyOf(toRequest(request));
        if (k[1] !== 'GET' && !o.ignoreMethod) return false;
        return native.batch(h, [['delete', k[0], k[1], k[2], o.ignoreSearch, o.ignoreMethod, o.ignoreVary]])[0];
      });
    }
    keys(request = undefined, opts = undefined) {
      return run(() => {
        const h = handle(this);
        const o = options(opts);
        let found;
        if (request === undefined) {
          found = native.keys(h, null, 'GET', [], false, false, false);
        } else {
          const k = keyOf(toRequest(request));
          if (k[1] !== 'GET' && !o.ignoreMethod) return [];
          found = native.keys(h, k[0], k[1], k[2], o.ignoreSearch, o.ignoreMethod, o.ignoreVary);
        }
        return found.map((k) => native.request(k[0], { method: k[1], headers: k[2] }));
      });
    }
  }
  tag(Cache, 'Cache');
  // WebIDL: regular operations are enumerable.
  const enumerable = (C) => {
    for (const key of Reflect.ownKeys(C.prototype)) {
      if (key !== 'constructor' && key !== Symbol.toStringTag) O.defineProperty(C.prototype, key, { enumerable: true });
    }
  };
  enumerable(Cache);

  const stores = new WeakMap();
  const storeOf = (storage) => {
    const backend = stores.get(storage);
    if (!backend) throw new TypeErrorC('Illegal invocation');
    return backend;
  };
  class CacheStorage {
    constructor() {
      const [t, ...backend] = arguments;
      if (t !== token) throw illegal('CacheStorage');
      stores.set(this, backend[0]);
    }
    match(request, opts = undefined) {
      return run(() => {
        const backend = storeOf(this);
        need(arguments.length, 1, 'CacheStorage', 'match');
        const o = options(opts);
        // MultiCacheQueryOptions: only here is `cacheName` read (Cache.match takes CacheQueryOptions).
        const cacheName = opts === undefined || opts === null ? undefined : opts.cacheName;
        if (cacheName !== undefined) {
          const h = backend.storage('get', name(cacheName));
          return h === null ? undefined : lookup(h, request, o, true, backend)[0];
        }
        return lookup(null, request, o, true, backend)[0];
      });
    }
    has(n) {
      return run(() => {
        need(arguments.length, 1, 'CacheStorage', 'has');
        return storeOf(this).storage('has', name(n));
      });
    }
    open(n) {
      return run(() => {
        need(arguments.length, 1, 'CacheStorage', 'open');
        return new Cache(token, storeOf(this).storage('open', name(n)));
      });
    }
    delete(n) {
      return run(() => {
        need(arguments.length, 1, 'CacheStorage', 'delete');
        return storeOf(this).storage('delete', name(n));
      });
    }
    keys() {
      return run(() => storeOf(this).storage('keys', '').map(unname));
    }
  }
  tag(CacheStorage, 'CacheStorage');
  enumerable(CacheStorage);

  return { Cache, CacheStorage, caches: new CacheStorage(token, native), bucketCaches: backend => new CacheStorage(token, backend) };
})
