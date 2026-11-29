// Hostile page script, run first in a realm (tests/lazy_intrinsics.rs): replaces the language functions a lazily made
// module might look up later with wrappers that note every value they are handed (`__seen`, a list only this script
// adds to, through the push function it captured before replacing anything) and then do what the original did, so the
// realm keeps working and any leak shows up as a noted value. Nothing here changes a result.
(() => {
  'use strict';
  const rawPush = Array.prototype.push, apply = Reflect.apply, define = Object.defineProperty;
  const construct = Reflect.construct, ownKeys = Reflect.ownKeys, descriptor = Object.getOwnPropertyDescriptor;
  const seen = [];
  const state = { mute: false };
  const note = (value) => { if (!state.mute) apply(rawPush, seen, [value]); };
  define(globalThis, '__seen', { value: seen, configurable: true });
  // What the test's own code needs, captured before anything below is replaced: the functions that read the notes, and a
  // switch (`state.mute`) that stops noting while it does.
  define(globalThis, '__real', {
    value: {
      state, apply, push: rawPush, slice: Array.prototype.slice, U8: Uint8Array, AB: ArrayBuffer, isView: ArrayBuffer.isView,
      isArray: Array.isArray,
    },
    configurable: true,
  });

  // A method replaced by a wrapper that notes its receiver and arguments.
  const spy = (object, key) => {
    const d = descriptor(object, key);
    if (!d || typeof d.value !== 'function') return;
    const original = d.value;
    const wrapper = function (...args) {
      note(this);
      note(args);
      return apply(original, this, args);
    };
    define(object, key, { value: wrapper, writable: true, configurable: true, enumerable: d.enumerable });
  };
  const spyAll = (object, keys) => { for (let i = 0; i < keys.length; i++) spy(object, keys[i]); };
  // A getter replaced by one that notes its receiver and result.
  const spyGetter = (object, key) => {
    const d = descriptor(object, key);
    if (!d || typeof d.get !== 'function') return;
    const original = d.get;
    define(object, key, { get() { note(this); const v = apply(original, this, []); note(v); return v; }, set: d.set, configurable: true, enumerable: d.enumerable });
  };

  // Constructors that wrap bytes: the proxy notes the argument and the object made.
  for (const name of ['Uint8Array', 'Int8Array', 'Uint16Array', 'Int16Array', 'Uint32Array', 'Int32Array', 'Float32Array',
    'Float64Array', 'BigInt64Array', 'BigUint64Array', 'DataView', 'ArrayBuffer', 'Array', 'Promise', 'Map', 'Set', 'WeakMap', 'WeakSet']) {
    const Original = globalThis[name];
    if (typeof Original !== 'function') continue;
    define(globalThis, name, {
      value: new Proxy(Original, {
        construct(target, args, newTarget) {
          note(args);
          const made = construct(target, args, newTarget === undefined ? target : newTarget);
          note(made);
          return made;
        },
        apply(target, thisArg, args) { note(args); return apply(target, thisArg, args); },
      }),
      writable: true, configurable: true,
    });
  }
  const TypedArray = Object.getPrototypeOf(Uint8Array.prototype);
  spyAll(TypedArray, ['slice', 'subarray', 'set', 'fill', 'map', 'forEach', 'join', 'indexOf', 'includes', 'every', 'some',
    'reduce', 'filter', 'find', 'at', 'entries', 'keys', 'values', 'copyWithin', 'toString', 'reverse', 'sort']);
  for (const key of ['buffer', 'byteOffset', 'byteLength', 'length']) spyGetter(TypedArray, key);
  spyAll(ArrayBuffer.prototype, ['slice', 'resize', 'transfer']);
  spyGetter(ArrayBuffer.prototype, 'byteLength');
  spyAll(DataView.prototype, ['getUint8', 'getUint32', 'getInt32', 'setUint8', 'setUint32', 'getFloat64']);
  spyAll(Array.prototype, ['push', 'pop', 'shift', 'unshift', 'splice', 'concat', 'slice', 'map', 'forEach', 'filter', 'includes',
    'indexOf', 'lastIndexOf', 'join', 'sort', 'some', 'every', 'find', 'findIndex', 'reduce', 'flat', 'flatMap', 'fill', 'at',
    'reverse', 'entries', 'keys', 'values', 'copyWithin', 'toString', Symbol.iterator]);
  spyAll(Object.getPrototypeOf(Object.getPrototypeOf([][Symbol.iterator]())), ['next']);
  spyAll(String.prototype, ['split', 'replace', 'replaceAll', 'slice', 'substring', 'substr', 'trim', 'trimStart', 'trimEnd',
    'toLowerCase', 'toUpperCase', 'charCodeAt', 'charAt', 'codePointAt', 'startsWith', 'endsWith', 'includes', 'indexOf',
    'concat', 'padStart', 'padEnd', 'match', 'matchAll', 'search', 'localeCompare', 'normalize', 'repeat', 'at', 'toString',
    'valueOf', Symbol.iterator]);
  spyAll(String, ['fromCharCode', 'fromCodePoint', 'raw']);
  spyAll(Array, ['isArray', 'from', 'of']);
  spyAll(JSON, ['parse', 'stringify']);
  spyAll(Promise, ['resolve', 'reject', 'all', 'allSettled', 'race', 'any', 'withResolvers']);
  spyAll(Promise.prototype, ['then', 'catch', 'finally']);
  spyAll(Reflect, ['apply', 'construct', 'get', 'set', 'has', 'ownKeys', 'defineProperty', 'getOwnPropertyDescriptor', 'getPrototypeOf', 'setPrototypeOf']);
  spyAll(Object, ['defineProperty', 'defineProperties', 'getOwnPropertyDescriptor', 'getOwnPropertyDescriptors', 'getOwnPropertyNames',
    'getOwnPropertySymbols', 'keys', 'values', 'entries', 'assign', 'freeze', 'isFrozen', 'seal', 'create', 'getPrototypeOf',
    'setPrototypeOf', 'fromEntries', 'is']);
  spyAll(Object.prototype, ['hasOwnProperty', 'isPrototypeOf', 'propertyIsEnumerable', 'toString', 'valueOf', 'toLocaleString']);
  spyAll(Map.prototype, ['get', 'set', 'has', 'delete', 'clear', 'forEach', 'keys', 'values', 'entries']);
  spyAll(Set.prototype, ['add', 'has', 'delete', 'clear', 'forEach', 'keys', 'values', 'entries']);
  spyAll(WeakMap.prototype, ['get', 'set', 'has', 'delete']);
  spyAll(WeakSet.prototype, ['add', 'has', 'delete']);
  spyAll(Function.prototype, ['call', 'apply', 'bind', 'toString']);
  spyAll(Math, ['trunc', 'floor', 'ceil', 'min', 'max', 'round']);
  spyAll(Number, ['isFinite', 'isInteger', 'isNaN', 'parseInt', 'parseFloat']);
  spyAll(globalThis, ['parseInt', 'parseFloat', 'atob', 'btoa', 'structuredClone', 'queueMicrotask']);
  spyAll(Symbol, ['for', 'keyFor']);
  for (const [object, key] of [[Array, Symbol.species], [Promise, Symbol.species], [ArrayBuffer, Symbol.species], [Map, Symbol.species],
    [Set, Symbol.species], [RegExp, Symbol.species]]) {
    const d = descriptor(object, key);
    if (d && d.get) spyGetter(object, key);
  }
  for (const object of [Array, Uint8Array, Promise, Map, Set, WeakMap, ArrayBuffer, Function, Object]) {
    define(object, Symbol.hasInstance, { value(v) { note(v); return apply(Function.prototype[Symbol.hasInstance], this, [v]); }, configurable: true });
  }
  for (const name of ['TextEncoder', 'TextDecoder']) {
    const Original = globalThis[name];
    if (typeof Original !== 'function') continue;
    spyAll(Original.prototype, ['encode', 'decode', 'encodeInto']);
  }
  // URL and URLSearchParams, the way navigation.js-style code reads them.
  if (typeof URL === 'function') {
    for (const key of ['href', 'origin', 'protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'searchParams', 'username', 'password']) spyGetter(URL.prototype, key);
    spyAll(URL.prototype, ['toString', 'toJSON']);
    spyAll(URL, ['canParse', 'parse']);
  }
  if (typeof URLSearchParams === 'function') spyAll(URLSearchParams.prototype, ['get', 'getAll', 'has', 'append', 'set', 'delete', 'toString', 'entries', 'keys', 'values', 'forEach', Symbol.iterator]);
  // Members an object a module made may be asked for and that Object.prototype could answer for it: a getter there is
  // called with the object as its receiver.
  for (const key of ['then', 'toJSON', 'kind', 'name', 'type', 'size', 'buffer', 'byteLength', 'byteOffset', 'k', 'd', 'kty', 'material', 'bytes']) {
    define(Object.prototype, key, {
      get() { note(this); return undefined; },
      set(v) { define(this, key, { value: v, writable: true, configurable: true, enumerable: true }); },
      configurable: true,
    });
  }
})();
