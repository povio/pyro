// The JavaScript every realm's bindings capture from the realm's intrinsics
// before page script can replace them (lib.rs `install`, worker_scope.rs
// `install`): one evaluation per realm instead of one per module, as the
// fixed cost of an evaluation (source string, code cache lookup, program
// code block, VM entry) was what each of them cost. Returning the pieces by
// name; each piece is documented at its module.
(() => {
  const getOwnPropertyDescriptor = Object.getOwnPropertyDescriptor, defineProperty = Object.defineProperty;
  const create = Object.create, setPrototypeOf = Object.setPrototypeOf, getPrototypeOf = Object.getPrototypeOf;
  const freeze = Object.freeze, ownKeys = Reflect.ownKeys, apply = Reflect.apply, reflectConstruct = Reflect.construct;
  const reflectGet = Reflect.get, reflectSet = Reflect.set, reflectHas = Reflect.has;
  const reflectDelete = Reflect.deleteProperty, reflectDefine = Reflect.defineProperty, reflectGOPD = Reflect.getOwnPropertyDescriptor;
  const reflectSetPrototypeOf = Reflect.setPrototypeOf, reflectIsExtensible = Reflect.isExtensible, reflectPreventExtensions = Reflect.preventExtensions;
  const Proxy_ = Proxy, WeakMap_ = WeakMap, wmGet = WeakMap.prototype.get, wmSet = WeakMap.prototype.set;
  const symbolIterator = Symbol.iterator, toStringTag = Symbol.toStringTag, symbolUnscopables = Symbol.unscopables;
  const symbolHasInstance = Symbol.hasInstance, symbolIsConcatSpreadable = Symbol.isConcatSpreadable;
  const symbolToPrimitive = Symbol.toPrimitive, objectValueOf = Object.prototype.valueOf;
  const TypeError_ = TypeError, RangeError_ = RangeError, DOMException_ = DOMException, String_ = String, isFinite_ = Number.isFinite;
  const Number_ = Number, Boolean_ = Boolean, ArrayIsArray = Array.isArray;
  const Map_ = Map, mapGet = Map.prototype.get, mapSet = Map.prototype.set, mapDelete = Map.prototype.delete;
  const arrayFrom = Array.from, arrayIncludes = Array.prototype.includes;
  const Uint8Array_ = Uint8Array, arraySort = Array.prototype.sort, arrayPush = Array.prototype.push;
  const iteratorPrototypeOfArrays = getPrototypeOf(getPrototypeOf([][symbolIterator]()));
  // A value appended to an array without reaching a setter a page put on
  // Array.prototype.
  const append = (array, value) => defineProperty(array, array.length, { value, writable: true, enumerable: true, configurable: true });

  // encoding.rs: a native DataView's bytes as a genuine Uint8Array over the
  // same view, or null for any other value.
  const dataViewBuffer = getOwnPropertyDescriptor(DataView.prototype, 'buffer').get;
  const dataViewOffset = getOwnPropertyDescriptor(DataView.prototype, 'byteOffset').get;
  const dataViewLength = getOwnPropertyDescriptor(DataView.prototype, 'byteLength').get;
  const dataView = (value) => {
    let backing;
    try { backing = apply(dataViewBuffer, value, []); } catch (_) { return null; }
    return new Uint8Array_(backing, apply(dataViewOffset, value, []), apply(dataViewLength, value, []));
  };

  // mutation_observer: MutationObserverInit as [attributeFilter, attributeOldValue,
  // attributes, characterData, characterDataOldValue, childList, subtree].
  const mutationOptions = (options) => {
    if (options == null) options = {};
    if (typeof options !== 'object' && typeof options !== 'function') throw new TypeError_('Observer options must be a dictionary');
    let filter = options.attributeFilter;
    if (filter !== undefined) {
      if (filter === null || (typeof filter !== 'object' && typeof filter !== 'function')) throw new TypeError_('attributeFilter must be a sequence');
      const list = create(null); let n = 0;
      for (const item of filter) { if (typeof item === 'symbol') throw new TypeError_('Cannot convert symbol to string'); list[n++] = String_(item); }
      list.length = n; filter = list;
    }
    const old = options.attributeOldValue, attributes = options.attributes, chars = options.characterData, charOld = options.characterDataOldValue;
    return [filter, old === undefined ? undefined : !!old, attributes === undefined ? undefined : !!attributes, chars === undefined ? undefined : !!chars, charOld === undefined ? undefined : !!charOld, !!options.childList, !!options.subtree];
  };

  // intersection_observer: [the threshold list of an init, Object.freeze].
  const intersectionThresholds = (value) => {
    let list = [];
    if (value === undefined) list = [0];
    else if (value !== null && (typeof value === 'object' || typeof value === 'function')) { for (const item of value) apply(arrayPush, list, [+item]); }
    else list = [+value];
    for (let i = 0; i < list.length; i++) {
      const n = list[i];
      if (!isFinite_(n)) throw new TypeError_('threshold must be finite');
      if (n < 0 || n > 1) throw new RangeError_('threshold must be between zero and one');
    }
    if (list.length === 0) apply(arrayPush, list, [0]);
    apply(arraySort, list, [(a, b) => a - b]);
    return freeze(list);
  };

  // form_data: [the step completing FormData.prototype, the one completing
  // its iterator prototype], run when the interface is first used
  // (`after_populate`): descriptors without a prototype. Native methods do
  // not see their receiver: each shim passes `this` as the (hidden) first
  // argument of the native it replaces.
  const shim = (object, name) => {
    const native = object[name];
    const fn = function () { return apply(native, this, [this]); };
    defineProperty(fn, 'name', { __proto__: null, value: name, configurable: true });
    defineProperty(object, name, { __proto__: null, value: fn, writable: true, enumerable: true, configurable: true });
    return fn;
  };
  // WebIDL forEach(callback, optional thisArg): length 1.
  // Named explicitly: an anonymous function expression has the name "" (or the object-literal key it is stored under).
  const named = (fn, name) => (defineProperty(fn, 'name', { __proto__: null, value: name, configurable: true }), fn);
  const forEachOf = (entries) => named(function (callback, thisArg = undefined) {
    const iterator = apply(entries, this, []);
    if (typeof callback !== 'function') throw new TypeError_('callback must be callable');
    for (const pair of iterator) apply(callback, thisArg, [pair[1], pair[0], this]);
  }, 'forEach');
  const formDataPopulated = (proto) => {
    const entries = shim(proto, 'entries');
    shim(proto, 'keys');
    shim(proto, 'values');
    defineProperty(proto, symbolIterator, { __proto__: null, value: entries, writable: true, configurable: true });
    defineProperty(proto, 'forEach', { __proto__: null, value: named(function (callback, thisArg = undefined) {
      if (typeof callback !== 'function') throw new TypeError_('callback must be callable');
      for (const pair of apply(entries, this, [])) apply(callback, thisArg, [pair[1], pair[0], this]);
    }, 'forEach'), writable: true, enumerable: true, configurable: true });
  };
  const formDataIteratorPopulated = (iteratorPrototype) => {
    shim(iteratorPrototype, 'next');
    delete iteratorPrototype.constructor;
    setPrototypeOf(iteratorPrototype, iteratorPrototypeOfArrays);
    defineProperty(iteratorPrototype, toStringTag, { __proto__: null, value: 'FormData Iterator', configurable: true });
  };

  const eventCountsPopulated = (proto) => {
    defineProperty(proto, symbolIterator, { __proto__: null, value: proto.entries, writable: true, configurable: true });
  };

  // storage: WebIDL Storage wrapper Proxy over the host Storage object (whose
  // named property hooks lack JSC [[DefineOwnProperty]] and enumerable
  // descriptor attributes). `storageBacking` maps both proxy and raw wrapper
  // to the raw wrapper so Storage.prototype members accept either receiver.
  const storageBacking = new WeakMap_();
  const storageProxies = new WeakMap_();
  const storagePopulated = (proto) => {
    const lenDesc = getOwnPropertyDescriptor(proto, 'length');
    const lenGet = lenDesc.get;
    defineProperty(proto, 'length', {
      __proto__: null,
      get: named(function () {
        const target = apply(wmGet, storageBacking, [this]);
        return apply(lenGet, target !== undefined ? target : this, []);
      }, 'get length'),
      enumerable: true,
      configurable: true,
    });
    const wrap = (name) => {
      const orig = proto[name];
      const fn = function (...args) {
        const target = apply(wmGet, storageBacking, [this]);
        return apply(orig, target !== undefined ? target : this, args);
      };
      defineProperty(fn, 'length', { __proto__: null, value: orig.length, configurable: true });
      defineProperty(fn, 'name', { __proto__: null, value: name, configurable: true });
      defineProperty(proto, name, { __proto__: null, value: fn, writable: true, enumerable: true, configurable: true });
    };
    wrap('key');
    wrap('getItem');
    wrap('setItem');
    wrap('removeItem');
    wrap('clear');
  };
  const storageProxyFactory = (native) => {
    const get = native.get, set = native.set, del = native.del, keys = native.keys;
    return (real) => {
      const existing = apply(wmGet, storageProxies, [real]);
      if (existing !== undefined) return existing;
      const proto = getPrototypeOf(real);
      const proxy = new Proxy_(real, {
        __proto__: null,
        getPrototypeOf: () => getPrototypeOf(real),
        setPrototypeOf: (_, p) => reflectSetPrototypeOf(real, p),
        isExtensible: () => reflectIsExtensible(real),
        preventExtensions: () => reflectPreventExtensions(real),
        getOwnPropertyDescriptor(_, prop) {
          if (typeof prop === 'symbol') return reflectGOPD(real, prop);
          if (prop in proto) return undefined;
          const v = get(real, prop);
          if (v === null) return undefined;
          return { value: v, writable: true, enumerable: true, configurable: true };
        },
        defineProperty(_, prop, desc) {
          if (typeof prop === 'symbol') return reflectDefine(real, prop, desc);
          if ('get' in desc || 'set' in desc) return false;
          if (('configurable' in desc && !desc.configurable) || ('enumerable' in desc && !desc.enumerable) || ('writable' in desc && !desc.writable)) return false;
          if ('value' in desc) {
            set(real, prop, desc.value);
          } else if (get(real, prop) === null) {
            set(real, prop, undefined);
          }
          return true;
        },
        has(_, prop) {
          if (typeof prop === 'symbol') return (prop in proto) || reflectHas(real, prop);
          return (prop in proto) || get(real, prop) !== null;
        },
        get(_, prop, receiver) {
          if (typeof prop === 'symbol') {
            if (prop in proto) return reflectGet(proto, prop, receiver);
            return reflectGet(real, prop, real);
          }
          if (prop in proto) return reflectGet(proto, prop, receiver);
          const v = get(real, prop);
          return v === null ? undefined : v;
        },
        set(_, prop, value) {
          if (typeof prop === 'symbol') return reflectSet(real, prop, value, real);
          set(real, prop, value);
          return true;
        },
        deleteProperty(_, prop) {
          if (typeof prop === 'symbol') return reflectDelete(real, prop);
          if (prop in proto) return true;
          del(real, prop);
          return true;
        },
        ownKeys() {
          const k = keys(real);
          const own = ownKeys(real);
          for (let i = 0; i < own.length; i++) {
            if (typeof own[i] === 'symbol') apply(arrayPush, k, [own[i]]);
          }
          return k;
        },
      });
      apply(wmSet, storageBacking, [real, real]);
      apply(wmSet, storageBacking, [proxy, real]);
      apply(wmSet, storageProxies, [real, proxy]);
      return proxy;
    };
  };
  const unwrapStorage = (v) => {
    if (v === null || (typeof v !== 'object' && typeof v !== 'function')) return undefined;
    return apply(wmGet, storageBacking, [v]);
  };

  // headers: [helpers, the step completing Headers.prototype once its
  // members are installed].
  const headersPopulated = (proto) => {
    const entries = proto.entries;
    defineProperty(proto, symbolIterator, { __proto__: null, value: entries, writable: true, configurable: true });
    defineProperty(proto, 'forEach', { __proto__: null, value: forEachOf(entries), writable: true, enumerable: true, configurable: true });
  };
  // WebIDL default iterator objects: one "Headers Iterator" prototype per
  // realm inheriting %IteratorPrototype%, whose `next` runs the iterator's
  // own native step (kept out of reach of page script).
  const weakMapGet = WeakMap.prototype.get, weakMapSet = WeakMap.prototype.set;
  const headersIteratorSteps = new WeakMap();
  const headersIteratorPrototype = create(iteratorPrototypeOfArrays);
  defineProperty(headersIteratorPrototype, 'next', { __proto__: null, value: {
    next() {
      const step = apply(weakMapGet, headersIteratorSteps, [this]);
      if (step === undefined) throw new TypeError_('next called on an object that is not a Headers Iterator');
      return step();
    },
  }.next, writable: true, enumerable: true, configurable: true });
  defineProperty(headersIteratorPrototype, toStringTag, { __proto__: null, value: 'Headers Iterator', configurable: true });
  const headersHelpers = {
    iterator(next) {
      const iterator = create(headersIteratorPrototype);
      apply(weakMapSet, headersIteratorSteps, [iterator, next]);
      return iterator;
    },
    fill(init, convert) {
      const result = [];
      if ((typeof init !== 'object' && typeof init !== 'function') || init === null)
        throw new TypeError_('Headers init must be an object');
      const method = init[symbolIterator];
      if (method !== undefined && method !== null) {
        if (typeof method !== 'function') throw new TypeError_('Invalid iterator');
        for (const pair of { [symbolIterator]() { return apply(method, init, []); } }) {
          if ((typeof pair !== 'object' && typeof pair !== 'function') || pair === null)
            throw new TypeError_('Header entry must be an iterable pair');
          const values = [];
          for (const value of pair) append(values, convert(value));
          append(result, values);
        }
      } else {
        for (const key of ownKeys(init)) {
          if (getOwnPropertyDescriptor(init, key)?.enumerable) {
            const name = convert(key);
            append(result, [name, convert(init[key])]);
          }
        }
      }
      return result;
    },
  };

  const fontFeatureMap = (proto) => {
    const nextEntry = proto.nextEntry, nativeSet = proto.set;
    const size = getOwnPropertyDescriptor(proto, 'size').get;
    delete proto.nextEntry;
    const define = (name, value) => defineProperty(proto, name, { __proto__: null, value, writable: true, enumerable: true, configurable: true });
    function entries() { return iterator(this, 0); }
    function iterator(map, kind) {
      apply(size, map, []); // Brand check at iterator creation.
      let cursor = 0, done = false;
      return {
        __proto__: iteratorPrototypeOfArrays,
        next() {
          const entry = done ? undefined : apply(nextEntry, map, [cursor]);
          if (entry === undefined) { done = true; return { value: undefined, done }; }
          cursor = entry[0];
          return { value: kind === 1 ? entry[1] : kind === 2 ? entry[2] : [entry[1], entry[2]], done };
        },
      };
    }
    define('set', function set(key, indexes) {
      apply(size, this, []);
      if (arguments.length < 2) throw new TypeError_('CSSFontFeatureValuesMap.set requires two arguments');
      if (typeof key === 'symbol') throw new TypeError_('Cannot convert symbol to string');
      key = String_(key);
      const values = [];
      const method = indexes !== null && (typeof indexes === 'object' || typeof indexes === 'function')
        ? indexes[symbolIterator] : undefined;
      if (method == null) { append(values, indexes >>> 0); }
      else {
        for (const v of { [symbolIterator]() { return apply(method, indexes, []); } }) append(values, v >>> 0);
      }
      return apply(nativeSet, this, [key, values]);
    });
    define('entries', entries);
    define('keys', function keys() { return iterator(this, 1); });
    define('values', function values() { return iterator(this, 2); });
    define('forEach', forEachOf(entries));
    defineProperty(proto, symbolIterator, { __proto__: null, value: entries, writable: true, configurable: true });
  };

  // url_search_params, given the native USVString conversion: [helpers, the
  // steps completing URLSearchParams.prototype and the iterator prototype
  // once their members are installed].
  const urlSearchParams = (convert) => {
    const iteratorPopulated = (iteratorPrototype) => {
      delete iteratorPrototype.constructor;
      setPrototypeOf(iteratorPrototype, iteratorPrototypeOfArrays);
      defineProperty(iteratorPrototype, toStringTag, { __proto__: null, value: 'URLSearchParams Iterator', configurable: true });
    };
    const populated = (proto) => {
      const entries = proto.entries;
      defineProperty(proto, symbolIterator, { __proto__: null, value: entries, writable: true, configurable: true });
      defineProperty(proto, 'forEach', { __proto__: null, value: forEachOf(entries), writable: true, enumerable: true, configurable: true });
    };
    return [{
      result(value, done) { return { value, done }; },
      fill(init) {
        if (init === undefined) return '';
        if (init === null || (typeof init !== 'object' && typeof init !== 'function')) return convert(init);
        const method = init[symbolIterator], result = [];
        if (method !== undefined && method !== null) {
          if (typeof method !== 'function') throw new TypeError_('Invalid iterator');
          for (const pair of { [symbolIterator]() { return apply(method, init, []); } }) {
            if (pair === null || (typeof pair !== 'object' && typeof pair !== 'function')) throw new TypeError_('Expected iterable pair');
            const values = [];
            for (const value of pair) append(values, convert(value));
            if (values.length !== 2) throw new TypeError_('URLSearchParams entry must have two items');
            append(result, values);
          }
        } else {
          const positions = create(null);
          for (const key of ownKeys(init)) {
            if (getOwnPropertyDescriptor(init, key)?.enumerable) {
              const name = convert(key), value = convert(init[key]);
              if (positions[name] === undefined) { positions[name] = result.length; append(result, [name, value]); }
              else result[positions[name]][1] = value;
            }
          }
        }
        return result;
      },
    }, populated, iteratorPopulated];
  };

  // lib.rs: [Unscopable] members of ChildNode and ParentNode, defined with
  // each interface's members (Element, CharacterData, DocumentType,
  // Document, DocumentFragment). Runs when a page first uses the interface:
  // no iteration, no descriptor that could inherit from a changed
  // Object.prototype.
  const unscopable = (names) => (proto) => {
    const o = create(null);
    for (let i = 0; i < names.length; i++) o[names[i]] = true;
    defineProperty(proto, symbolUnscopables, { __proto__: null, value: o, configurable: true });
  };
  const child = ['before', 'after', 'replaceWith', 'remove'], parent = ['prepend', 'append', 'replaceChildren'];

  // file.rs: the `blobParts` sequence of the Blob and File constructors,
  // converted as Web IDL converts `sequence<BlobPart>`: iterated through its
  // @@iterator, each item converted as it comes. Blobs stay objects (the
  // native side reads them), buffer sources become Uint8Arrays over their
  // bytes, anything else a USVString.
  // Captured via `after_populate::<Blob>` so Blob is not materialized eagerly.
  let blobSize;
  const blobPopulated = (proto) => {
    blobSize = getOwnPropertyDescriptor(proto, 'size').get;
  };
  const bufferLength = getOwnPropertyDescriptor(ArrayBuffer.prototype, 'byteLength').get;
  // SharedArrayBuffer.prototype, also where the global is not exposed (a context that is not
  // cross-origin isolated): resolved lazily on first non-ArrayBuffer check so realm creation
  // never allocates a shared WebAssembly.Memory.
  let _sharedInit = false, _sharedLength, _growable;
  const initShared = () => {
    if (_sharedInit) return;
    _sharedInit = true;
    let proto;
    if (typeof SharedArrayBuffer === 'function') {
      proto = SharedArrayBuffer.prototype;
    } else {
      try {
        const p = getPrototypeOf(new WebAssembly.Memory({ initial: 0, maximum: 0, shared: true }).buffer);
        proto = p === ArrayBuffer.prototype ? undefined : p;
      } catch (_) {}
    }
    if (proto) {
      _sharedLength = getOwnPropertyDescriptor(proto, 'byteLength')?.get;
      _growable = getOwnPropertyDescriptor(proto, 'growable')?.get;
    }
  };
  const sharedLength = () => { initShared(); return _sharedLength; };
  const growable = () => { initShared(); return _growable; };
  const isView = ArrayBuffer.isView;
  const typedArrayProto = getPrototypeOf(Uint8Array_.prototype);
  const viewBuffer = getOwnPropertyDescriptor(typedArrayProto, 'buffer').get;
  const viewOffset = getOwnPropertyDescriptor(typedArrayProto, 'byteOffset').get;
  const viewLength = getOwnPropertyDescriptor(typedArrayProto, 'byteLength').get;
  const viewName = getOwnPropertyDescriptor(typedArrayProto, toStringTag).get;
  // JSC's public typed-array enum does not cover every ECMAScript view.
  const viewBytes = value => {
    if (!isView(value)) return null;
    if (apply(viewName, value, []) === undefined) return dataView(value);
    const length = apply(viewLength, value, []);
    if (length === 0) return new Uint8Array_(0);
    return new Uint8Array_(apply(viewBuffer, value, []), apply(viewOffset, value, []), length);
  };
  const resizable = getOwnPropertyDescriptor(ArrayBuffer.prototype, 'resizable')?.get;
  // Returns true if `value` is a fixed-length BufferSource (rejects resizable ArrayBuffers and growable SharedArrayBuffers).
  const checkFixedBufferSource = value => {
    let buffer;
    if (isView(value)) {
      buffer = apply(apply(viewName, value, []) === undefined ? dataViewBuffer : viewBuffer, value, []);
    } else {
      try {
        apply(bufferLength, value, []);
        buffer = value;
      } catch (_) {
        const sl = sharedLength();
        if (!sl) return false;
        try {
          apply(sl, value, []);
          buffer = value;
        } catch (_) {
          return false;
        }
      }
    }
    let variable = false;
    if (resizable) {
      try { variable = apply(resizable, buffer, []); }
      catch (_) { const g = growable(); if (g) variable = apply(g, buffer, []); }
    }
    if (variable) throw new TypeError_('Resizable or growable buffers are not allowed here.');
    return true;
  };
  const bindCall = Function.prototype.call.bind.bind(Function.prototype.call);
  const callViewName = bindCall(viewName), callViewBuffer = bindCall(viewBuffer);
  const callViewLength = bindCall(viewLength), callDataViewBuffer = bindCall(dataViewBuffer);
  const callBufferLength = bindCall(bufferLength);
  const callResizable = resizable ? bindCall(resizable) : undefined;
  // Returns true if `value` is a non-shared fixed-length BufferSource (zero-copy safe),
  // false if it is shared (caller falls back to privateDecoderView), or throws TypeError.
  const decodeFastCheck = value => {
    let buffer = value;
    if (isView(value)) {
      buffer = callViewName(value) === undefined ? callDataViewBuffer(value) : callViewBuffer(value);
    }
    try {
      callBufferLength(buffer);
      if (callResizable && callResizable(buffer)) throw new TypeError_('Expected a fixed-length buffer');
      return true;
    } catch (error) {
      if (error instanceof TypeError_) throw error;
      const sl = sharedLength();
      if (sl) {
        try {
          apply(sl, buffer, []);
          return false;
        } catch (_) {}
      }
      throw new TypeError_('Expected a BufferSource');
    }
  };
  // Web IDL [AllowShared] Uint8Array, without [AllowResizable].
  const encodeIntoCapacity = view => {
    if (callViewName(view) !== 'Uint8Array') throw new TypeError_('Expected a Uint8Array');
    const buffer = callViewBuffer(view);
    let variable = false;
    if (callResizable) {
      try { variable = callResizable(buffer); }
      catch (_) { const g = growable(); if (g) variable = apply(g, buffer, []); }
    }
    if (variable) throw new TypeError_('Expected a fixed-length backing buffer');
    return callViewLength(view);
  };
  // WebCodecs uses fixed BufferSources, including shared buffers and views.
  // Use brand-checking intrinsic getters so an overridden buffer or byteLength
  // property cannot change the range copied.
  const fixedByteView = (value, source = false) => {
    let buffer = value;
    const view = isView(value);
    const typed = view && apply(viewName, value, []) !== undefined;
    if (view) buffer = apply(typed ? viewBuffer : dataViewBuffer, value, []);
    let shared = false, length;
    try { length = apply(bufferLength, buffer, []); }
    catch (error) {
      const sl = sharedLength();
      if (!sl) throw error;
      length = apply(sl, buffer, []);
      shared = true;
    }
    const variable = shared ? growable() : resizable;
    if (variable && apply(variable, buffer, [])) throw new TypeError_('Expected a fixed-length buffer');
    // Reading the bytes held by a detached input produces the empty byte
    // sequence. A copy destination must remain writable.
    if (source && length === 0) return new Uint8Array_(0);
    if (!view) return new Uint8Array_(buffer);
    const offset = apply(typed ? viewOffset : dataViewOffset, value, []);
    return new Uint8Array_(buffer, offset, apply(typed ? viewLength : dataViewLength, value, []));
  };
  let _atomicLoad, _atomicInit = false;
  // Only private bytes may reach the native decoder's slice copy. A shared
  // source is read through its Uint8Array, one byte at a time, after options
  // conversion. Ordinary Uint8Array element reads are also tear-free.
  const privateDecoderView = view => {
    const buffer = apply(viewBuffer, view, []);
    try {
      apply(bufferLength, buffer, []);
      const copy = new Uint8Array_(apply(viewLength, view, []));
      apply(byteSet, copy, [view]);
      return copy;
    } catch (_) {
      if (!_atomicInit) {
        _atomicInit = true;
        _atomicLoad = typeof Atomics === 'object' ? Atomics.load : undefined;
      }
      const length = apply(viewLength, view, []);
      const copy = new Uint8Array_(length);
      for (let i = 0; i < length; i++) copy[i] = _atomicLoad ? _atomicLoad(view, i) : view[i];
      return copy;
    }
  };
  const transferBuffer = ArrayBuffer.prototype.transfer, byteSet = Uint8Array_.prototype.set;
  const Set_ = Set, setAdd = Set.prototype.add, setHas = Set.prototype.has;
  const chunkTransferList = value => {
    const out = [];
    if (value !== undefined) {
      if (value === null || (typeof value !== 'object' && typeof value !== 'function'))
        throw new TypeError_('Chunk transfer list must be a sequence');
      for (const entry of value) {
        apply(bufferLength, entry, []);
        if (resizable && apply(resizable, entry, [])) throw new TypeError_('Expected a fixed-length transfer buffer');
        append(out, entry);
      }
    }
    return out;
  };
  const copyChunkInput = (bytes, transfers, size) => {
    const seen = new Set_();
    for (let i = 0; i < transfers.length; i++) {
      const entry = transfers[i];
      if (apply(setHas, seen, [entry])) throw new DOMException_('Duplicate transfer', 'DataCloneError');
      apply(setAdd, seen, [entry]);
      try { new Uint8Array_(entry, 0, 0); }
      catch (_) { throw new DOMException_('Detached transfer', 'DataCloneError'); }
    }
    // Take a snapshot, including for shared data, before detaching any input.
    const input = size === undefined ? bytes :
        new Uint8Array_(apply(viewBuffer, bytes, []), apply(viewOffset, bytes, []), size);
    const snapshot = new Uint8Array_(input);
    for (let i = 0; i < transfers.length; i++) apply(transferBuffer, transfers[i], [0]);
    return snapshot;
  };
  const copyChunkTo = (dst, src) => {
    if (apply(viewLength, src, []) > apply(viewLength, dst, [])) throw new TypeError_('Chunk destination is too small');
    apply(byteSet, dst, [src]);
  };
  const toWellFormed = String.prototype.toWellFormed;
  const blobParts = (parts) => {
    const out = [];
    if (parts === undefined) return out;
    if (parts === null || (typeof parts !== 'object' && typeof parts !== 'function'))
      throw new TypeError_("Failed to construct 'Blob': The provided value cannot be converted to a sequence.");
    const method = parts[symbolIterator];
    if (typeof method !== 'function')
      throw new TypeError_("Failed to construct 'Blob': The object must have a callable @@iterator property.");
    const it = apply(method, parts, []);
    for (;;) {
      const step = it.next();
      if (step.done) break;
      const v = step.value;
      if (v !== null && typeof v === 'object') {
        if (blobSize) try { apply(blobSize, v, []); append(out, v); continue; } catch (_) {}
        // A buffer source over a detached buffer holds no bytes.
        const view = viewBytes(v);
        if (view !== null) { append(out, view); continue; }
        let isBuffer = false;
        try { apply(bufferLength, v, []); isBuffer = true; } catch (_) {}
        if (!isBuffer) {
          const sl = sharedLength();
          if (sl) try { apply(sl, v, []); isBuffer = true; } catch (_) {}
        }
        if (isBuffer) {
          let bytes;
          try { bytes = new Uint8Array_(v); } catch (_) { bytes = new Uint8Array_(0); }
          append(out, bytes); continue;
        }
      }
      append(out, apply(toWellFormed, String_(v), []));
    }
    return out;
  };

  // pyro-browser's Location: every member is [LegacyUnforgeable] (HTML), an
  // own, non-configurable property of each Location object and none of
  // Location.prototype, plus own `valueOf` (%Object.prototype.valueOf%) and
  // `@@toPrimitive` (undefined). `[hook, install]`: `hook` (the class's
  // populate hook) moves the members off the prototype, `install` defines
  // them on a new Location object.
  const locationUnforgeables = () => {
    const members = [];
    const hook = (proto) => {
      const keys = ownKeys(proto);
      for (let i = 0; i < keys.length; i++) {
        const key = keys[i];
        if (key === 'constructor' || key === toStringTag) continue;
        const d = getOwnPropertyDescriptor(proto, key);
        setPrototypeOf(d, null);
        d.configurable = false;
        if (d.get === undefined && d.set === undefined) d.writable = false;
        delete proto[key];
        append(members, key);
        append(members, d);
      }
      append(members, 'valueOf');
      append(members, { __proto__: null, value: objectValueOf, writable: false, enumerable: false, configurable: false });
      append(members, symbolToPrimitive);
      append(members, { __proto__: null, value: undefined, writable: false, enumerable: false, configurable: false });
    };
    const install = (location, checkOrigin, deny) => {
      if (typeof checkOrigin !== 'function') {
        for (let i = 0; i < members.length; i += 2) defineProperty(location, members[i], members[i + 1]);
        return location;
      }
      let proxy;
      const isCrossLocation = (v) => {
        if (v === null || (typeof v !== 'object' && typeof v !== 'function')) return false;
        try { reflectGOPD(v, 'ancestorOrigins'); return false; }
        catch (e) { return e !== null && typeof e === 'object' && e.name === 'SecurityError'; }
      };
      const rebind = (fn, crossKind) => (typeof fn === 'function'
        ? new Proxy_(fn, { __proto__: null, apply: (f, thisArg, args) => {
            try { return apply(f, thisArg === proxy ? location : thisArg, args); }
            catch (e) {
              if (thisArg !== proxy && isCrossLocation(thisArg)) {
                if (crossKind === 'href') {
                  const url = args.length > 0 ? `${args[0]}` : 'undefined';
                  reflectSet(thisArg, 'href', url, thisArg);
                  return undefined;
                }
                if (crossKind === 'replace') {
                  return apply(reflectGet(thisArg, 'replace', thisArg), thisArg, args);
                }
                throw new DOMException_('Blocked a frame from accessing a cross-origin frame.', 'SecurityError');
              }
              throw e;
            }
          } })
        : fn);
      for (let i = 0; i < members.length; i += 2) {
        const key = members[i], orig = members[i + 1];
        const desc = { __proto__: null, enumerable: orig.enumerable, configurable: orig.configurable };
        if ('value' in orig) {
          desc.value = key === 'valueOf' ? orig.value : rebind(orig.value, key === 'replace' ? 'replace' : '');
          desc.writable = orig.writable;
        } else {
          desc.get = rebind(orig.get, '');
          desc.set = rebind(orig.set, key === 'href' ? 'href' : '');
        }
        defineProperty(location, key, desc);
      }
      const isCrossUndef = (k) => k === 'then' || k === toStringTag || k === symbolHasInstance || k === symbolIsConcatSpreadable;
      const crossReplace = (url) => { const fn = reflectGet(location, 'replace', location); apply(fn, location, [url]); };
      const crossSetHref = function (v) { if (this !== proxy) throw new TypeError_('Illegal invocation'); reflectSet(location, 'href', v, location); };
      const crossDescribe = (k) => {
        if (k === 'replace') return reflectGOPD(location, 'replace');
        if (k === 'href') return { __proto__: null, get: undefined, set: crossSetHref, enumerable: false, configurable: true };
        if (isCrossUndef(k)) return { __proto__: null, value: undefined, writable: false, enumerable: false, configurable: true };
        return deny(k);
      };
      proxy = new Proxy_(location, {
        __proto__: null,
        get(t, k, receiver) {
          if (!checkOrigin()) {
            const d = crossDescribe(k);
            if ('value' in d) return d.value;
            return deny(k);
          }
          return reflectGet(t, k, receiver === proxy ? t : receiver);
        },
        set(t, k, v, receiver) {
          if (!checkOrigin()) {
            if (k === 'href') {
              if (receiver !== proxy) throw new TypeError_('Illegal invocation');
              apply(crossSetHref, proxy, [v]);
              return true;
            }
            return deny(k);
          }
          return reflectSet(t, k, v, receiver === proxy ? (k === '__proto__' ? proxy : t) : receiver);
        },
        has(t, k) {
          if (!checkOrigin()) { crossDescribe(k); return true; }
          return reflectHas(t, k);
        },
        deleteProperty(t, k) {
          if (!checkOrigin()) return deny(k);
          return reflectDelete(t, k);
        },
        defineProperty(t, k, d) {
          if (!checkOrigin()) return deny(k);
          return reflectDefine(t, k, d);
        },
        getOwnPropertyDescriptor(t, k) {
          if (!checkOrigin()) return crossDescribe(k);
          return reflectGOPD(t, k);
        },
        ownKeys(t) {
          if (!checkOrigin()) return ['href', 'replace', 'then', toStringTag, symbolHasInstance, symbolIsConcatSpreadable];
          return ownKeys(t);
        },
        getPrototypeOf(t) {
          return checkOrigin() ? getPrototypeOf(t) : null;
        },
        setPrototypeOf(t, v) {
          return v === (checkOrigin() ? getPrototypeOf(t) : null);
        },
        isExtensible() {
          return true;
        },
        preventExtensions() {
          return false;
        },
      });
      return proxy;
    };
    return [hook, install];
  };

  const NativeModule = typeof WebAssembly === 'object' && WebAssembly !== null ? WebAssembly.Module : undefined;
  if (NativeModule !== undefined) {
    const wasmObj = WebAssembly;
    const NativeInstance = wasmObj.Instance;
    const NativeGlobal = wasmObj.Global;
    const NativeLinkError = wasmObj.LinkError;
    const NativeRefError = ReferenceError;
    const wmHas = WeakMap_.prototype.has;
    const objectToString = Object.prototype.toString;
    const strCharCodeAt = String_.prototype.charCodeAt;
    const byUrl = new Map_();
    const objToInstance = new WeakMap_();
    const syncs = [];
    const syncAll = () => {
      for (let i = 0; i < syncs.length; i++) syncs[i]();
    };
    if (typeof NativeGlobal === 'function' && NativeGlobal.prototype) {
      const valueDesc = getOwnPropertyDescriptor(NativeGlobal.prototype, 'value');
      if (valueDesc && typeof valueDesc.set === 'function') {
        const origSet = valueDesc.set;
        const valueSetter = named(function (v) {
          apply(origSet, this, [v]);
          syncAll();
        }, 'set value');
        defineProperty(NativeGlobal.prototype, 'value', {
          get: valueDesc.get,
          set: valueSetter,
          enumerable: valueDesc.enumerable,
          configurable: valueDesc.configurable,
        });
      }
    }
    const namespaceInstance = (ns) => {
      if (ns === null || typeof ns !== 'object' || apply(objectToString, ns, []) !== '[object Module]') {
        throw new TypeError_('Argument must be a WebAssembly module namespace object');
      }
      const keys = ownKeys(ns);
      for (let i = 0; i < keys.length; i++) {
        const k = keys[i];
        if (typeof k !== 'string') continue;
        let v;
        try {
          v = ns[k];
        } catch {
          continue;
        }
        if ((typeof v === 'function' || (v !== null && typeof v === 'object')) && apply(wmHas, objToInstance, [v])) {
          return apply(wmGet, objToInstance, [v]);
        }
      }
      throw new TypeError_('Module namespace is not a WebAssembly module');
    };
    defineProperty(wasmObj, 'namespaceInstance', {
      value: namespaceInstance,
      writable: true,
      enumerable: false,
      configurable: true,
    });
    const b64 = (s) => {
      const len = s.length;
      const pad = len >= 2 && s[len - 2] === '=' ? 2 : (len >= 1 && s[len - 1] === '=' ? 1 : 0);
      const out = new Uint8Array_((len >> 2) * 3 - pad);
      const dec = (c) => (c >= 65 && c <= 90 ? c - 65 : c >= 97 && c <= 122 ? c - 71 : c >= 48 && c <= 57 ? c + 4 : c === 43 ? 62 : 63);
      let j = 0;
      for (let i = 0; i < len; i += 4) {
        const a = dec(apply(strCharCodeAt, s, [i]));
        const b = dec(apply(strCharCodeAt, s, [i + 1]));
        const c = s[i + 2] === '=' ? 0 : dec(apply(strCharCodeAt, s, [i + 2]));
        const d = s[i + 3] === '=' ? 0 : dec(apply(strCharCodeAt, s, [i + 3]));
        const n = (a << 18) | (b << 12) | (c << 6) | d;
        out[j++] = (n >> 16) & 255;
        if (s[i + 2] !== '=') out[j++] = (n >> 8) & 255;
        if (s[i + 3] !== '=') out[j++] = n & 255;
      }
      return out;
    };
    defineProperty(wasmObj, Symbol.for('pyro.wasmEsm'), {
      value: {
        __proto__: null,
        LinkError: NativeLinkError,
        b64,
        compile: (bytes, opts) => (opts ? reflectConstruct(NativeModule, [bytes, opts]) : reflectConstruct(NativeModule, [bytes])),
        inst: (mod, imp) => reflectConstruct(NativeInstance, [mod, imp]),
        def: (obj, key, val) => defineProperty(obj, key, { value: val, writable: true, enumerable: true, configurable: true }),
        read: (obj, name) => {
          try {
            return obj[name];
          } catch (e) {
            if (e instanceof NativeRefError) throw new NativeLinkError(e.message);
            throw e;
          }
        },
        wrapFn: (fn, inst) => {
          apply(wmSet, objToInstance, [fn, inst]);
          const wrapped = new Proxy_(fn, {
            apply(target, thisArg, args) {
              try {
                return apply(target, thisArg, args);
              } finally {
                syncAll();
              }
            },
          });
          apply(wmSet, objToInstance, [wrapped, inst]);
          return wrapped;
        },
        regObj: (obj, inst) => {
          if (obj !== null && (typeof obj === 'object' || typeof obj === 'function')) {
            apply(wmSet, objToInstance, [obj, inst]);
          }
          return obj;
        },
        regUrl: (url, exportsObj) => { apply(mapSet, byUrl, [url, exportsObj]); },
        getUrl: (url) => apply(mapGet, byUrl, [url]),
        addSync: (fn) => { syncs[syncs.length] = fn; },
        syncAll,
      },
      writable: false,
      enumerable: false,
      configurable: false,
    });
  }
  // WebAssembly.Module is serializable (HTML "serializable objects", WebAssembly Web API
  // "serialization"): JavaScriptCore keeps no copy of a module's bytes, so every module a
  // realm makes (compile, instantiate's `module`, the constructor) is recorded here with a copy
  // of the bytes it was made from, out of reach of page script. The clone and the wire
  // format (structured_clone.rs, `wasmModules`) read them back and make a module from them
  // in the receiving realm: a new object each time, never the same one.
  const modules = new WeakMap();
  // A copy of the bytes of a BufferSource, `undefined` for anything else.
  const sourceBytes = (value) => {
    try {
      const view = viewBytes(value);
      if (view !== null) return new Uint8Array_(view);
      if (value === null || typeof value !== 'object') return undefined;
      apply(bufferLength, value, []);
      return new Uint8Array_(new Uint8Array_(value));
    } catch (_) { return undefined; }
  };
  const track = (module, bytes) => {
    // (A module over 64 MiB is not recorded, so it cannot be cloned either: the record is a second copy of its bytes.)
    if (bytes !== undefined && bytes.length <= 64 * 1024 * 1024 && module !== null && typeof module === 'object') apply(weakMapSet, modules, [module, bytes]);
    return module;
  };
  const tracker = {
    __proto__: null,
    // The bytes the module was made from (a Uint8Array), or undefined.
    bytesOf: (module) => (module !== null && typeof module === 'object' ? apply(weakMapGet, modules, [module]) : undefined),
    // A new module of `bytes` (a Uint8Array nothing else holds), made with the realm's own native constructor.
    // (Cluster-internal: the receiving realm is in the sender's agent cluster, checked at delivery, so this does not
    // go through the wasm CSP gate a script's own compile does.)
    make: (bytes) => track(reflectConstruct(NativeModule, [bytes]), bytes),
  };

  // fetch.rs `install_wasm_streaming`: WebAssembly.compileStreaming and
  // instantiateStreaming (WebAssembly Web API), which JavaScriptCore leaves to
  // its host (JSAPIGlobalObject's method table has no compileStreaming hook,
  // so the namespace lacks both). `read(response, method)` checks the
  // Response (MIME type, CORS-same-origin, ok status) and consumes its body as
  // an ArrayBuffer (response.rs `read_for_wasm`); the bytes then go through
  // the realm's own WebAssembly.compile and instantiate, captured here.
  //
  // CSP3 "EnsureCSPDoesNotBlockWasmByteCompilation" (csp.rs): `allowed()` (the
  // native cspWasm) runs the realm's wasm-eval check and reports its
  // violations. The returned `arm` (csp.rs `sync_wasm_gate`, once the realm's
  // policies lack 'wasm-unsafe-eval' and 'unsafe-eval') replaces compile,
  // instantiate and the Module constructor with gated ones, the property
  // descriptors kept; a realm without such a policy never sees a wrapper.
  // Armed, compiling bytes throws (rejects with) a CompileError before
  // anything else (as V8: before the argument is read, the streaming ones
  // before the source is); instantiate checks only bytes with a valid import
  // object, so its argument TypeErrors come first (as Chrome) and a compiled
  // Module passes.
  const wasmStreaming = (read, allowed, wrapImportFn) => {
    const wasm = typeof WebAssembly === 'object' && WebAssembly !== null ? WebAssembly : undefined;
    if (wasm === undefined) return undefined;
    const compile = wasm.compile, instantiate = wasm.instantiate;
    const Module = wasm.Module, CompileError = wasm.CompileError;
    const Promise_ = Promise, then = Promise.prototype.then, construct = Reflect.construct;
    let armed = false;
    let isWasmFunc = () => false;
    const refusal = (method) => new CompileError(
      `${method}: Refused to compile or instantiate WebAssembly module because neither 'wasm-unsafe-eval' nor 'unsafe-eval' is an allowed source of script in the Content Security Policy`);
    const rejection = (method) => {
      const error = refusal(method);
      return new Promise_((_, reject) => reject(error));
    };
    const blocked = () => armed && !allowed();
    // An ArrayBuffer or ArrayBuffer view (the bytes instantiate compiles), by brand.
    const isBufferSource = (value) => {
      if (isView(value)) return true;
      if (value === null || typeof value !== 'object') return false;
      try { apply(bufferLength, value, []); return true; } catch (_) { return false; }
    };
    const wrapImports = (importObject) => {
      if (typeof wrapImportFn !== 'function' || importObject === null || (typeof importObject !== 'object' && typeof importObject !== 'function')) {
        return importObject;
      }
      let out = null;
      for (const modName of ownKeys(importObject)) {
        if (typeof modName !== 'string') continue;
        const modDesc = getOwnPropertyDescriptor(importObject, modName);
        if (!modDesc || !modDesc.enumerable || !('value' in modDesc)) continue;
        const modVal = modDesc.value;
        if (modVal === null || (typeof modVal !== 'object' && typeof modVal !== 'function')) continue;
        let modOut = null;
        for (const impName of ownKeys(modVal)) {
          if (typeof impName !== 'string') continue;
          const impDesc = getOwnPropertyDescriptor(modVal, impName);
          if (!impDesc || !impDesc.enumerable || !('value' in impDesc)) continue;
          const fn = impDesc.value;
          if (typeof fn === 'function' && !isWasmFunc(fn)) {
            if (!modOut) {
              modOut = { __proto__: null };
              for (const k of ownKeys(modVal)) {
                const d = getOwnPropertyDescriptor(modVal, k);
                if (d && d.enumerable && 'value' in d) defineProperty(modOut, k, { __proto__: null, value: d.value, writable: true, enumerable: true, configurable: true });
              }
            }
            defineProperty(modOut, impName, { __proto__: null, value: wrapImportFn(fn), writable: true, enumerable: true, configurable: true });
          }
        }
        if (modOut) {
          if (!out) {
            out = { __proto__: null };
            for (const k of ownKeys(importObject)) {
              const d = getOwnPropertyDescriptor(importObject, k);
              if (d && d.enumerable && 'value' in d) defineProperty(out, k, { __proto__: null, value: d.value, writable: true, enumerable: true, configurable: true });
            }
          }
          defineProperty(out, modName, { __proto__: null, value: modOut, writable: true, enumerable: true, configurable: true });
        }
      }
      return out || importObject;
    };

    // `compile` and `instantiate` as they record the modules they make.
    const tracking = {
      compile() {
        const bytes = sourceBytes(arguments[0]);
        const promise = apply(compile, this, arguments);
        return bytes === undefined ? promise : apply(then, promise, [(module) => track(module, bytes)]);
      },
      instantiate() {
        const bytes = sourceBytes(arguments[0]);
        const args = arguments.length >= 2 ? [arguments[0], wrapImports(arguments[1]), ...Array.prototype.slice.call(arguments, 2)] : arguments;
        const promise = apply(instantiate, this, args);
        return apply(then, promise, [(result) => {
          if (result !== null && typeof result === 'object') {
            if (bytes !== undefined && result.module) track(result.module, bytes);
            tagExports(result.instance || result);
          }
          return result;
        }]);
      },
    };

    if (!('compileStreaming' in wasm)) {
      // Spec: "a promise resolved with source", then the response's bytes.
      const bytesOf = (source, method) =>
        apply(then, new Promise_(resolve => resolve(source)), [response => read(response, method)]);
      const methods = {
        compileStreaming(source, options) {
          if (blocked()) return rejection('WebAssembly.compileStreaming()');
          return apply(then, bytesOf(source, 'compileStreaming'),
            [bytes => apply(tracking.compile, wasm, options === undefined ? [bytes] : [bytes, options])]);
        },
        instantiateStreaming(source, importObject, options) {
          if (blocked()) return rejection('WebAssembly.instantiateStreaming()');
          if (importObject !== undefined && (importObject === null || (typeof importObject !== 'object' && typeof importObject !== 'function')))
            return new Promise_((_, reject) => reject(new TypeError_("Failed to execute 'instantiateStreaming' on 'WebAssembly': Argument 1 must be an object")));
          return apply(then, bytesOf(source, 'instantiateStreaming'),
            [bytes => apply(tracking.instantiate, wasm, options === undefined ? [bytes, importObject] : [bytes, importObject, options])]);
        },
      };
      for (const name of ['compileStreaming', 'instantiateStreaming']) {
        const method = methods[name];
        defineProperty(method, 'length', { value: 1, configurable: true });
        defineProperty(wasm, name, { value: method, writable: true, enumerable: true, configurable: true });
      }
    }

    // `replacement` in `object[name]`'s place, with its name and length and
    // the descriptor of the property it replaces.
    const replace = (object, name, original, replacement) => {
      const own = getOwnPropertyDescriptor(object, name);
      if (own === undefined || own.value !== original) return false;
      defineProperty(replacement, 'length', { __proto__: null, value: original.length, configurable: true });
      defineProperty(replacement, 'name', { __proto__: null, value: original.name, configurable: true });
      defineProperty(object, name, { __proto__: null, value: replacement, writable: own.writable, enumerable: own.enumerable, configurable: own.configurable });
      return true;
    };
    if (typeof compile === 'function') {
      replace(wasm, 'compile', compile, {
        compile() {
          if (blocked()) return rejection('WebAssembly.compile()');
          return apply(tracking.compile, this, arguments);
        },
      }.compile);
    }
    if (typeof instantiate === 'function') {
      replace(wasm, 'instantiate', instantiate, {
        instantiate(source, importObject) {
          // (Anything else, a Module or a bad argument, goes to the native: its TypeErrors first.)
          const imports = importObject === undefined
            || (importObject !== null && (typeof importObject === 'object' || typeof importObject === 'function'));
          if (imports && isBufferSource(source) && blocked()) return rejection('WebAssembly.instantiate()');
          return apply(tracking.instantiate, this, arguments);
        },
      }.instantiate);
    }
    if (typeof Module === 'function') {
      const prototype = Module.prototype;
      const Gated = function (bytes) {
        'use strict';
        // Called without new: the native's TypeError.
        if (new.target === undefined) return apply(Module, this, arguments);
        if (blocked()) throw refusal('WebAssembly.Module()');
        const copy = sourceBytes(arguments[0]);
        return track(construct(Module, arguments, new.target), copy);
      };
      // The statics (exports, imports, customSections) and prototype, as
      // the native has them, so instanceof and the IDL checks hold.
      for (const key of ownKeys(Module)) {
        if (key === 'length' || key === 'name') continue;
        const descriptor = getOwnPropertyDescriptor(Module, key);
        descriptor.__proto__ = null;
        defineProperty(Gated, key, descriptor);
      }
      if (replace(wasm, 'Module', Module, Gated) && prototype !== null && typeof prototype === 'object') {
        const own = getOwnPropertyDescriptor(prototype, 'constructor');
        if (own !== undefined && own.value === Module)
          defineProperty(prototype, 'constructor', { __proto__: null, value: Gated, writable: own.writable, enumerable: own.enumerable, configurable: own.configurable });
      }
    }

    // JS Type Reflection (`Global`/`Memory`/`Table`/`Tag`.prototype.type) + Type Reflection `WebAssembly.Function`.
    const wrapWasmCtor = (name, onConstruct, proxyDesc = true) => {
      const Orig = wasm[name];
      if (typeof Orig !== 'function') return undefined;
      const Wrapped = function () {
        'use strict';
        if (new.target === undefined) return apply(Orig, this, arguments);
        if (!proxyDesc) {
          const inst = construct(Orig, arguments, new.target);
          onConstruct(inst, null);
          return inst;
        }
        const rawDesc = arguments.length > 0 ? arguments[0] : undefined;
        let captured = null;
        let args = arguments;
        if (rawDesc !== null && (typeof rawDesc === 'object' || typeof rawDesc === 'function')) {
          captured = { __proto__: null };
          const descProxy = new Proxy_(rawDesc, {
            __proto__: null,
            get(t, k) {
              const v = reflectGet(t, k, t);
              if (typeof k === 'string') captured[k] = v;
              return v;
            },
          });
          args = [descProxy];
          for (let i = 1; i < arguments.length; i++) append(args, arguments[i]);
        }
        const inst = construct(Orig, args, new.target);
        if (captured !== null || onConstruct.length <= 1) onConstruct(inst, captured);
        return inst;
      };
      for (const key of ownKeys(Orig)) {
        if (key === 'length' || key === 'name') continue;
        const descriptor = getOwnPropertyDescriptor(Orig, key);
        descriptor.__proto__ = null;
        defineProperty(Wrapped, key, descriptor);
      }
      setPrototypeOf(Wrapped, getPrototypeOf(Orig));
      if (replace(wasm, name, Orig, Wrapped) && Orig.prototype !== null && typeof Orig.prototype === 'object') {
        const own = getOwnPropertyDescriptor(Orig.prototype, 'constructor');
        if (own !== undefined && own.value === Orig) {
          defineProperty(Orig.prototype, 'constructor', { __proto__: null, value: Wrapped, writable: own.writable, enumerable: own.enumerable, configurable: own.configurable });
        }
      }
      return Orig;
    };
    const defineProtoMethod = (proto, name, fn, len = 0) => {
      if (!proto || getOwnPropertyDescriptor(proto, name) !== undefined) return;
      defineProperty(fn, 'length', { __proto__: null, value: len, configurable: true });
      defineProperty(fn, 'name', { __proto__: null, value: name, configurable: true });
      defineProperty(proto, name, { __proto__: null, value: fn, writable: true, enumerable: true, configurable: true });
    };
    const resolveNum = (v) => (typeof v === 'number' ? v : Number_(v));
    const resolveStr = (v) => (typeof v === 'function' ? v() : v);

    const globalMeta = new WeakMap_();
    const OrigGlobal = wrapWasmCtor('Global', (inst, cap) => {
      if (cap === null) return;
      const rawVal = cap.value;
      apply(wmSet, globalMeta, [inst, {
        __proto__: null,
        mutable: Boolean_(cap.mutable),
        value: typeof rawVal === 'string' ? rawVal : () => String_(rawVal),
      }]);
    });
    if (OrigGlobal) {
      defineProtoMethod(OrigGlobal.prototype, 'type', function type() {
        const m = apply(wmGet, globalMeta, [this]);
        if (m === undefined) throw new TypeError_('WebAssembly.Global.prototype.type called on incompatible object');
        return { mutable: m.mutable, value: resolveStr(m.value) };
      });
    }

    const memoryMeta = new WeakMap_();
    const OrigMemory = wrapWasmCtor('Memory', (inst, cap) => {
      if (cap === null) return;
      const min = cap.minimum !== undefined ? cap.minimum : cap.initial;
      const hasShared = 'shared' in cap && cap.shared !== undefined;
      apply(wmSet, memoryMeta, [inst, {
        __proto__: null,
        minimum: min,
        maximum: cap.maximum,
        shared: hasShared ? Boolean_(cap.shared) : undefined,
      }]);
    });
    if (OrigMemory) {
      defineProtoMethod(OrigMemory.prototype, 'type', function type() {
        const m = apply(wmGet, memoryMeta, [this]);
        if (m === undefined) throw new TypeError_('WebAssembly.Memory.prototype.type called on incompatible object');
        const out = { minimum: resolveNum(m.minimum) };
        if (m.maximum !== undefined) out.maximum = resolveNum(m.maximum);
        if (m.shared !== undefined) out.shared = m.shared;
        return out;
      });
    }

    const tagMeta = new WeakMap_();
    const OrigTag = wrapWasmCtor('Tag', (inst, cap) => {
      if (cap === null) return;
      const params = cap.parameters !== undefined ? arrayFrom(cap.parameters, String_) : [];
      apply(wmSet, tagMeta, [inst, params]);
    });
    if (OrigTag) {
      defineProtoMethod(OrigTag.prototype, 'type', function type() {
        const m = apply(wmGet, tagMeta, [this]);
        if (m === undefined) throw new TypeError_('WebAssembly.Tag.prototype.type called on incompatible object');
        return { parameters: arrayFrom(m) };
      });
    }

    const tableMeta = new WeakMap_();
    const tableJsFuncs = new WeakMap_();
    const OrigTable = wrapWasmCtor('Table', (inst, cap) => {
      if (cap === null) return;
      const min = cap.minimum !== undefined ? cap.minimum : cap.initial;
      const rawEl = cap.element;
      apply(wmSet, tableMeta, [inst, {
        __proto__: null,
        element: typeof rawEl === 'string' ? rawEl : () => String_(rawEl),
        minimum: min,
        maximum: cap.maximum,
      }]);
    });
    if (OrigTable) {
      defineProtoMethod(OrigTable.prototype, 'type', function type() {
        const m = apply(wmGet, tableMeta, [this]);
        if (m === undefined) throw new TypeError_('WebAssembly.Table.prototype.type called on incompatible object');
        const out = { element: resolveStr(m.element), minimum: resolveNum(m.minimum) };
        if (m.maximum !== undefined) out.maximum = resolveNum(m.maximum);
        return out;
      });
    }

    let tagExports = (instance) => instance;
    if (wasm.Function === undefined) {
      const VALID_VALTYPES = ['i32', 'i64', 'f32', 'f64', 'v128', 'externref', 'anyfunc', 'funcref'];
      const funcMeta = new WeakMap_();
      const validateValTypeArray = (val, field) => {
        if (val === null || (typeof val !== 'object' && typeof val !== 'function')) {
          throw new TypeError_(`Failed to construct 'WebAssembly.Function': '${field}' must be a sequence.`);
        }
        const raw = arrayFrom(val);
        const out = [];
        for (let i = 0; i < raw.length; i++) {
          const item = raw[i];
          if (typeof item !== 'string' || !apply(arrayIncludes, VALID_VALTYPES, [item])) {
            throw new TypeError_(`Failed to construct 'WebAssembly.Function': invalid ${field} value type.`);
          }
          append(out, item);
        }
        return out;
      };
      const WasmFunction = function Function(type, func) {
        'use strict';
        if (new.target === undefined) {
          throw new TypeError_("Failed to construct 'WebAssembly.Function': Please use the 'new' operator.");
        }
        if (arguments.length < 2) {
          throw new TypeError_(`Failed to construct 'WebAssembly.Function': 2 arguments required, but only ${arguments.length} present.`);
        }
        if (type === null || (typeof type !== 'object' && typeof type !== 'function')) {
          throw new TypeError_("Failed to construct 'WebAssembly.Function': argument 0 must be an object.");
        }
        const rawParams = type.parameters;
        const rawResults = type.results;
        if (rawParams === undefined || rawResults === undefined) {
          throw new TypeError_("Failed to construct 'WebAssembly.Function': 'parameters' and 'results' are required.");
        }
        const parameters = validateValTypeArray(rawParams, 'parameters');
        const results = validateValTypeArray(rawResults, 'results');
        if (typeof func !== 'function') {
          throw new TypeError_("Failed to construct 'WebAssembly.Function': argument 1 must be a function.");
        }
        // Arrow wrapper: natively callable and natively non-constructible.
        const wrapper = (...args) => apply(func, undefined, args);
        setPrototypeOf(wrapper, new.target === WasmFunction ? WasmFunctionProto : new.target.prototype);
        apply(wmSet, funcMeta, [wrapper, { __proto__: null, parameters, results }]);
        return wrapper;
      };
      const WasmFunctionProto = WasmFunction.prototype;
      const FuncProto = getPrototypeOf(() => {});
      setPrototypeOf(WasmFunctionProto, FuncProto);
      defineProperty(WasmFunction, 'length', { __proto__: null, value: 2, configurable: true });
      defineProperty(WasmFunctionProto, toStringTag, { __proto__: null, value: 'WebAssembly.Function', configurable: true });
      isWasmFunc = (v) => getPrototypeOf(v) === WasmFunctionProto;
      defineProtoMethod(WasmFunctionProto, 'type', function type() {
        const m = apply(wmGet, funcMeta, [this]);
        if (m === undefined) throw new TypeError_('WebAssembly.Function.prototype.type called on incompatible object');
        return { parameters: arrayFrom(m.parameters), results: arrayFrom(m.results) };
      });
      defineProperty(wasm, 'Function', { __proto__: null, value: WasmFunction, writable: true, enumerable: true, configurable: true });

      tagExports = (instance) => {
        if (instance === null || typeof instance !== 'object') return instance;
        const ex = reflectGet(instance, 'exports', instance);
        if (ex === null || typeof ex !== 'object') return instance;
        for (const k of ownKeys(ex)) {
          const v = reflectGet(ex, k, ex);
          if (typeof v === 'function' && getPrototypeOf(v) === FuncProto && getOwnPropertyDescriptor(v, 'prototype') === undefined) {
            setPrototypeOf(v, WasmFunctionProto);
          }
        }
        return instance;
      };
      wrapWasmCtor('Instance', (inst) => { tagExports(inst); }, false);

      if (OrigTable && OrigTable.prototype) {
        const origGet = OrigTable.prototype.get;
        const origSet = OrigTable.prototype.set;
        if (typeof origGet === 'function' && typeof origSet === 'function') {
          replace(OrigTable.prototype, 'set', origSet, function set(index, value) {
            if (arguments.length < 1) return apply(origSet, this, arguments);
            if (value !== null && typeof value === 'function' && apply(wmGet, funcMeta, [value]) !== undefined) {
              apply(origSet, this, [index, null]);
              const idx = index >>> 0;
              let map = apply(wmGet, tableJsFuncs, [this]);
              if (map === undefined) {
                map = new Map_();
                apply(wmSet, tableJsFuncs, [this, map]);
              }
              apply(mapSet, map, [idx, value]);
              return undefined;
            }
            const res = apply(origSet, this, arguments);
            const map = apply(wmGet, tableJsFuncs, [this]);
            if (map !== undefined) apply(mapDelete, map, [index >>> 0]);
            return res;
          });
          replace(OrigTable.prototype, 'get', origGet, function get(index) {
            const res = apply(origGet, this, arguments);
            if (res === null) {
              const map = apply(wmGet, tableJsFuncs, [this]);
              if (map !== undefined) {
                const stored = apply(mapGet, map, [index >>> 0]);
                if (stored !== undefined) return stored;
              }
            } else if (typeof res === 'function' && getPrototypeOf(res) === FuncProto && getOwnPropertyDescriptor(res, 'prototype') === undefined) {
              setPrototypeOf(res, WasmFunctionProto);
            }
            return res;
          });
        }
      }
    }
    return () => { armed = true; };
  };

  // highlights.js: the realm's pristine Set and Map operations as functions of the receiver, and the
  // Object functions it defines its interfaces with: the module is made on first use, after page
  // script may have replaced `Set.prototype.add` (WPT Highlight-setlike-tampered-Set-prototype).
  const highlightPrimitives = (() => {
    const S = Set.prototype, M = Map.prototype, Set_ = Set, Map_ = Map;
    const un = (proto, name) => { const f = proto[name]; return (self, a, b) => apply(f, self, [a, b]); };
    const size = (proto) => { const g = getOwnPropertyDescriptor(proto, 'size').get; return (self) => apply(g, self, []); };
    return freeze({
      __proto__: null,
      newSet: () => new Set_(), newMap: () => new Map_(),
      setAdd: un(S, 'add'), setDelete: un(S, 'delete'), setClear: un(S, 'clear'), setHas: un(S, 'has'),
      setValues: un(S, 'values'), setEntries: un(S, 'entries'), setSize: size(S),
      mapSet: un(M, 'set'), mapGet: un(M, 'get'), mapDelete: un(M, 'delete'), mapClear: un(M, 'clear'), mapHas: un(M, 'has'),
      mapKeys: un(M, 'keys'), mapValues: un(M, 'values'), mapEntries: un(M, 'entries'), mapSize: size(M),
      defineProperty, getOwnPropertyDescriptor,
    });
  })();

  // rtc_peer_connection.js: the realm's pristine FinalizationRegistry, as functions of the registry. The module is made
  // on first use; a page that replaced `FinalizationRegistry` before then would otherwise be handed the callback that
  // frees a peer connection's slot together with the state it frees (and so lift the cap on live connections).
  const rtcPrimitives = (() => {
    const R = typeof FinalizationRegistry === 'function' ? FinalizationRegistry : null;
    if (!R) return freeze({ __proto__: null, newRegistry: null });
    const register = R.prototype.register, unregister = R.prototype.unregister;
    return freeze({
      __proto__: null,
      newRegistry: (f) => new R(f),
      register: (self, target, held) => { apply(register, self, [target, held, held]); },
      unregister: (self, held) => { apply(unregister, self, [held]); },
    });
  })();

  // The realm's pristine intrinsics for every lazily made module (lazy_module.rs hands this object to a module's
  // factory as its second argument). A lazy module is made on the page's first use of one of its interfaces, which is
  // after page script ran: a module that took `Uint8Array`, `JSON.parse`, `WeakMap.prototype.get` or `Array.prototype.includes`
  // from the live realm then ran the page's replacement on whatever it handled. Everything here was captured before any page
  // script and the bundle is frozen with a null prototype; methods are the functions themselves, called with the realm's
  // `Reflect.apply` (`apply(arrayPush, list, [x])`), so a module never looks a method up on an object the page can reach.
  // Anything a module must keep from the page (key bytes, trust verdicts) is held natively instead; this bundle is for the
  // glue around it.
  const intrinsics = (() => {
    const getter = (proto, key) => getOwnPropertyDescriptor(proto, key).get;
    const AP = Array.prototype, SP = String.prototype, U8P = Uint8Array_.prototype, TAP = getPrototypeOf(U8P);
    const ABP = ArrayBuffer.prototype, DVP = DataView.prototype;
    const Promise_ = Promise, promiseResolve = Promise.resolve, promiseReject = Promise.reject;
    const wmGet = WeakMap.prototype.get, wmSet = WeakMap.prototype.set, wmHas = WeakMap.prototype.has, WeakMap_ = WeakMap;
    const WeakRef_ = WeakRef, wrDeref = WeakRef.prototype.deref;
    const Map_ = Map, Number_ = Number, DataView_ = DataView, BigInt_ = BigInt;
    return freeze({
      __proto__: null,
      apply, construct: reflectConstruct,
      Uint8Array: Uint8Array_, ArrayBuffer, Promise: Promise_, TypeError: TypeError_, RangeError: RangeError_, EvalError, String: String_,
      Number: Number_, BigInt: BigInt_, DataView: DataView_, Map: Map_, isFinite: isFinite_, setPrototypeOf,
      EventTarget: typeof EventTarget === 'function' ? EventTarget : undefined,
      domException: (name, message) => new DOMException_(message, name),
      defineProperty, getOwnPropertyDescriptor, getOwnPropertyNames: Object.getOwnPropertyNames, keys: Object.keys, freeze,
      isFrozen: Object.isFrozen, getPrototypeOf, create, isArray: Array.isArray,
      append, arrayPush, arraySlice: AP.slice, arrayJoin: AP.join,
      strReplace: SP.replace, strSplit: SP.split, strTrim: SP.trim, strSlice: SP.slice,
      strToLowerCase: SP.toLowerCase, strCharCodeAt: SP.charCodeAt, fromCharCode: String.fromCharCode,
      isView: ArrayBuffer.isView, abLength: getter(ABP, 'byteLength'), abSlice: ABP.slice,
      viewBuffer: getter(TAP, 'buffer'), viewOffset: getter(TAP, 'byteOffset'), viewLength: getter(TAP, 'byteLength'),
      typedTag: getter(TAP, toStringTag),
      dvBuffer: getter(DVP, 'buffer'), dvOffset: getter(DVP, 'byteOffset'), dvLength: getter(DVP, 'byteLength'),
      u8Slice: U8P.slice, u8Set: U8P.set,
      jsonParse: JSON.parse, jsonStringify: JSON.stringify,
      promiseResolve: (value) => apply(promiseResolve, Promise_, [value]),
      promiseReject: (value) => apply(promiseReject, Promise_, [value]),
      promiseThen: Promise_.prototype.then,
      newWeakMap: () => new WeakMap_(),
      weakMapGet: (map, key) => apply(wmGet, map, [key]),
      weakMapSet: (map, key, value) => { apply(wmSet, map, [key, value]); },
      weakMapHas: (map, key) => apply(wmHas, map, [key]),
      newWeakRef: (value) => new WeakRef_(value),
      weakRefDeref: (wr) => apply(wrDeref, wr, []),
      symbolIterator, symbolToStringTag: toStringTag,
      mathTrunc: Math.trunc,
      // The realm's global object (`globalThis` is a property the page can replace), its timer and Event, and EventTarget's
      // dispatch, for a module that fires an event of its own in a task of the page's event loop (a function is undefined
      // when the global had none at install: the module then falls back to the live one).
      global: globalThis,
      setTimeout: typeof setTimeout === 'function' ? setTimeout : undefined,
      Event: typeof Event === 'function' ? Event : undefined,
      dispatchEvent: typeof EventTarget === 'function' ? EventTarget.prototype.dispatchEvent : undefined,
    });
  })();

  // HTML agent formalism: Window's [[CanBlock]] is false, so Atomics.wait must throw TypeError.
  // DedicatedWorker and SharedWorker have [[CanBlock]] = true; ServiceWorker overrides it in worker_scope.rs.
  if (typeof Window === 'function' && typeof Atomics === 'object' && Atomics !== null && typeof Atomics.wait === 'function') {
    const TE = TypeError;
    defineProperty(Atomics, 'wait', {
      value: function wait() { throw new TE('Atomics.wait cannot be called in this context'); },
      writable: true, enumerable: false, configurable: true,
    });
  }

  const datasetProxies = new WeakMap_();
  const datasetProxy = (real) => {
    const existing = apply(wmGet, datasetProxies, [real]);
    if (existing !== undefined) return existing;
    const proxy = new Proxy_(create(null), {
      __proto__: null,
      getPrototypeOf: () => getPrototypeOf(real),
      setPrototypeOf: (_, p) => reflectSetPrototypeOf(real, p),
      isExtensible: () => reflectIsExtensible(real),
      preventExtensions: () => reflectPreventExtensions(real),
      getOwnPropertyDescriptor(_, k) {
        const d = reflectGOPD(real, k);
        if (d === undefined || typeof k === 'symbol') return d;
        return { __proto__: null, value: d.value, writable: true, enumerable: true, configurable: true };
      },
      defineProperty: (_, k, desc) => reflectDefine(real, k, desc),
      has: (_, k) => reflectHas(real, k),
      get: (_, k, r) => reflectGet(real, k, r),
      set: (_, k, v) => reflectSet(real, k, v, real),
      deleteProperty: (_, k) => reflectDelete(real, k),
      ownKeys: () => ownKeys(real),
    });
    apply(wmSet, datasetProxies, [real, proxy]);
    return proxy;
  };

  // CustomStateSet: completes CustomStateSet.prototype's setlike<DOMString>
  // members once its interface is populated (`after_populate`).
  const customStateSet = (states) => (proto) => {
    const Set_ = Set, setProto = Set_.prototype;
    const setValues = setProto.values, setEntries = setProto.entries, setAdd = setProto.add,
      setDelete = setProto.delete, setClear = setProto.clear;
    const nativeAdd = proto.add, nativeDelete = proto.delete, nativeClear = proto.clear, nativeHas = proto.has;
    const mirrors = new WeakMap_();
    const mirror = (o) => {
      let m = apply(wmGet, mirrors, [o]);
      if (m === undefined) {
        m = new Set_();
        const current = states(o);
        for (let i = 0; i < current.length; i++) apply(setAdd, m, [current[i]]);
        apply(wmSet, mirrors, [o, m]);
      }
      return m;
    };
    const method = (name, length, fn) => {
      defineProperty(fn, 'name', { __proto__: null, value: name, configurable: true });
      defineProperty(fn, 'length', { __proto__: null, value: length, configurable: true });
      defineProperty(proto, name, { __proto__: null, value: fn, writable: true, enumerable: true, configurable: true });
      return fn;
    };
    method('add', 1, function (value) {
      if (arguments.length < 1) return apply(nativeAdd, this, []);
      value = `${value}`;
      apply(nativeAdd, this, [value]);
      apply(setAdd, mirror(this), [value]);
      return this;
    });
    method('delete', 1, function (value) {
      if (arguments.length < 1) return apply(nativeDelete, this, []);
      value = `${value}`;
      const deleted = apply(nativeDelete, this, [value]);
      apply(setDelete, mirror(this), [value]);
      return deleted;
    });
    method('clear', 0, function () {
      apply(nativeClear, this, []);
      apply(setClear, mirror(this), []);
    });
    const brand = (o) => { apply(nativeHas, o, ['']); return mirror(o); };
    const values = method('values', 0, function () { return apply(setValues, brand(this), []); });
    method('keys', 0, function () { return apply(setValues, brand(this), []); });
    defineProperty(proto, symbolIterator, { __proto__: null, value: values, writable: true, configurable: true });
    method('entries', 0, function () { return apply(setEntries, brand(this), []); });
    method('forEach', 1, function (callback, thisArg) {
      if (typeof callback !== 'function') throw new TypeError_('CustomStateSet.forEach: callback is not a function');
      for (const v of apply(setValues, brand(this), [])) apply(callback, thisArg, [v, v, this]);
    });
  };

  const childUnscopables = unscopable(child);
  return {
    defineProperty,
    intrinsics,
    datasetProxy,
    highlightPrimitives,
    rtcPrimitives,
    blobParts: [blobParts, blobPopulated],
    encoding: { __proto__: null, viewBytes, encodeIntoCapacity, checkFixedBufferSource, decodeFastCheck, fixedByteView, privateDecoderView, chunkTransferList, copyChunkInput, copyChunkTo, webIdlNumber: value => +value },
    mutationOptions,
    intersection: [intersectionThresholds, freeze],
    formData: [formDataPopulated, formDataIteratorPopulated],
    eventCountsPopulated,
    storage: [storagePopulated, storageProxyFactory, unwrapStorage],
    headers: [headersHelpers, headersPopulated],
    urlSearchParams,
    fontFeatureMap,
    mediaSourceStatics(_prototype, constructor) {
      const descriptor = getOwnPropertyDescriptor({ get canConstructInDedicatedWorker() { return true; } }, 'canConstructInDedicatedWorker');
      defineProperty(constructor, 'canConstructInDedicatedWorker', descriptor);
    },
    iframePermissionsPolicy(nativeGet) {
      return (proto) => {
        defineProperty(proto, 'permissionsPolicy', {
          __proto__: null,
          get: named(function () { return nativeGet(this); }, 'get permissionsPolicy'),
          enumerable: true,
          configurable: true,
        });
      };
    },
    structuredClone: [
      (init) => {
        let impl;
        return function structuredClone(value, options = undefined) {
          return apply(impl || (impl = init()), this, arguments);
        };
      },
      tracker,
      [bindCall, bindCall(Object.prototype.propertyIsEnumerable)],
    ],
    wasmStreaming,
    // Element's own [Unscopable] `slot` (DOM) joins ChildNode's and ParentNode's.
    unscopables: [unscopable([...child, ...parent, 'slot']), childUnscopables, childUnscopables, unscopable([...parent, 'fullscreen']), unscopable(parent)],
    // An enumerable, configurable getter on the global (pyro-browser's
    // `window[0]`.. frame indices).
    accessor: (global, key, get) => defineProperty(global, key, { get, enumerable: true, configurable: true }),
    locationUnforgeables,
    animGroupClasses: (ensureImpl) => {
      const enumProto = (C) => {
        for (const k of ownKeys(C.prototype)) {
          if (k === 'constructor' || typeof k === 'symbol') continue;
          const d = getOwnPropertyDescriptor(C.prototype, k);
          if (d && d.configurable) { d.enumerable = true; defineProperty(C.prototype, k, d); }
        }
      };
      class AnimationNodeList {
        constructor() { throw new TypeError_('Illegal constructor'); }
        get length() { return ensureImpl().nodeListLength(this); }
        item(index) {
          if (arguments.length < 1) throw new TypeError_("Failed to execute 'item' on 'AnimationNodeList': 1 argument required, but only 0 present.");
          return ensureImpl().nodeListItem(this, index);
        }
      }
      class GroupEffect {
        constructor(children, timing = undefined) {
          if (arguments.length < 1) throw new TypeError_("Failed to construct 'GroupEffect': 1 argument required, but only 0 present.");
          ensureImpl().initGroup(this, children, timing, AnimationNodeList);
        }
        get children() { return ensureImpl().children(this); }
        get firstChild() { return ensureImpl().firstChild(this); }
        get lastChild() { return ensureImpl().lastChild(this); }
        clone() { return ensureImpl().cloneGroup(this, GroupEffect); }
        prepend(...items) { return ensureImpl().prepend(this, items); }
        append(...items) { return ensureImpl().append(this, items); }
      }
      class SequenceEffect extends GroupEffect {
        constructor(children, timing = undefined) {
          if (arguments.length < 1) throw new TypeError_("Failed to construct 'SequenceEffect': 1 argument required, but only 0 present.");
          super(children, timing);
        }
        clone() { return ensureImpl().cloneSeq(this, SequenceEffect); }
      }
      defineProperty(AnimationNodeList.prototype, toStringTag, { value: 'AnimationNodeList', configurable: true });
      defineProperty(GroupEffect.prototype, toStringTag, { value: 'GroupEffect', configurable: true });
      defineProperty(SequenceEffect.prototype, toStringTag, { value: 'SequenceEffect', configurable: true });
      enumProto(AnimationNodeList);
      enumProto(GroupEffect);
      enumProto(SequenceEffect);
      return { __proto__: null, AnimationNodeList, GroupEffect, SequenceEffect };
    },
    customStateSet,
  };
})()
