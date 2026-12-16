// Cold per-realm helpers (CDP inspection and popup/cross-origin WindowProxy).
// Evaluated lazily on first use and wired onto H with the intrinsics captured
// before page script ran.
(function (H, I) {
  'use strict';
  const {
    defineProperty, getPrototypeOf, objectCreate,
    getOwnPropertyNames, getOwnPropertySymbols, getOwnPropertyDescriptor,
    apply, reflectGet, reflectSet, reflectHas, reflectOwnKeys, reflectGOPD,
    reflectDefine, reflectDelete, reflectGetPrototypeOf, reflectSetPrototypeOf,
    reflectIsExtensible, reflectPreventExtensions, ProxyC,
    P, promiseThen, wmGet, wmSet, wmHas, setAdd, setHas,
    stringSlice, stringToLowerCase, arrayPush, arrayConcat, isArray,
    toStringTag, symbolHasInstance, symbolIsConcatSpreadable,
    objToString, fnToString, ErrorCtor, RegExpC, DateC, MapC, SetC,
    WeakMapC, WeakSetC, ArrayBufferC, DataViewC, isView, jsonStringify,
    objectIs, symbolToString, mapEntries, setValues, mapGet, mapSet,
    mapSize, setSize, mapIterNext, setIterNext, PRIMITIVE_VALUE_OF, StringC,
    DOMException, exceptionSlots,
  } = I;

  let popupWindowTargets;
  let crossOriginWindows;

  function describe(v) {
    const type = v === null ? 'object' : typeof v;
    let subtype, className, description;
    if (type === 'object' && v !== null) {
      if (isArray(v)) subtype = 'array';
      else if (v instanceof RegExpC) subtype = 'regexp';
      else if (v instanceof DateC) subtype = 'date';
      else if (v instanceof MapC) subtype = 'map';
      else if (v instanceof SetC) subtype = 'set';
      else if (v instanceof WeakMapC) subtype = 'weakmap';
      else if (v instanceof WeakSetC) subtype = 'weakset';
      else if (v instanceof ErrorCtor) subtype = 'error';
      else if (v instanceof P) subtype = 'promise';
      else if (isView(v)) subtype = v instanceof DataViewC ? 'dataview' : 'typedarray';
      else if (v instanceof ArrayBufferC) subtype = 'arraybuffer';
      else if (typeof v.nodeType === 'number' && typeof v.nodeName === 'string') subtype = 'node';
      try {
        const ctor = v.constructor;
        className = (ctor && typeof ctor.name === 'string' && ctor.name) || undefined;
      } catch (_) {}
      if (!className) {
        const tag = apply(objToString, v, []);
        className = apply(stringSlice, tag, [8, -1]);
      }
      if (subtype === 'array') description = `${className}(${v.length})`;
      else if (subtype === 'error') { try { description = StringC(v.stack || v); } catch (_) { description = className; } }
      else if (subtype === 'node') description = apply(stringToLowerCase, StringC(v.nodeName), []);
      else if (subtype === 'regexp' || subtype === 'date') description = StringC(v);
      else if (subtype === 'map' || subtype === 'set') {
        try { description = `${className}(${apply(subtype === 'map' ? mapSize : setSize, v, [])})`; }
        catch (_) { description = className; }
      } else if (subtype === 'typedarray' && !(v instanceof DataViewC)) description = `${className}(${v.length})`;
      else description = className;
    } else if (type === 'function') {
      className = 'Function';
      try { description = apply(fnToString, v, []); } catch (_) { description = 'function'; }
    } else if (type === 'symbol') {
      try { description = apply(symbolToString, v, []); } catch (_) {}
    }
    return { type, subtype, className, description };
  }

  function primitiveOf(v) {
    if (v === null || typeof v !== 'object') return undefined;
    const tag = apply(objToString, v, []);
    const f = PRIMITIVE_VALUE_OF[tag];
    if (!f) return undefined;
    try { return { value: apply(f, v, []) }; } catch (_) { return undefined; }
  }

  function collectionKind(v) {
    try { apply(mapSize, v, []); return 'map'; } catch (_) {}
    try { apply(setSize, v, []); return 'set'; } catch (_) {}
    return undefined;
  }

  function previewText(x) {
    switch (typeof x) {
      case 'string': return x.length > 100 ? apply(stringSlice, x, [0, 50]) + '\u2026' + apply(stringSlice, x, [-49]) : x;
      case 'number': return objectIs(x, -0) ? '-0' : StringC(x);
      case 'bigint': return StringC(x) + 'n';
      case 'symbol': return apply(symbolToString, x, []);
      case 'function': return '';
      case 'undefined': return 'undefined';
      case 'boolean': return x ? 'true' : 'false';
    }
    if (x === null) return 'null';
    return describe(x).description || '';
  }

  function propertyPreview(name, x) {
    const p = { name, type: x === null ? 'object' : typeof x, value: previewText(x) };
    if (x === null) p.subtype = 'null';
    else if (p.type === 'object') {
      const s = describe(x).subtype;
      if (s) p.subtype = s;
    }
    return p;
  }

  function entryPreview(x) {
    if (x === null || typeof x !== 'object') {
      const p = { type: x === null ? 'object' : typeof x, description: previewText(x), overflow: false, properties: [] };
      if (x === null) p.subtype = 'null';
      return p;
    }
    return objectPreview(x, undefined, false, undefined);
  }

  function objectPreview(v, description, withEntries, promise) {
    const d = describe(v);
    const out = { type: d.type, description: description !== undefined ? description : (d.description || ''),
                  overflow: false, properties: [] };
    if (d.subtype) out.subtype = d.subtype;
    const props = out.properties;
    const isArray = d.subtype === 'array' || d.subtype === 'typedarray';
    const limit = isArray ? 100 : 5;
    const push = (name, x) => {
      if (props.length >= limit) { out.overflow = true; return false; }
      apply(arrayPush, props, [propertyPreview(name, x)]);
      return true;
    };
    try {
      const prim = primitiveOf(v);
      if (prim) { push('[[PrimitiveValue]]', prim.value); return out; }
      if (v instanceof P) {
        if (promise) {
          push('[[PromiseState]]', promise[0]);
          if (promise[0] !== 'pending') push('[[PromiseResult]]', promise[1]);
        }
        return out;
      }
      const kind = collectionKind(v);
      if (kind) {
        push('size', apply(kind === 'map' ? mapSize : setSize, v, []));
        if (withEntries) {
          out.entries = [];
          const it = apply(kind === 'map' ? mapEntries : setValues, v, []);
          for (let n = 0; ; n++) {
            const r = apply(kind === 'map' ? mapIterNext : setIterNext, it, []);
            if (r.done) break;
            if (n >= 5) { out.overflow = true; break; }
            apply(arrayPush, out.entries, [kind === 'map'
              ? { key: entryPreview(r.value[0]), value: entryPreview(r.value[1]) }
              : { value: entryPreview(r.value) }]);
          }
        }
        return out;
      }
      if (isArray) {
        const length = v.length;
        for (let i = 0; i < length; i++) {
          if (!(i in v)) continue;
          if (!push(StringC(i), v[i])) break;
        }
        return out;
      }
      if (d.subtype === 'error') {
        for (const k of ['stack', 'message']) {
          const desc = getOwnPropertyDescriptor(v, k);
          if (desc && 'value' in desc) push(k, desc.value);
          else if (k === 'message' && !desc) {
            const slots = apply(wmGet, exceptionSlots, [v]);
            if (slots !== undefined) push(k, slots[0]);
          }
        }
        return out;
      }
      const keys = getOwnPropertyNames(v);
      for (let i = 0; i < keys.length; i++) {
        const desc = getOwnPropertyDescriptor(v, keys[i]);
        if (!desc || !desc.enumerable) continue;
        if (!('value' in desc)) {
          if (props.length >= limit) { out.overflow = true; break; }
          apply(arrayPush, props, [{ name: keys[i], type: 'accessor' }]);
          continue;
        }
        if (!push(keys[i], desc.value)) break;
      }
    } catch (_) {}
    return out;
  }

  H.describe = describe;
  H.describePacked = function describePacked(v) {
    const d = describe(v);
    return d.type + '\0' + (d.subtype ?? '') + '\0' + (d.className ?? '') + '\0' + (d.description ?? '');
  };
  H.properties = function properties(obj, ownOnly) {
    const out = [];
    const seen = new SetC();
    const add = (k) => apply(setAdd, seen, [k]);
    const has = (k) => apply(setHas, seen, [k]);
    let o = obj;
    let isOwn = true;
    while (o !== null && o !== undefined) {
      const keys = apply(arrayConcat, getOwnPropertyNames(o), [getOwnPropertySymbols(o)]);
      for (let i = 0; i < keys.length; i++) {
        const key = keys[i];
        if (has(key)) continue;
        add(key);
        const d = getOwnPropertyDescriptor(o, key);
        const e = { name: typeof key === 'symbol' ? StringC(key) : key, isOwn,
                    writable: !!d.writable, enumerable: !!d.enumerable, configurable: !!d.configurable };
        if (typeof key === 'symbol') e.symbol = key;
        if ('value' in d) e.value = d.value;
        if (d.get) e.get = d.get;
        if (d.set) e.set = d.set;
        if (!isOwn && d.get) { try { e.value = reflectGet(o, key, obj); e.isAccessorValue = true; } catch (_) {} }
        apply(arrayPush, out, [e]);
      }
      if (ownOnly) break;
      o = getPrototypeOf(o);
      isOwn = false;
    }
    return out;
  };
  H.propertiesFlat = function propertiesFlat(obj, ownOnly) {
    const out = [];
    let n = 0;
    if (ownOnly) {
      const names = getOwnPropertyNames(obj);
      for (let i = 0; i < names.length; i++) {
        const key = names[i];
        const d = getOwnPropertyDescriptor(obj, key);
        if (!d) continue;
        let flags = (d.writable ? 1 : 0) | (d.configurable ? 2 : 0) | (d.enumerable ? 4 : 0) | 8;
        out[n++] = key;
        const fidx = n++;
        if ('value' in d) {
          flags |= 16;
          out[n++] = d.value;
        }
        if (d.get) {
          flags |= 32;
          out[n++] = d.get;
        }
        if (d.set) {
          flags |= 64;
          out[n++] = d.set;
        }
        out[fidx] = flags;
      }
      const syms = getOwnPropertySymbols(obj);
      for (let i = 0; i < syms.length; i++) {
        const key = syms[i];
        const d = getOwnPropertyDescriptor(obj, key);
        if (!d) continue;
        let flags = (d.writable ? 1 : 0) | (d.configurable ? 2 : 0) | (d.enumerable ? 4 : 0) | 8 | 128;
        out[n++] = StringC(key);
        const fidx = n++;
        if ('value' in d) {
          flags |= 16;
          out[n++] = d.value;
        }
        if (d.get) {
          flags |= 32;
          out[n++] = d.get;
        }
        if (d.set) {
          flags |= 64;
          out[n++] = d.set;
        }
        out[n++] = key;
        out[fidx] = flags;
      }
      return out;
    }
    const seen = new SetC();
    const add = (k) => apply(setAdd, seen, [k]);
    const has = (k) => apply(setHas, seen, [k]);
    let o = obj;
    let isOwn = true;
    while (o !== null && o !== undefined) {
      const names = getOwnPropertyNames(o);
      for (let i = 0; i < names.length; i++) {
        const key = names[i];
        if (has(key)) continue;
        add(key);
        const d = getOwnPropertyDescriptor(o, key);
        if (!d) continue;
        let flags = (d.writable ? 1 : 0) | (d.configurable ? 2 : 0) | (d.enumerable ? 4 : 0) | (isOwn ? 8 : 0);
        out[n++] = key;
        const fidx = n++;
        if ('value' in d) {
          flags |= 16;
          out[n++] = d.value;
        } else if (!isOwn && d.get) {
          try {
            const val = reflectGet(o, key, obj);
            flags |= 16;
            out[n++] = val;
          } catch (_) {}
        }
        if (d.get) {
          flags |= 32;
          out[n++] = d.get;
        }
        if (d.set) {
          flags |= 64;
          out[n++] = d.set;
        }
        out[fidx] = flags;
      }
      const syms = getOwnPropertySymbols(o);
      for (let i = 0; i < syms.length; i++) {
        const key = syms[i];
        if (has(key)) continue;
        add(key);
        const d = getOwnPropertyDescriptor(o, key);
        if (!d) continue;
        let flags = (d.writable ? 1 : 0) | (d.configurable ? 2 : 0) | (d.enumerable ? 4 : 0) | (isOwn ? 8 : 0) | 128;
        out[n++] = StringC(key);
        const fidx = n++;
        if ('value' in d) {
          flags |= 16;
          out[n++] = d.value;
        } else if (!isOwn && d.get) {
          try {
            const val = reflectGet(o, key, obj);
            flags |= 16;
            out[n++] = val;
          } catch (_) {}
        }
        if (d.get) {
          flags |= 32;
          out[n++] = d.get;
        }
        if (d.set) {
          flags |= 64;
          out[n++] = d.set;
        }
        out[n++] = key;
        out[fidx] = flags;
      }
      o = getPrototypeOf(o);
      isOwn = false;
    }
    return out;
  };
  H.preview = function preview(v, description, promise) {
    return jsonStringify(objectPreview(v, description, true, promise));
  };
  H.internals = function internals(obj, withPrototype) {
    const out = [];
    if (withPrototype) apply(arrayPush, out, [['[[Prototype]]', getPrototypeOf(obj)]]);
    if (obj === null || typeof obj !== 'object') return out;
    const tag = apply(objToString, obj, []);
    const pf = PRIMITIVE_VALUE_OF[tag];
    if (pf) {
      try { apply(arrayPush, out, [['[[PrimitiveValue]]', apply(pf, obj, [])]]); } catch (_) {}
    }
    const kind = (tag === '[object Map]' || tag === '[object Set]' || obj instanceof MapC || obj instanceof SetC || (toStringTag in obj))
      ? collectionKind(obj)
      : undefined;
    if (kind) {
      const entries = [];
      const it = apply(kind === 'map' ? mapEntries : setValues, obj, []);
      for (;;) {
        const r = apply(kind === 'map' ? mapIterNext : setIterNext, it, []);
        if (r.done) break;
        apply(arrayPush, entries, [kind === 'map' ? { key: r.value[0], value: r.value[1] } : { value: r.value }]);
      }
      apply(arrayPush, out, [['[[Entries]]', entries]]);
    }
    return out;
  };
  H.promiseProbe = function promiseProbe(p) {
    if (!(p instanceof P)) return undefined;
    let state = 'pending', result;
    apply(promiseThen, p, [(v) => { state = 'fulfilled'; result = v; }, (e) => { state = 'rejected'; result = e; }]);
    return () => [state, result];
  };
  H.windowProxy = function windowProxy(standIn, target, child, deny, coop, noPrivate) {
    const ALWAYS = { __proto__: null, closed: 1, close: 1, focus: 1, blur: 1, postMessage: 1 };
    const SELF = { __proto__: null, window: 1, self: 1, frames: 1, globalThis: 1, top: 1, parent: 1 };
    const CROSS_GETTERS = { __proto__: null, window: 1, self: 1, frames: 1, top: 1, parent: 1, location: 1, opener: 1, closed: 1, length: 1 };
    const CROSS_METHODS = { __proto__: null, close: 0, focus: 0, blur: 0, postMessage: 1 };
    const CROSS_NAMES = ['window', 'self', 'location', 'close', 'closed', 'focus', 'blur', 'frames', 'length', 'top', 'opener', 'parent', 'postMessage', 'then'];
    const undefinedNames = (k) => k === 'then' || k === toStringTag || k === symbolHasInstance || k === symbolIsConcatSpreadable;
    const isIndex = (k) => typeof k === 'string' && k !== '' && StringC(k >>> 0) === k && (k >>> 0) !== 4294967295;
    const isCross = (w) => typeof w === 'string';
    const named = (fn, name, length) => {
      try { defineProperty(fn, 'name', { __proto__: null, value: name }); } catch (_) {}
      if (length !== undefined) { try { defineProperty(fn, 'length', { __proto__: null, value: length }); } catch (_) {} }
    };
    const data = (value, enumerable) => ({ __proto__: null, value, writable: false, enumerable, configurable: true });
    const append = (list, value) => { reflectDefine(list, list.length, data(value, true)); };
    const expandos = objectCreate(null);
    let proxy;
    const NOTED = { __proto__: null, window: 1, self: 1, frames: 1, top: 1, parent: 1, location: 1, opener: 1, closed: 1, length: 1, close: 1, focus: 1, blur: 1, postMessage: 1 };
    const note = (k) => { if (coop[0] === true && typeof k === 'string') reflectGet(standIn, '\0coop:' + k, standIn); };
    const wrapped = new WeakMapC();
    const wrappedStandIn = new WeakMapC();
    const wrap = (fn, self) => {
      if (typeof fn !== 'function') return fn;
      if (self !== standInSelf && reflectGOPD(fn, 'prototype') !== undefined) return fn;
      const unbound = self === standInSelf;
      const cache = unbound ? wrappedStandIn : wrapped;
      let w = apply(wmGet, cache, [fn]);
      if (w === undefined) {
        w = new ProxyC(fn, { __proto__: null, apply: (f, thisArg, args) => {
          return apply(f, thisArg === proxy || (unbound && thisArg === undefined) ? self() : thisArg, args);
        } });
        apply(wmSet, cache, [fn, w]);
      }
      return w;
    };
    const crossMap = new MapC();
    const crossKept = (origin, key, make) => {
      const id = origin + '\0' + (typeof key === 'symbol' ? apply(symbolToString, key, []) : key);
      let v = apply(mapGet, crossMap, [id]);
      if (v === undefined) {
        v = make();
        apply(mapSet, crossMap, [id, v]);
      }
      return v;
    };
    const window = () => { const w = target(); return w === null || isCross(w) ? null : w; };
    const standInSelf = () => standIn;
    const fromStandIn = (k) => (k === 'window' || k === 'self' || k === 'frames' || k === 'globalThis') ? proxy : wrap(reflectGet(standIn, k, standIn), standInSelf);
    const crossMethod = (origin, k) => crossKept(origin, k, () => {
      const method = reflectGet(standIn, k, standIn);
      const f = (...args) => apply(method, standIn, args);
      named(f, k, CROSS_METHODS[k]);
      return f;
    });
    const realLoc = () => {
      const w = window();
      return w === null ? null : reflectGet(w, 'location', w);
    };
    const crossLocation = (origin) => crossKept(origin, 'location', () => {
      let locProxy;
      const location = () => reflectGet(standIn, 'location', standIn);
      const replace = (url) => { const l = location(); apply(reflectGet(l, 'replace', l), l, [url]); };
      named(replace, 'replace', 1);
      const setHref = function (v) {
        if (this !== locProxy) throw new TypeError('Illegal invocation');
        const l = location();
        reflectSet(l, 'href', v, l);
      };
      named(setHref, 'set href', 1);
      const keys = () => ['href', 'replace', 'then', toStringTag, symbolHasInstance, symbolIsConcatSpreadable];
      const describeLoc = (k) => {
        if (k === 'replace') return data(replace, false);
        if (k === 'href') return { __proto__: null, get: undefined, set: setHref, enumerable: false, configurable: true };
        if (undefinedNames(k)) return data(undefined, false);
        return deny(k);
      };
      locProxy = new ProxyC(objectCreate(null), {
        __proto__: null,
        get(t, k, r) {
          const l = realLoc();
          if (l !== null) {
            const v = reflectGet(l, k, r === locProxy ? l : r);
            return typeof v === 'function' ? new ProxyC(v, { __proto__: null, apply: (f, ta, args) => apply(f, ta === locProxy ? l : ta, args) }) : v;
          }
          const d = describeLoc(k);
          if ('value' in d) return d.value;
          return deny(k);
        },
        set(t, k, v, receiver) {
          const l = realLoc();
          if (l !== null) return reflectSet(l, k, v, receiver === locProxy ? l : receiver);
          if (k === 'href') { apply(setHref, receiver, [v]); return true; }
          return deny(k);
        },
        has(t, k) {
          const l = realLoc();
          if (l !== null) return reflectHas(l, k);
          describeLoc(k);
          return true;
        },
        deleteProperty(t, k) {
          const l = realLoc();
          if (l !== null) return reflectDelete(l, k);
          return deny(k);
        },
        defineProperty(t, k, d) {
          const l = realLoc();
          if (l !== null) return reflectDefine(l, k, d);
          return deny(k);
        },
        getOwnPropertyDescriptor(t, k) {
          const l = realLoc();
          if (l !== null) {
            const d = reflectGOPD(l, k);
            if (d !== undefined && !d.configurable) d.configurable = true;
            return d;
          }
          return describeLoc(k);
        },
        ownKeys() {
          const l = realLoc();
          if (l !== null) return reflectOwnKeys(l);
          return keys();
        },
        getPrototypeOf() {
          const l = realLoc();
          return l !== null ? reflectGetPrototypeOf(l) : null;
        },
        setPrototypeOf(t, v) {
          const l = realLoc();
          return l !== null ? reflectSetPrototypeOf(l, v) : v === null;
        },
        isExtensible() {
          const l = realLoc();
          return l !== null ? reflectIsExtensible(l) : true;
        },
        preventExtensions() {
          const l = realLoc();
          return l !== null ? reflectPreventExtensions(l) : false;
        },
      });
      if (noPrivate) noPrivate(locProxy);
      return locProxy;
    });
    const accessors = ({ get, set }) => ({ __proto__: null, describe: () => ({ __proto__: null, get, set, enumerable: false, configurable: true }) });
    const crossDescriptor = (origin, k) => {
      if (isIndex(k)) {
        const w = child(k);
        if (w === undefined) return deny(k);
        note('indexed');
        return data(w, false);
      }
      if (CROSS_METHODS[k] !== undefined) return data(crossMethod(origin, k), false);
      if (CROSS_GETTERS[k]) {
        return crossKept(origin, 'get ' + k, () => accessors((() => {
          const get = () => (k === 'location' ? crossLocation(origin) : CROSS_METHODS[k] !== undefined ? crossMethod(origin, k) : fromStandIn(k));
          named(get, 'get ' + k, 0);
          let set;
          if (k === 'location') {
            set = function (v) {
              if (this !== proxy) throw new TypeError('Illegal invocation');
              const l = reflectGet(standIn, 'location', standIn);
              reflectSet(l, 'href', v, l);
            };
            named(set, 'set location', 1);
          }
          return { __proto__: null, get, set };
        })())).describe();
      }
      if (typeof k === 'string') {
        const w = child(k);
        if (w !== undefined) {
          note('named');
          return data(w, false);
        }
      }
      if (k === 'then') return data(reflectGet(standIn, k, standIn), false);
      if (undefinedNames(k)) return data(undefined, false);
      if (typeof k === 'string') return data(reflectGet(standIn, k, standIn), false);
      return deny(k);
    };
    const crossGet = (origin, k) => {
      const d = crossDescriptor(origin, k);
      if ('value' in d) return d.value;
      return d.get === undefined ? deny(k) : apply(d.get, proxy, []);
    };
    const crossKeys = () => {
      const keys = [];
      const length = reflectGet(standIn, 'length', standIn);
      for (let i = 0; i < length; i++) append(keys, StringC(i));
      for (let i = 0; i < CROSS_NAMES.length; i++) append(keys, CROSS_NAMES[i]);
      append(keys, toStringTag);
      append(keys, symbolHasInstance);
      append(keys, symbolIsConcatSpreadable);
      return keys;
    };
    const handler = {
      __proto__: null,
      get(t, k) {
        const w = target();
        if (coop[0] === true && NOTED[k] === 1) note(k);
        if (isCross(w)) return crossGet(w, k);
        if (ALWAYS[k]) return fromStandIn(k);
        if (k === 'top' || k === 'parent') return reflectGet(standIn, k, standIn);
        if (SELF[k]) return proxy;
        if (w === null) return k in expandos ? expandos[k] : fromStandIn(k);
        if (k === 'opener') {
          if (w !== null && reflectHas(w, k)) {
            const desc = reflectGOPD(w, k);
            if (desc && 'value' in desc) return desc.value;
          }
          return fromStandIn(k);
        }
        if (isIndex(k)) {
          const c = child(k);
          if (c !== undefined) {
            if (coop[0] === true) note('indexed');
            return c;
          }
        }
        const value = reflectGet(w, k, w);
        if (coop[0] === true && value !== undefined && isIndex(k)) note('indexed');
        return wrap(value, window);
      },
      set(t, k, v, receiver) {
        const w = target();
        if (k === 'location') note(k);
        if (isCross(w)) {
          if (k === 'location') {
            if (receiver !== proxy) throw new TypeError('Illegal invocation');
            const l = reflectGet(standIn, 'location', standIn);
            return reflectSet(l, 'href', v, l);
          }
          return deny(k);
        }
        if (isIndex(k)) return false;
        if (w === null && k === 'opener' && v !== null) {
          reflectSet(standIn, k, v, standIn);
          return reflectSet(expandos, k, v, expandos);
        }
        if (w !== null && k === 'opener') {
          if (v === null) {
            try {
              reflectSet(standIn, k, v, standIn);
            } catch (_) {}
          }
          return reflectSet(w, k, v, w);
        }
        if (k === 'opener' || (k === 'location' && w === null)) return reflectSet(standIn, k, v, standIn);
        if (w === null) return reflectSet(expandos, k, v, expandos);
        return reflectSet(w, k, v, w);
      },
      has(t, k) {
        const w = target();
        if (isCross(w)) {
          crossDescriptor(w, k);
          return true;
        }
        if (w === null) return reflectHas(expandos, k) || ALWAYS[k] === 1 || SELF[k] === 1 || k === 'location' || k === 'opener';
        return reflectHas(w, k);
      },
      deleteProperty(t, k) {
        const w = target();
        if (isCross(w)) return deny(k);
        if (w === null) return reflectDelete(expandos, k);
        if (isIndex(k)) return !reflectHas(w, k);
        return reflectDelete(w, k);
      },
      defineProperty(t, k, d) {
        const w = target();
        if (isCross(w)) return deny(k);
        if (isIndex(k)) return false;
        if (d.configurable === false) return false;
        return reflectDefine(w === null ? expandos : w, k, d);
      },
      getOwnPropertyDescriptor(t, k) {
        const w = target();
        if (isCross(w)) return crossDescriptor(w, k);
        const d = reflectGOPD(w === null ? expandos : w, k);
        if (d === undefined) return undefined;
        d.configurable = true;
        if ('value' in d) d.value = SELF[k] ? proxy : wrap(d.value, w === null ? standInSelf : window);
        return d;
      },
      ownKeys() {
        const w = target();
        if (isCross(w)) return crossKeys();
        return reflectOwnKeys(w === null ? expandos : w);
      },
      getPrototypeOf() {
        const w = target();
        return w === null || isCross(w) ? null : getPrototypeOf(w);
      },
      setPrototypeOf(t, v) {
        return v === handler.getPrototypeOf();
      },
      isExtensible() {
        return true;
      },
      preventExtensions() {
        return false;
      },
    };
    proxy = new ProxyC(objectCreate(null), handler);
    if (!popupWindowTargets) popupWindowTargets = new WeakMapC();
    apply(wmSet, popupWindowTargets, [proxy, window]);
    return proxy;
  };
  H.crossOriginWindow = function crossOriginWindow(standIn, coop, noPrivate, outerProxy) {
    const GETTERS = { __proto__: null, window: 1, self: 1, location: 1, closed: 1, frames: 1, length: 1, top: 1, opener: 1, parent: 1 };
    const METHODS = { __proto__: null, close: 0, focus: 0, blur: 0, postMessage: 1 };
    const NAMES = ['window', 'self', 'location', 'close', 'closed', 'focus', 'blur', 'frames', 'length', 'top', 'opener', 'parent', 'postMessage', 'then'];
    const undefinedNames = (k) => k === 'then' || k === toStringTag || k === symbolHasInstance || k === symbolIsConcatSpreadable;
    const isIndex = (k) => typeof k === 'string' && k !== '' && StringC(k >>> 0) === k && (k >>> 0) !== 4294967295;
    const deny = (k) => {
      const name = typeof k === 'symbol' ? apply(symbolToString, k, []) : k;
      throw new DOMException(`Blocked a frame from accessing property "${name}" of a cross-origin window.`, 'SecurityError');
    };
    const fn = (f, name, length) => {
      try { defineProperty(f, 'name', { __proto__: null, value: name }); } catch (_) {}
      try { defineProperty(f, 'length', { __proto__: null, value: length }); } catch (_) {}
      return f;
    };
    const data = (value, enumerable) => ({ __proto__: null, value, writable: false, enumerable, configurable: true });
    const append = (list, value) => { reflectDefine(list, list.length, data(value, true)); };
    const kept = objectCreate(null);
    const keep = (key, make) => {
      let v = kept[key];
      if (v === undefined) kept[key] = v = make();
      return v;
    };
    let proxy;
    const nativeLocation = () => reflectGet(standIn, 'location', standIn);
    const setHref = (v) => { const l = nativeLocation(); reflectSet(l, 'href', v, l); };
    const location = () => keep('location', () => {
      let locProxy;
      const replace = fn((url) => { const l = nativeLocation(); apply(reflectGet(l, 'replace', l), l, [url]); }, 'replace', 1);
      const hrefSetter = fn(function (v) { if (this !== locProxy) throw new TypeError('Illegal invocation'); setHref(v); }, 'set href', 1);
      const describeLoc = (k) => {
        if (k === 'replace') return data(replace, false);
        if (k === 'href') return { __proto__: null, get: undefined, set: hrefSetter, enumerable: false, configurable: true };
        if (undefinedNames(k)) return data(undefined, false);
        return deny(k);
      };
      locProxy = new ProxyC(objectCreate(null), {
        __proto__: null,
        get(t, k, receiver) { const d = describeLoc(k); if ('value' in d) return d.value; return deny(k); },
        set(t, k, v, receiver) { const d = describeLoc(k); if (d.set === undefined) return deny(k); apply(d.set, receiver, [v]); return true; },
        has(t, k) { describeLoc(k); return true; },
        deleteProperty(t, k) { return deny(k); },
        defineProperty(t, k) { return deny(k); },
        getOwnPropertyDescriptor(t, k) { return describeLoc(k); },
        ownKeys() { return ['href', 'replace', 'then', toStringTag, symbolHasInstance, symbolIsConcatSpreadable]; },
        getPrototypeOf() { return null; },
        setPrototypeOf(t, v) { return v === null; },
        isExtensible() { return true; },
        preventExtensions() { return false; },
      });
      if (noPrivate) noPrivate(locProxy);
      return locProxy;
    });
    const describeWin = (k) => {
      if (isIndex(k)) {
        const w = reflectGet(standIn, k, standIn);
        return w !== undefined && w !== null ? data(w, true) : deny(k);
      }
      if (typeof k === 'string' && METHODS[k] !== undefined) {
        return data(keep('method ' + k, () => {
          const method = reflectGet(standIn, k, standIn);
          return fn(function (...args) { return apply(method, standIn, args); }, k, METHODS[k]);
        }), false);
      }
      if (typeof k === 'string' && GETTERS[k]) {
        const pair = keep('get ' + k, () => {
          const get = fn(k === 'location' ? function () { return location(); } : function () { return reflectGet(standIn, k, standIn); }, 'get ' + k, 0);
          const set = k === 'location' ? fn(function (v) { if (this !== (outerProxy || proxy)) throw new TypeError('Illegal invocation'); setHref(v); }, 'set location', 1) : undefined;
          return { __proto__: null, get, set };
        });
        return { __proto__: null, get: pair.get, set: pair.set, enumerable: false, configurable: true };
      }
      if (k === 'then') return data(reflectGet(standIn, k, standIn), false);
      if (undefinedNames(k)) return data(undefined, false);
      if (typeof k === 'string') return data(reflectGet(standIn, k, standIn), false);
      return deny(k);
    };
    const note = (k) => {
      if (coop[0] !== true || typeof k !== 'string') return;
      if (isIndex(k)) reflectGet(standIn, '\0coop:indexed', standIn);
      else if (METHODS[k] !== undefined || GETTERS[k]) reflectGet(standIn, '\0coop:' + k, standIn);
    };
    proxy = new ProxyC(objectCreate(null), {
      __proto__: null,
      get(t, k, receiver) {
        const d = describeWin(k);
        note(k);
        if ('value' in d) return d.value;
        return d.get === undefined ? deny(k) : apply(d.get, receiver, []);
      },
      set(t, k, v, receiver) {
        const d = describeWin(k);
        if ('value' in d || d.set === undefined) return deny(k);
        if (k === 'location') note(k);
        apply(d.set, receiver, [v]);
        return true;
      },
      has(t, k) { describeWin(k); return true; },
      deleteProperty(t, k) { return deny(k); },
      defineProperty(t, k) { return deny(k); },
      getOwnPropertyDescriptor(t, k) { return describeWin(k); },
      ownKeys() {
        const keys = [];
        const length = reflectGet(standIn, 'length', standIn);
        for (let i = 0; i < length; i++) append(keys, StringC(i));
        for (let i = 0; i < NAMES.length; i++) append(keys, NAMES[i]);
        append(keys, toStringTag);
        append(keys, symbolHasInstance);
        append(keys, symbolIsConcatSpreadable);
        return keys;
      },
      getPrototypeOf() { return null; },
      setPrototypeOf(t, v) { return v === null; },
      isExtensible() { return true; },
      preventExtensions() { return false; },
    });
    if (!crossOriginWindows) crossOriginWindows = new WeakMapC();
    apply(wmSet, crossOriginWindows, [proxy, true]);
    return proxy;
  };
  H.isCrossOriginWindow = function isCrossOriginWindow(value) {
    return !!crossOriginWindows && apply(wmHas, crossOriginWindows, [value]);
  };
  H.isPopupWindowProxy = function isPopupWindowProxy(value) {
    return !!popupWindowTargets && apply(wmHas, popupWindowTargets, [value]);
  };
  H.accessiblePopupWindow = function accessiblePopupWindow(proxy) {
    if (!popupWindowTargets) return null;
    const get = apply(wmGet, popupWindowTargets, [proxy]);
    return get === undefined ? null : get();
  };
})
