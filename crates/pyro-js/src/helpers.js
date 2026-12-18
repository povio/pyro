// Internal per-realm helpers. Evaluated once per realm before any page script;
// the returned object is held natively and is not reachable from page globals.
// Captures intrinsics up front so later page monkey-patching cannot affect them.
(function () {
  'use strict';
  const O = Object;
  const defineProperty = O.defineProperty;
  const getPrototypeOf = O.getPrototypeOf;
  const objectCreate = O.create;
  const setPrototypeOf = O.setPrototypeOf;
  const getOwnPropertyNames = O.getOwnPropertyNames;
  const getOwnPropertySymbols = O.getOwnPropertySymbols;
  const getOwnPropertyDescriptor = O.getOwnPropertyDescriptor;
  const ArrayProto = Array.prototype;
  // An indexed iterable's members (`iterable` below), as the realm made them.
  const arrayIterableNames = ['entries', 'keys', 'values', 'forEach'];
  const arrayIterables = [ArrayProto.entries, ArrayProto.keys, ArrayProto.values, ArrayProto.forEach];
  // Intrinsics are invoked only through the captured Reflect.apply: a page
  // replacing Function.prototype.call/apply/bind cannot intercept them.
  const apply = Reflect.apply;
  const reflectGet = Reflect.get;
  const reflectSet = Reflect.set;
  const reflectHas = Reflect.has;
  const reflectOwnKeys = Reflect.ownKeys;
  const reflectGOPD = Reflect.getOwnPropertyDescriptor;
  const reflectDefine = Reflect.defineProperty;
  const reflectDelete = Reflect.deleteProperty;
  const reflectGetPrototypeOf = Reflect.getPrototypeOf;
  const reflectSetPrototypeOf = Reflect.setPrototypeOf;
  const reflectIsExtensible = Reflect.isExtensible;
  const ProxyC = Proxy;
  const reflectPreventExtensions = Reflect.preventExtensions;
  const reflectConstruct = Reflect.construct;
  // Interface state for member installation after disposal (see realm.rs
  // populate_disposed); `populated` is kept in sync by the native side.
  // Held here, so it lives exactly as long as some interface proxy (whose
  // handler's traps reference this object) is reachable. `hooks[id]` runs
  // once class `id` is populated (realm.rs `after_populate`); most classes
  // have none, and a read of a missing one must not reach Array.prototype.
  const classProtos = { __proto__: null };
  const classTargets = { __proto__: null };
  const populated = { __proto__: null };
  const hooks = { __proto__: null };
  const P = Promise;
  const promiseThen = P.prototype.then;
  const promiseResolveFn = P.resolve;
  const promiseResolve = (v) => apply(promiseResolveFn, P, [v]);
  // Native microtask scheduling must not consult page-controlled Promise
  // constructors/species. A polyfill may itself use queueMicrotask there,
  // causing unbounded recursive scheduling through the host bridge.
  // This private settled seed selects the intrinsic default constructor and
  // never escapes the helper closure; ordinary value assimilation is unchanged.
  const microtaskSeed = promiseResolve(undefined);
  defineProperty(microtaskSeed, 'constructor', { value: undefined });
  const hasInstance = Function.prototype[Symbol.hasInstance];
  const WM = WeakMap;
  const wmGet = WM.prototype.get;
  const wmSet = WM.prototype.set;
  const wmHas = WM.prototype.has;
  const setAdd = Set.prototype.add;
  const setHas = Set.prototype.has;
  const arraySlice = Array.prototype.slice;
  const stringSlice = String.prototype.slice;
  const stringToLowerCase = String.prototype.toLowerCase;
  const arrayPush = Array.prototype.push;
  const arrayConcat = Array.prototype.concat;
  const isArray = Array.isArray;
  const toStringTag = Symbol.toStringTag;
  const symbolHasInstance = Symbol.hasInstance;
  const symbolIsConcatSpreadable = Symbol.isConcatSpreadable;
  const symbolIterator = Symbol.iterator;
  const objToString = O.prototype.toString;
  const fnToString = Function.prototype.toString;
  const nativeInterfaceStrings = new WM();
  const wrappedFnToString = {
    toString() {
      const mapped = apply(wmGet, nativeInterfaceStrings, [this]);
      if (mapped !== undefined) {
        return typeof mapped === 'number' ? `function ${interfaceNames[mapped]}() { [native code] }` : mapped;
      }
      return apply(fnToString, this, []);
    },
  }.toString;
  apply(wmSet, nativeInterfaceStrings, [wrappedFnToString, 'function toString() { [native code] }']);
  defineProperty(Function.prototype, 'toString', { value: wrappedFnToString, writable: true, enumerable: false, configurable: true });
  const ErrorCtor = Error;
  const RegExpC = RegExp, DateC = Date, MapC = Map, SetC = Set, WeakMapC = WeakMap, WeakSetC = WeakSet;
  const ArrayBufferC = ArrayBuffer, DataViewC = DataView;
  const isView = ArrayBuffer.isView;
  // Remote-object previews and internal properties (CDP Runtime).
  const jsonStringify = JSON.stringify;
  const jsonParse = JSON.parse;
  const objectIs = O.is;
  const symbolToString = Symbol.prototype.toString;
  const mapEntries = MapC.prototype.entries, setValues = SetC.prototype.values;
  const mapGet = MapC.prototype.get, mapSet = MapC.prototype.set;
  const mapSize = getOwnPropertyDescriptor(MapC.prototype, 'size').get;
  const setSize = getOwnPropertyDescriptor(SetC.prototype, 'size').get;
  const mapIterNext = getPrototypeOf(new MapC().entries()).next;
  const setIterNext = getPrototypeOf(new SetC().values()).next;
  const PRIMITIVE_VALUE_OF = { __proto__: null,
    '[object Number]': Number.prototype.valueOf, '[object String]': String.prototype.valueOf,
    '[object Boolean]': Boolean.prototype.valueOf, '[object Symbol]': Symbol.prototype.valueOf,
    '[object BigInt]': BigInt.prototype.valueOf,
  };
  const StringC = String;

  const DOM_EXCEPTION_CODES = { __proto__: null,
    IndexSizeError: 1, HierarchyRequestError: 3, WrongDocumentError: 4, InvalidCharacterError: 5,
    NoModificationAllowedError: 7, NotFoundError: 8, NotSupportedError: 9, InUseAttributeError: 10,
    InvalidStateError: 11, SyntaxError: 12, InvalidModificationError: 13, NamespaceError: 14,
    InvalidAccessError: 15, TypeMismatchError: 17, SecurityError: 18, NetworkError: 19, AbortError: 20,
    URLMismatchError: 21, QuotaExceededError: 22, TimeoutError: 23, InvalidNodeTypeError: 24, DataCloneError: 25,
  };
  const DOM_EXCEPTION_CONSTANTS = [
    'INDEX_SIZE_ERR', 'DOMSTRING_SIZE_ERR', 'HIERARCHY_REQUEST_ERR', 'WRONG_DOCUMENT_ERR', 'INVALID_CHARACTER_ERR',
    'NO_DATA_ALLOWED_ERR', 'NO_MODIFICATION_ALLOWED_ERR', 'NOT_FOUND_ERR', 'NOT_SUPPORTED_ERR', 'INUSE_ATTRIBUTE_ERR',
    'INVALID_STATE_ERR', 'SYNTAX_ERR', 'INVALID_MODIFICATION_ERR', 'NAMESPACE_ERR', 'INVALID_ACCESS_ERR',
    'VALIDATION_ERR', 'TYPE_MISMATCH_ERR', 'SECURITY_ERR', 'NETWORK_ERR', 'ABORT_ERR', 'URL_MISMATCH_ERR',
    'QUOTA_EXCEEDED_ERR', 'TIMEOUT_ERR', 'INVALID_NODE_TYPE_ERR', 'DATA_CLONE_ERR',
  ];

  // An interface attribute: accessor pair, named `get x`/`set x`.
  // Interfaces are populated when a page first uses them, after its scripts
  // may have put `get`, `set` or `value` on Object.prototype: the member
  // installation's descriptors have no prototype.
  const accNameDesc = { __proto__: null, value: '' };
  const accDesc = { __proto__: null, get: undefined, set: undefined, enumerable: true, configurable: true };
  function defineAccessor(proto, name, get, set, enumerable, configurable) {
    accNameDesc.value = 'get ' + name;
    try { defineProperty(get, 'name', accNameDesc); } catch (_) {}
    if (set) {
      accNameDesc.value = 'set ' + name;
      try { defineProperty(set, 'name', accNameDesc); } catch (_) {}
    }
    accNameDesc.value = '';
    accDesc.get = get;
    accDesc.set = set;
    accDesc.enumerable = enumerable !== false;
    accDesc.configurable = configurable !== false;
    try {
      defineProperty(proto, name, accDesc);
    } finally {
      accDesc.get = undefined;
      accDesc.set = undefined;
    }
  }

  // DOMException (https://webidl.spec.whatwg.org/#idl-DOMException): a
  // platform object whose prototype chains to Error.prototype, with `name`,
  // `message` and `code` as brand-checked accessors on the prototype (not own
  // data properties) and no class-side inheritance from Error. The instance
  // is a real Error (`Reflect.construct(Error, ...)`), so it carries JSC's
  // stack trace, and takes its prototype from `new.target` (QuotaExceededError
  // and page subclasses), falling back to DOMException.prototype when that
  // is not an object ("internally create a new object implementing the
  // interface", https://webidl.spec.whatwg.org/#internally-create-a-new-object-implementing-the-interface).
  const exceptionSlots = new WM();
  const DOMException = { DOMException: function (message = '', name = 'Error') {
    if (new.target === undefined) {
      throw new TypeError("Failed to construct 'DOMException': Please use the 'new' operator, this DOM object constructor cannot be called as a function.");
    }
    // DOMString conversion is ToString: a Symbol throws (String() would
    // describe it instead).
    const slots = [`${message}`, `${name}`];
    const e = reflectConstruct(ErrorCtor, [], DOMException);
    if (new.target !== DOMException) {
      // Read after the arguments are converted.
      const proto = new.target.prototype;
      if (proto !== null && (typeof proto === 'object' || typeof proto === 'function')) setPrototypeOf(e, proto);
    }
    apply(wmSet, exceptionSlots, [e, slots]);
    return e;
  } }.DOMException;
  const exceptionSlot = (self, member) => {
    const slots = apply(wmGet, exceptionSlots, [self]);
    if (slots === undefined) {
      throw new TypeError(`Failed to read the '${member}' property from 'DOMException': Illegal invocation`);
    }
    return slots;
  };
  const DOMExceptionProto = objectCreate(ErrorCtor.prototype);
  defineProperty(DOMException, 'prototype', { value: DOMExceptionProto, writable: false, enumerable: false, configurable: false });
  defineProperty(DOMExceptionProto, 'constructor', { value: DOMException, writable: true, enumerable: false, configurable: true });
  defineAccessor(DOMExceptionProto, 'name', function name() { return exceptionSlot(this, 'name')[1]; });
  defineAccessor(DOMExceptionProto, 'message', function message() { return exceptionSlot(this, 'message')[0]; });
  defineAccessor(DOMExceptionProto, 'code', function code() { return DOM_EXCEPTION_CODES[exceptionSlot(this, 'code')[1]] || 0; });
  defineProperty(DOMExceptionProto, toStringTag, { value: 'DOMException', configurable: true });
  const domConstDesc = { value: 0, enumerable: true };
  for (let i = 0; i < DOM_EXCEPTION_CONSTANTS.length; i++) {
    const n = DOM_EXCEPTION_CONSTANTS[i];
    domConstDesc.value = i + 1;
    defineProperty(DOMException, n, domConstDesc);
    defineProperty(DOMExceptionProto, n, domConstDesc);
  }
  defineProperty(globalThis, 'DOMException', { value: DOMException, writable: true, configurable: true });

  // QuotaExceededError: the DOMException subclass WebIDL makes of the former
  // "QuotaExceededError" name (https://webidl.spec.whatwg.org/#quotaexceedederror).
  // Native code throwing that name constructs this class (error.rs).
  const quotaLimits = new WM();
  const NumberC = Number;
  const isFinite = NumberC.isFinite;
  const toDouble = (v, member) => {
    const n = NumberC(v);
    if (!isFinite(n)) {
      throw new TypeError(`Failed to construct 'QuotaExceededError': Failed to read the '${member}' property from 'QuotaExceededErrorOptions': The provided double value is non-finite.`);
    }
    return n;
  };
  class QuotaExceededError extends DOMException {
    constructor(message = '', options = {}) {
      super(message, 'QuotaExceededError');
      // Dictionary conversion first (members in lexicographic order), then the
      // constructor's range checks.
      let quota = null, requested = null;
      if (options !== undefined && options !== null) {
        if (typeof options !== 'object' && typeof options !== 'function') {
          throw new TypeError("Failed to construct 'QuotaExceededError': The provided value is not of type 'QuotaExceededErrorOptions'.");
        }
        const q = options.quota;
        if (q !== undefined) quota = toDouble(q, 'quota');
        const r = options.requested;
        if (r !== undefined) requested = toDouble(r, 'requested');
      }
      if (quota !== null && quota < 0) {
        throw new RangeError("Failed to construct 'QuotaExceededError': The quota must not be negative.");
      }
      if (requested !== null && requested < 0) {
        throw new RangeError("Failed to construct 'QuotaExceededError': The requested value must not be negative.");
      }
      if (quota !== null && requested !== null && requested < quota) {
        throw new RangeError("Failed to construct 'QuotaExceededError': The requested value must not be less than the quota.");
      }
      apply(wmSet, quotaLimits, [this, [requested, quota]]);
    }
    get requested() {
      if (!apply(wmHas, quotaLimits, [this])) throw new TypeError('Illegal invocation');
      return apply(wmGet, quotaLimits, [this])[0];
    }
    get quota() {
      if (!apply(wmHas, quotaLimits, [this])) throw new TypeError('Illegal invocation');
      return apply(wmGet, quotaLimits, [this])[1];
    }
  }
  // WebIDL attributes are enumerable accessors.
  for (const member of ['requested', 'quota']) {
    defineProperty(QuotaExceededError.prototype, member, { enumerable: true });
  }
  defineProperty(QuotaExceededError.prototype, toStringTag, { value: 'QuotaExceededError', configurable: true });
  defineProperty(globalThis, 'QuotaExceededError', { value: QuotaExceededError, writable: true, configurable: true });

  // Interfaces are populated when a page first uses them, after its scripts
  // it: naming through a computed key (`({ [name]: function () {} })[name]`)
  // made a structure transition and two inline cache misses per distinct
  // name, hundreds per realm. Own keys stay length, name, prototype. Used
  // while the realm is made only, so an ordinary descriptor (JSC reads one
  // inheriting from an untouched Object.prototype without lookups).
  const nameValue = { __proto__: null, value: '', writable: false, enumerable: false, configurable: true };
  const lengthValue = { __proto__: null, value: 0 };
  const named = (fn, name) => {
    nameValue.value = name;
    defineProperty(fn, 'name', nameValue);
    return fn;
  };

  // A constructor shim over `native(newTarget, ...args)` (class.rs ctor_invoke),
  // named `name`; its own keys come in the order length, name, prototype.
  // Passes 0..3 args directly without allocating a rest-parameter JS Array;
  // >=4 args use a null-prototype array-like with Reflect.apply (immune to
  // Array.prototype / Object.prototype monkey-patching).
  // `derivedConstructor` extends `null` so JSC skips OrdinaryCreateFromConstructor
  // before entering native code (reading `newTarget.prototype` only if and when
  // native construction validates `newTarget`).
  function callNativeCtor(native, newTarget, args) {
    const n = args.length;
    const list = { __proto__: null, length: n + 1 };
    list[0] = newTarget;
    for (let i = 0; i < n; i++) list[i + 1] = args[i];
    return apply(native, undefined, list);
  }
  function derivedConstructor(name, native, length) {
    const C = named(class extends null {
      constructor() {
        const n = arguments.length;
        if (n === 0) return native(new.target);
        if (n === 1) return native(new.target, arguments[0]);
        if (n === 2) return native(new.target, arguments[0], arguments[1]);
        if (n === 3) return native(new.target, arguments[0], arguments[1], arguments[2]);
        return callNativeCtor(native, new.target, arguments);
      }
    }, name);
    if (length !== 0) { lengthValue.value = length; defineProperty(C, 'length', lengthValue); }
    return C;
  }

  function nativeConstructor(name, native, length) {
    const C = named(function () {
      if (new.target === undefined) {
        throw new TypeError(`Failed to construct '${name}': Please use the 'new' operator, this DOM object constructor cannot be called as a function.`);
      }
      const n = arguments.length;
      if (n === 0) return native(new.target);
      if (n === 1) return native(new.target, arguments[0]);
      if (n === 2) return native(new.target, arguments[0], arguments[1]);
      if (n === 3) return native(new.target, arguments[0], arguments[1], arguments[2]);
      return callNativeCtor(native, new.target, arguments);
    }, name);
    if (length !== 0) { lengthValue.value = length; defineProperty(C, 'length', lengthValue); }
    return C;
  }

  // Interface objects are Proxies over their constructors whose property
  // traps first install the class members natively (once), then forward
  // unchanged. Construction, calls and [[GetPrototypeOf]] need no members.
  // Every proxy of a realm shares these traps: a handler is an object over
  // them that only carries its class id, so an interface costs one small
  // object here instead of a closure per trap.
  let populateClass = null;
  const ensureClass = (id) => { if (!populated[id]) populateClass(id, H); };
  // No prototype: a trap the handler does not define (`apply`, `construct`)
  // must not be found on Object.prototype, where a page could have put one.
  const lazyTraps = {
    __proto__: null,
    get(t, k, r) { ensureClass(this.id); return reflectGet(t, k, r); },
    set(t, k, v, r) { ensureClass(this.id); return reflectSet(t, k, v, r); },
    has(t, k) { ensureClass(this.id); return reflectHas(t, k); },
    ownKeys(t) { ensureClass(this.id); return reflectOwnKeys(t); },
    getOwnPropertyDescriptor(t, k) { ensureClass(this.id); return reflectGOPD(t, k); },
    defineProperty(t, k, d) { ensureClass(this.id); return reflectDefine(t, k, d); },
    deleteProperty(t, k) { ensureClass(this.id); return reflectDelete(t, k); },
    // Members must exist before the target stops accepting properties.
    preventExtensions(t) { ensureClass(this.id); return reflectPreventExtensions(t); },
  };
  function lazyProxy(target, id) {
    const handler = objectCreate(lazyTraps);
    handler.id = id;
    return new ProxyC(target, handler);
  }
  // Descriptors reused for every interface (only `value` changes): the
  // installation defines a few properties per interface, hundreds per realm.
  // `exposedValue` is used while the realm is made, so it is an ordinary
  // object (JSC's fast descriptor read).
  const exposedValue = { value: undefined, writable: true, enumerable: false, configurable: true };
  // Population runs after page script. A data descriptor's four fields are
  // its own; `get` and `set` an ordinary one looks up on Object.prototype,
  // where a page may have put them. While it has neither, the ordinary
  // descriptor [0] reads the same as the one without a prototype [1], and
  // JSC reads it without lookups (a define costs about 40% less).
  // `descriptorIndex()` says which applies now.
  const objectProto = O.prototype;
  const objectHasOwn = O.hasOwn;
  const descriptorIndex = () => (objectHasOwn(objectProto, 'get') || objectHasOwn(objectProto, 'set') ? 1 : 0);
  const dataDescriptors = (writable, enumerable, configurable) => [
    { value: undefined, writable, enumerable, configurable },
    { __proto__: null, value: undefined, writable, enumerable, configurable },
  ];
  const hiddenValues = dataDescriptors(true, false, true);
  const fixedValues = dataDescriptors(false, false, false);
  const tagValues = dataDescriptors(false, false, true);
  const memberValues = dataDescriptors(true, true, true);
  const constantValues = dataDescriptors(false, true, false);
  const defineData = (o, k, d, value) => { d.value = value; defineProperty(o, k, d); d.value = undefined; };

  // The realm's interface table (`installInterfaces`), for `materialize`:
  // the names, and per interface [parent or -1, constructor length, flags]
  // (class.rs `SPEC_*`).
  let interfaceNames = null, interfaceData = null, interfaceObjectProto = null, interfaceLists = null, derivedClass = null;
  const SPEC_EXPOSED = 1, SPEC_CALLBACK = 2, SPEC_EAGER = 4, SPEC_STRIDE = 3;
  // [LegacyFactoryFunction]s by interface id: their `prototype` is the
  // interface prototype object, defined when it is made. No prototype: a
  // read of an interface without any, after page script, meets no getter
  // a page put on Array.prototype or Object.prototype.
  const factoryTargets = { __proto__: null };
  // Values module scripts' evaluations threw (their [[EvaluationError]]), as
  // the embedder reported them (realm.rs `note_module_evaluation_error`).
  let moduleEvaluationErrors;

  const H = {
    freeze: O.freeze,
    hasOwn: objectHasOwn,
    classProtos,
    classTargets,
    populated,
    hooks,
    DOMException,
    // Returns GetFunctionRealm(target)'s Object.prototype without re-reading target.prototype,
    // handling BoundFunction exotic objects (whose wrapper object lives in the binding realm).
    newTargetRealmProto(target) {
      const probe = new ProxyC(target, {
        get(t, k, r) {
          return k === 'prototype' ? undefined : reflectGet(t, k, r);
        },
      });
      return getPrototypeOf(reflectConstruct(O, [], probe));
    },
    // Every interface of a new realm in one call (realm.rs install_classes):
    // `names` are the interface names separated by newlines, `data` an
    // Int32Array of [parent index or -1, constructor length, flags] per
    // interface (SPEC_EXPOSED: a property of the global; SPEC_CALLBACK: a
    // callback interface). Returns [protos, targets, ctors], indexed like
    // the names; `protos[i]` stays empty until `materialize(i)`. A callback
    // interface (NodeFilter) is not a constructor and has no `prototype`
    // property, so `instanceof` on it throws
    // (https://webidl.spec.whatwg.org/#legacy-callback-interface-object).
    initLazyInterfaces(objectProto, populate) {
      populateClass = populate;
      interfaceNames = { __proto__: null };
      interfaceData = { __proto__: null };
      interfaceObjectProto = objectProto;
      const protos = { __proto__: null }, targets = { __proto__: null }, ctors = { __proto__: null };
      interfaceLists = [protos, targets, ctors];
      derivedClass = { __proto__: null };
      return interfaceLists;
    },
    ensureInterface(id, name, parent, length, flags, native, isImmutable) {
      if (interfaceLists[2][id] !== undefined) return interfaceLists[2][id];
      const k = id * SPEC_STRIDE;
      interfaceNames[id] = name;
      interfaceData[k] = parent;
      interfaceData[k + 1] = length;
      interfaceData[k + 2] = flags;
      const callback = (flags & SPEC_CALLBACK) !== 0, eager = (flags & SPEC_EAGER) !== 0;
      const useDerived = !!native && !isImmutable;
      const C = native
        ? (useDerived ? derivedConstructor(name, native, length) : nativeConstructor(name, native, length))
        : callback
          ? named(() => { throw new TypeError('Illegal constructor'); }, name)
          : named(function () { throw new TypeError('Illegal constructor'); }, name);
      derivedClass[id] = useDerived;
      if (!native && length !== 0) { lengthValue.value = length; defineProperty(C, 'length', lengthValue); }
      if (parent >= 0) setPrototypeOf(C, interfaceLists[2][parent]);
      classTargets[id] = C;
      const P = eager ? C : lazyProxy(C, id);
      apply(wmSet, nativeInterfaceStrings, [P, id]);
      interfaceLists[1][id] = C;
      interfaceLists[2][id] = P;
      interfaceLists[0][id] = undefined;
      populated[id] = false;
      return P;
    },
    defineExposed(global, name, value) {
      defineData(global, name, hiddenValues[descriptorIndex()], value);
    },
    installInterfaces(names, data, natives, objectProto, global, populate, immutableIds) {
      populateClass = populate;
      interfaceNames = names.split('\n');
      interfaceData = data;
      interfaceObjectProto = objectProto;
      const protos = [], targets = [], ctors = [];
      interfaceLists = [protos, targets, ctors];
      derivedClass = [];
      const isImmutable = [];
      if (immutableIds) {
        for (let j = 0; j < immutableIds.length; j++) isImmutable[immutableIds[j]] = true;
      }
      for (let i = 0; i < interfaceNames.length; i++) {
        const name = interfaceNames[i], k = i * SPEC_STRIDE;
        const parent = data[k], length = data[k + 1], flags = data[k + 2];
        const exposed = (flags & SPEC_EXPOSED) !== 0, callback = (flags & SPEC_CALLBACK) !== 0, eager = (flags & SPEC_EAGER) !== 0;
        const native = natives[i];
        const useDerived = !!native && !isImmutable[i];
        const C = native
          ? (useDerived ? derivedConstructor(name, native, length) : nativeConstructor(name, native, length))
          : callback
            // Not a constructor, no `prototype` (as a method would be).
            ? named(() => { throw new TypeError('Illegal constructor'); }, name)
            : named(function () { throw new TypeError('Illegal constructor'); }, name);
        derivedClass[i] = useDerived;
        if (!native && length !== 0) defineProperty(C, 'length', { value: length });
        if (parent >= 0) setPrototypeOf(C, ctors[parent]);
        classTargets[i] = C;
        const P = eager ? C : lazyProxy(C, i);
        apply(wmSet, nativeInterfaceStrings, [P, i]);
        if (exposed) {
          exposedValue.value = P;
          defineProperty(global, name, exposedValue);
        }
        targets[i] = C;
        ctors[i] = P;
        // Own slots now, while no page script ran: what is stored later (by
        // `materialize`, or natively) must not reach a setter, nor a read a
        // getter, that a page put on Array.prototype.
        protos[i] = undefined;
        classProtos[i] = undefined;
        populated[i] = false;
      }
      exposedValue.value = undefined;
      return interfaceLists;
    },
    // The interface prototype object of `id`, made when the interface is
    // first populated (realm.rs populate_class, root first, so the parent's
    // exists): before that nothing can reach it, as every way there (an
    // instance, the interface object's traps) populates first. A realm
    // makes the few its page uses instead of all of them.
    // Every step but the creation runs again when called again: a first use
    // that failed part way (a stack overflow, a termination) is completed by
    // the next one instead of leaving a prototype without its constructor or
    // tag. Redefining a property with its own value is allowed, even for the
    // non-configurable `prototype`. The native side calls this until it
    // returned once (realm.rs `materialize`).
    materialize(id) {
      // Runs while page script may have changed Array.prototype: indexed
      // reads of own elements only (no destructuring, no iteration).
      const name = interfaceNames[id], parent = interfaceData[id * SPEC_STRIDE];
      const callback = (interfaceData[id * SPEC_STRIDE + 2] & SPEC_CALLBACK) !== 0;
      let proto = classProtos[id];
      if (proto === undefined) {
        const C = interfaceLists[1][id];
        const parentProto = parent < 0 ? interfaceObjectProto : classProtos[parent];
        if (!callback && derivedClass[id]) {
          proto = C.prototype;
          setPrototypeOf(proto, parentProto);
        } else {
          proto = objectCreate(parentProto);
        }
        classProtos[id] = proto;
      }
      interfaceLists[0][id] = proto;
      const k = descriptorIndex();
      if (!callback) {
        if (!derivedClass[id]) {
          defineData(interfaceLists[1][id], 'prototype', fixedValues[k], proto);
        }
        const factories = factoryTargets[id];
        if (factories) for (let i = 0; i < factories.length; i++) defineData(factories[i], 'prototype', fixedValues[k], proto);
      }
      defineData(proto, toStringTag, tagValues[k], name);
      defineData(proto, 'constructor', hiddenValues[k], interfaceLists[2][id]);
      return proto;
    },
    // A [LegacyFactoryFunction] of interface `id` (`new Image(w, h)`): a
    // constructor whose `prototype` is the interface prototype object, own
    // keys in the order length, name, prototype, with the same lazy member
    // installation as the interface object
    // (https://webidl.spec.whatwg.org/#legacy-factory-functions).
    legacyFactory(global, name, native, length, id, populate) {
      const F = nativeConstructor(name, native, length);
      const proto = classProtos[id];
      if (proto !== undefined) defineProperty(F, 'prototype', { value: proto, writable: false, enumerable: false, configurable: false });
      else (factoryTargets[id] ??= []).push(F);
      populateClass = populate;
      const P = lazyProxy(F, id);
      defineProperty(global, name, { value: P, writable: true, enumerable: false, configurable: true });
      return P;
    },
    legacyFactories(global, populate, ...list) {
      populateClass = populate;
      const d = { value: undefined, writable: true, enumerable: false, configurable: true };
      for (let i = 0; i < list.length; i += 4) {
        const name = list[i], native = list[i + 1], length = list[i + 2], id = list[i + 3];
        const F = nativeConstructor(name, native, length);
        const proto = classProtos[id];
        if (proto !== undefined) defineProperty(F, 'prototype', { value: proto, writable: false, enumerable: false, configurable: false });
        else (factoryTargets[id] ??= []).push(F);
        d.value = lazyProxy(F, id);
        defineProperty(global, name, d);
      }
    },
    accessor: defineAccessor,
    // `accessor` for lists: one call defines every pair (a window's ~100 `on*` handlers at realm creation).
    accessors(proto, names, gets, sets, configs, enums) {
      for (let i = 0; i < names.length; i++) {
        defineAccessor(proto, names[i], gets[i], sets[i], enums ? enums[i] : true, configs ? configs[i] : true);
      }
    },
    // The global class's members, on the global since its creation, onto
    // its interface prototype object when a script first reaches it: the
    // same functions and attributes (realm.rs `copy_global_members`).
    copyMembers(from, to, names) {
      for (let i = 0; i < names.length; i++) {
        const d = getOwnPropertyDescriptor(from, names[i]);
        if (d !== undefined) defineProperty(to, names[i], d);
      }
    },
    fnMeta(fn, name, sourceText) {
      defineProperty(fn, 'name', { value: name, writable: false, enumerable: false, configurable: true });
      apply(wmSet, nativeInterfaceStrings, [fn, sourceText]);
    },
    // Methods or statics of a population step, `list` as name, function,
    // name, function, ... (realm.rs `MemberBatch`). Defined, not assigned:
    // a page may have put an accessor of the same name on Object.prototype
    // (or a parent interface object) before the interface's first use,
    // which an assignment would call instead of creating the member.
    members(target, ...list) {
      const d = memberValues[descriptorIndex()];
      for (let i = 0; i < list.length; i += 2) {
        d.value = list[i + 1];
        defineProperty(target, list[i], d);
      }
      d.value = undefined;
    },
    // WebIDL sequence<T> conversion (https://webidl.spec.whatwg.org/#es-sequence):
    // the iterator protocol of `v` itself (arrays included: an overridden
    // @@iterator or %ArrayIteratorPrototype%.next is honoured, holes read
    // through the prototype), as a fresh array of the yielded values.
    sequence(v, what, convert) {
      if (v === null || (typeof v !== 'object' && typeof v !== 'function')) {
        throw new TypeError(`${what}: The provided value cannot be converted to a sequence.`);
      }
      const method = v[symbolIterator];
      if (typeof method !== 'function') {
        throw new TypeError(`${what}: The object must have a callable @@iterator property.`);
      }
      const out = convert === undefined ? [] : undefined;
      const iterator = apply(method, v, []);
      if (iterator === null || (typeof iterator !== 'object' && typeof iterator !== 'function')) throw new TypeError(`${what}: Iterator result is not an object.`);
      const next = iterator.next;
      for (let n = 0; ; n++) {
        const r = apply(next, iterator, []);
        if (r === null || (typeof r !== 'object' && typeof r !== 'function')) throw new TypeError(`${what}: Iterator result is not an object.`);
        if (r.done) return out;
        const item = r.value;
        if (convert !== undefined) {
          // WebIDL 3.2.21.1 propagates member conversion errors directly.
          convert(item);
        } else {
          // CreateDataProperty avoids accessors on Array.prototype's indices.
          reflectDefine(out, n, { value: item, writable: true, enumerable: true, configurable: true });
        }
      }
    },
    // Population steps (see `descriptorIndex` and defineAccessor):
    // descriptors whose fields are read as their own, no iteration, the
    // Array.prototype methods of the realm's creation.
    // An interface's constants, `list` as name, value, ...: each on the
    // interface object, then on its prototype (realm.rs `MemberBatch`).
    constants(target, proto, ...list) {
      const d = constantValues[descriptorIndex()];
      for (let i = 0; i < list.length; i += 2) {
        d.value = list[i + 1];
        defineProperty(target, list[i], d);
        defineProperty(proto, list[i], d);
      }
      d.value = undefined;
    },
    iterable(proto) {
      defineProperty(proto, symbolIterator, { __proto__: null, value: arrayIterables[2], writable: true, configurable: true });
      for (let i = 0; i < arrayIterableNames.length; i++) {
        defineProperty(proto, arrayIterableNames[i], { __proto__: null, value: arrayIterables[i], writable: true, enumerable: true, configurable: true });
      }
    },
    // An indexed getter without an `iterable<V>` declaration: @@iterator only.
    iterator(proto) {
      defineProperty(proto, symbolIterator, { __proto__: null, value: arrayIterables[2], writable: true, configurable: true });
    },

    setLength(fn, length) {
      try { defineProperty(fn, 'length', { __proto__: null, value: length }); } catch (_) {}
    },
    setName(fn, name) {
      try { defineProperty(fn, 'name', { __proto__: null, value: name }); } catch (_) {}
    },
    // The own `name` data property of a function ('' for an accessor or a non-string): Long Animation
    // Frames' sourceFunctionName, read without running page script (the caller excludes Proxies).
    functionName(fn) {
      try {
        const d = reflectGOPD(fn, 'name');
        return d && typeof d.value === 'string' ? d.value : '';
      } catch (_) { return ''; }
    },
    // The interface name of a host object ('XMLHttpRequest'): the `constructor.name` or
    // @@toStringTag of the first prototype that has an own data property of either, read without
    // running page script (the caller excludes Proxies).
    interfaceName(o) {
      try {
        for (let p = getPrototypeOf(o), i = 0; p !== null && i < 8; p = getPrototypeOf(p), i++) {
          const c = reflectGOPD(p, 'constructor');
          if (c && typeof c.value === 'function') {
            const n = reflectGOPD(c.value, 'name');
            if (n && typeof n.value === 'string' && n.value !== '') return n.value;
          }
          const t = reflectGOPD(p, toStringTag);
          if (t && typeof t.value === 'string' && t.value !== '') return t.value;
        }
      } catch (_) {}
      return '';
    },
    then(value, onFulfilled, onRejected) {
      apply(promiseThen, value === undefined ? microtaskSeed : promiseResolve(value), [onFulfilled, onRejected]);
    },
    callWith(fn, thisArg, ...args) {
      return apply(fn, thisArg, args);
    },
    // Emulates a host global class on the default JSC global, whose
    // [[Prototype]] is immutable: copy the interface members of the chain
    // (root first) onto the global and make `instanceof` accept it.
    // `ownLast`: the global class's own members are on the global already
    // (realm.rs `install_classes`); its prototype is still empty. The
    // brand goes on the constructor functions (`targets`), not through the
    // interface objects, whose traps would populate the prototypes.
    installGlobal(global, protos, ctors, targets, name, ownLast) {
      const inheritsProto = getPrototypeOf(global) === protos[protos.length - 1];
      if (!inheritsProto) {
        for (let i = 0; i < protos.length - (ownLast ? 1 : 0); i++) {
          const proto = protos[i];
          for (const key of apply(arrayConcat, getOwnPropertyNames(proto), [getOwnPropertySymbols(proto)])) {
            if (key === 'constructor' || key === toStringTag) continue;
            defineProperty(global, key, getOwnPropertyDescriptor(proto, key));
          }
        }
      }
      // Only the global's own interfaces accept it. Interface objects inherit from their parent
      // interface's (Element -> Node -> EventTarget), so the brand on EventTarget is also what
      // `window instanceof Element` finds: it must not answer true there (react-aria tests a
      // Window focus event's target with `instanceof Element` before calling `matches`).
      // `instanceof` calls it with the constructor script sees (`ctors`), whose target is the
      // function the brand is defined on (`targets`).
      const brands = [];
      for (let i = 0; i < targets.length; i++) apply(arrayPush, brands, [targets[i], ctors[i]]);
      const branded = (C) => {
        for (let i = 0; i < brands.length; i++) if (brands[i] === C) return true;
        return false;
      };
      // A global that inherits from its interface prototype object (the window, with JSC patch
      // 0041) finds `constructor` and the tag there, and `instanceof` works through its prototype
      // chain without installing `Symbol.hasInstance` on platform interfaces (WebIDL forbids it).
      // Otherwise it is no instance of it, so install the brand and copy `constructor` / tag.
      if (!inheritsProto) {
        for (let i = 0; i < targets.length; i++) {
          const C = targets[i];
          defineProperty(C, Symbol.hasInstance, {
            value: { [Symbol.hasInstance](v) { return (v === global && branded(this)) || apply(hasInstance, this, [v]); } }[Symbol.hasInstance],
            configurable: true,
          });
        }
        defineProperty(global, 'constructor', { value: ctors[ctors.length - 1], writable: true, enumerable: false, configurable: true });
        defineProperty(global, toStringTag, { value: name, writable: false, enumerable: false, configurable: true });
      }
      installNamedPropertiesObject(global, protos, name);
    },
    isCrossOriginWindow() { return false; },
    isPopupWindowProxy() { return false; },
    // The SyntaxError `JSON.parse(text)` throws for a JSON module's text, located at the module
    // (`sourceURL`: where HTML "report an exception" takes the filename from), or undefined.
    jsonModuleError(text, url) {
      try {
        jsonParse(text);
      } catch (e) {
        if (e !== null && typeof e === 'object') {
          try { defineProperty(e, 'sourceURL', { value: url, configurable: true, writable: true }); } catch (_) {}
        }
        return e;
      }
      return undefined;
    },
    noteModuleEvaluationError(value) {
      if (value === null || (typeof value !== 'object' && typeof value !== 'function')) return;
      if (!moduleEvaluationErrors) moduleEvaluationErrors = new WM();
      apply(wmSet, moduleEvaluationErrors, [value, true]);
    },
    isModuleEvaluationError(value) {
      return !!moduleEvaluationErrors && apply(wmHas, moduleEvaluationErrors, [value]);
    },
    accessiblePopupWindow() { return null; },
    // The current stack (JSC format), for console stack traces.
    stack() {
      return new ErrorCtor().stack;
    },
    // Sets console's WebIDL namespace prototype and @@toStringTag in one call.
    initConsole(consoleObj) {
      const proto = objectCreate(objectProto);
      setPrototypeOf(consoleObj, proto);
      defineProperty(consoleObj, toStringTag, { value: 'console', configurable: true });
    },
    _coldIntrinsics() {
      return {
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
      };
    },
  };

  // The named properties object of a `[Global]` interface with named
  // properties (https://webidl.spec.whatwg.org/#named-properties-object):
  // in the prototype chain between the interface prototype object
  // (Window.prototype) and its parent's (EventTarget.prototype). JSC's named
  // lookup object (the global's immutable [[Prototype]], `real`) cannot be
  // re-chained, so the chain gets an exotic object emulating the spec's
  // internal methods over it: named properties are read through `real`,
  // subject to the named property visibility algorithm; [[DefineOwnProperty]],
  // [[Delete]] and [[PreventExtensions]] fail (so a [[Set]] with the object
  // itself as receiver fails too, unless it reaches a setter further up);
  // own keys are only @@toStringTag.
  function installNamedPropertiesObject(global, protos, name) {
    if (protos.length < 2) return;
    const real = getPrototypeOf(global);
    const tag = real !== null && real !== undefined ? getOwnPropertyDescriptor(real, toStringTag) : undefined;
    if (!tag || tag.value !== name + 'Properties') return;
    const parent = protos[protos.length - 2];
    const interfaceProto = protos[protos.length - 1];
    const target = objectCreate(parent);
    defineProperty(target, toStringTag, { value: tag.value, writable: false, enumerable: false, configurable: true });
    const isArrayIndex = (k) => { const n = k >>> 0; return n !== 0xFFFFFFFF && StringC(n) === k; };
    // Named property visibility (https://webidl.spec.whatwg.org/#dfn-named-property-visibility):
    // a supported name is hidden by an own property of the global (which
    // also carries the interface members; its indices are the WindowProxy's
    // child frames, not properties of the Window) and by a property of any
    // other object on its prototype chain.
    const named = (k) => {
      if (typeof k !== 'string') return undefined;
      if (!isArrayIndex(k) && reflectGOPD(global, k) !== undefined) return undefined;
      if (reflectGOPD(interfaceProto, k) !== undefined || reflectHas(parent, k)) return undefined;
      const d = reflectGOPD(real, k);
      return d === undefined ? undefined : { value: d.value, writable: true, enumerable: false, configurable: true };
    };
    const wp = new ProxyC(target, {
      getPrototypeOf: () => parent,
      setPrototypeOf: (t, p) => p === parent,
      isExtensible: () => true,
      preventExtensions: () => false,
      getOwnPropertyDescriptor: (t, k) => named(k) ?? reflectGOPD(t, k),
      defineProperty: () => false,
      has: (t, k) => named(k) !== undefined || reflectHas(t, k),
      get(t, k, r) { const d = named(k); return d === undefined ? reflectGet(t, k, r) : d.value; },
      // [[Set]] is ordinary. Starting at the target (which has no named
      // properties) gives the same result: a visible name is on no object
      // further up, so the lookup ends in a data property on the receiver,
      // which fails when that is this object ([[DefineOwnProperty]]); a
      // setter further up (`__proto__`, whose [[SetPrototypeOf]] then
      // fails) runs with the receiver as `this`.
      set: (t, k, v, r) => reflectSet(t, k, v, r),
      deleteProperty: () => false,
      ownKeys: (t) => reflectOwnKeys(t),
    });
    setPrototypeOf(interfaceProto, wp);
  }

  H._intrinsics = [
    DOMException,
    Function.prototype,
    objectProto,
    TypeError,
    RangeError,
    SyntaxError,
    ReferenceError,
    H.then,
  ];

  return H;
})()
