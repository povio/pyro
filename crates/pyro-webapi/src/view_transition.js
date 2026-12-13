// CSS View Transitions 1 and 2 (`document.startViewTransition`, element-scoped
// `Element.startViewTransition`): per-scope lifecycle and native capture.
(function (native) {
  'use strict';
  const {captureValid, syncGeometry, transitionAnimations, callbackGone, scopeState, activeState, sizeChanged, suppressRendering, animationEvent} = native;
  const global = globalThis;
  const rafFn = global.requestAnimationFrame, setTimeoutFn = global.setTimeout;
  const clearTimeoutFn = global.clearTimeout;
  const raf = (fn) => rafFn.call(global, fn);
  const setTimeout_ = (fn, ms) => setTimeoutFn.call(global, fn, ms);
  const PromiseCtor = Promise;
  const promiseThen = Promise.prototype.then;
  const isFunction = (v) => typeof v === 'function';
  const states = new WeakMap();
  // The running transition of each scope (a document or an element).
  const active = new WeakMap();
  const live = new Set();
  const pending = new Map();
  let pumpQueued = false;
  let pendingSkips = 0;

  function deferred() {
    let resolve, reject;
    const promise = new PromiseCtor((res, rej) => { resolve = res; reject = rej; });
    return { promise, resolve, reject };
  }
  const handled = (promise) => { promiseThen.call(promise, undefined, () => {}); };
  const later = (fn) => {
    const run = () => {
      if (pendingSkips > 0) {
        setTimeout_(run, 0);
        return;
      }
      fn();
    };
    // The scope's frame: a realm without frames (a destroyed window's) still
    // settles its transitions.
    try { raf(run); } catch (_) { setTimeout_(run, 0); }
  };
  const abortError = (message) => new DOMException(message, 'AbortError');
  // The scope of an element-scoped transition is marked from its start until the transition is
  // done (`scopeState`: the UA sheet names it `root` and scopes its names), and keeps its size
  // until its update callback is done (css-view-transitions-2, as in Chrome).
  function unmark(st) {
    unmarkActive(st);
    if (!st.marked) return;
    st.marked = false;
    scopeState(st.scope, 0);
  }
  // The root of an active transition matches `:active-view-transition`, and
  // `:active-view-transition-type()` for the transition's types (css-view-transitions-2), from the
  // start of the transition (before the old state is captured) until it is done. (Native drops the
  // reserved types: `none`, and `-ua-` prefixed ones, ASCII case-insensitively.)
  function markActive(st) {
    const types = [];
    setForEach.call(typeSets.get(st.types), (type) => { types[types.length] = type; });
    st.activeMarked = true;
    activeState(st.root, types);
  }
  function unmarkActive(st) {
    if (!st.activeMarked) return;
    st.activeMarked = false;
    activeState(st.root, null);
  }

  // A document's transition suppresses its rendering while its update callback runs.
  function suppress(st, on) {
    if (st.suppressing === on || st.scope === st.root) return;
    st.suppressing = on;
    suppressRendering(st.root, on);
  }
  // The animation events of the transition's pseudo-element animations ([type, name, seconds, pseudo]),
  // sent at its root.
  function sendEvents(st, list) {
    for (const [type, name, elapsed, pseudo] of list) animationEvent(st.root, type, name, elapsed, pseudo);
  }
  function releaseRuns(st) {
    const runs = st.runs;
    st.runs = null;
    sendEvents(st, runs.release());
  }
  function finish(st) {
    if (st.phase !== 'animating' || !st.animationDone) return;
    if (st.waiting) return;
    if (st.runs) releaseRuns(st);
    if (st.admitted) { captureValid(st.root, false, true, st.scope); st.admitted = false; }
    unmark(st);
    st.phase = 'done';
    if (active.get(st.scope) === st.self) active.delete(st.scope);
    live.delete(st);
    st.finished.resolve();
  }
  function capture(st) {
    if (st.scope === st.root && st.scope.ownerDocument && st.scope === st.scope.ownerDocument.documentElement) {
      skip(st, new DOMException('Transition scope became the document element', 'InvalidStateError'));
      return false;
    }
    if (captureValid(st.root, st.phase === 'pending-capture', false, st.scope)) return true;
    skip(st, new DOMException('Cannot capture view transition state', 'InvalidStateError'));
    return false;
  }

  // Web IDL accessor and operation functions: `get <name>` getters, and
  // Promise-typed attributes that reject rather than throw on a bad `this`.
  const getter = (name, read) => Object.getOwnPropertyDescriptor({ get [name]() { return read(this); } }, name).get;
  const accessor = (get) => ({ get, enumerable: true, configurable: true });
  const method = (value) => ({ value, writable: true, enumerable: true, configurable: true });
  const requireArgument = (count, interfaceName, name) => {
    if (!count) throw new TypeError(`Failed to execute '${name}' on '${interfaceName}': 1 argument required, but only 0 present.`);
  };

  // `ViewTransitionTypeSet` (setlike<DOMString>): an interface object whose
  // instances keep their members in a backing Set.
  const typeSets = new WeakMap();
  // The transition state of each type set: a change of the set while the transition is active
  // updates what `:active-view-transition-type()` matches.
  const typeSetOwners = new WeakMap();
  const typesChanged = (set) => {
    const st = typeSetOwners.get(set);
    if (st !== undefined && st.activeMarked) markActive(st);
  };
  const SetCtor = Set;
  const setProto = Set.prototype;
  const setAdd = setProto.add, setDelete = setProto.delete, setHas = setProto.has, setClear = setProto.clear;
  const setValues = setProto.values, setEntries = setProto.entries, setForEach = setProto.forEach;
  const setSize = Object.getOwnPropertyDescriptor(setProto, 'size').get;
  const ViewTransitionTypeSet = function ViewTransitionTypeSet() {
    throw new TypeError('Illegal constructor');
  };
  const members = (self, name) => {
    const set = typeSets.get(self);
    if (set === undefined) throw new TypeError(`Illegal invocation: ViewTransitionTypeSet.${name}`);
    return set;
  };
  const typeSetMethods = {
    entries() { return setEntries.call(members(this, 'entries')); },
    keys() { return setValues.call(members(this, 'keys')); },
    values() { return setValues.call(members(this, 'values')); },
    forEach(callback) {
      const set = members(this, 'forEach');
      requireArgument(arguments.length, 'ViewTransitionTypeSet', 'forEach');
      if (!isFunction(callback)) throw new TypeError("Failed to execute 'forEach' on 'ViewTransitionTypeSet': The callback provided as parameter 1 is not a function.");
      const thisArg = arguments[1], self = this;
      setForEach.call(set, (value) => { callback.call(thisArg, value, value, self); });
    },
    has(value) {
      const set = members(this, 'has');
      requireArgument(arguments.length, 'ViewTransitionTypeSet', 'has');
      return setHas.call(set, String(value));
    },
    add(value) {
      const set = members(this, 'add');
      requireArgument(arguments.length, 'ViewTransitionTypeSet', 'add');
      setAdd.call(set, String(value));
      typesChanged(this);
      return this;
    },
    delete(value) {
      const set = members(this, 'delete');
      requireArgument(arguments.length, 'ViewTransitionTypeSet', 'delete');
      const result = setDelete.call(set, String(value));
      typesChanged(this);
      return result;
    },
    clear() { setClear.call(members(this, 'clear')); typesChanged(this); },
  };
  Object.defineProperties(ViewTransitionTypeSet.prototype, {
    entries: method(typeSetMethods.entries),
    keys: method(typeSetMethods.keys),
    values: method(typeSetMethods.values),
    forEach: method(typeSetMethods.forEach),
    has: method(typeSetMethods.has),
    add: method(typeSetMethods.add),
    delete: method(typeSetMethods.delete),
    clear: method(typeSetMethods.clear),
    size: accessor(getter('size', (self) => setSize.call(members(self, 'size')))),
    [Symbol.iterator]: { value: typeSetMethods.values, writable: true, configurable: true },
    [Symbol.toStringTag]: { value: 'ViewTransitionTypeSet', configurable: true },
  });
  Object.defineProperty(ViewTransitionTypeSet, 'prototype', { writable: false });
  function typeSet(types) {
    const self = Object.create(ViewTransitionTypeSet.prototype);
    typeSets.set(self, new SetCtor(types));
    return self;
  }

  const ViewTransition = function ViewTransition() {
    throw new TypeError('Illegal constructor');
  };
  const state = (self, name) => {
    const st = states.get(self);
    if (st === undefined) throw new TypeError(`Illegal invocation: ViewTransition.${name}`);
    return st;
  };
  const promiseGetter = (name) => getter(name, (self) => {
    const st = states.get(self);
    return st === undefined ? PromiseCtor.reject(new TypeError(`Illegal invocation: ViewTransition.${name}`)) : st[name].promise;
  });
  Object.defineProperties(ViewTransition.prototype, {
    updateCallbackDone: accessor(promiseGetter('updateCallbackDone')),
    ready: accessor(promiseGetter('ready')),
    finished: accessor(promiseGetter('finished')),
    types: accessor(getter('types', (self) => state(self, 'types').types)),
    transitionRoot: accessor(getter('transitionRoot', (self) => state(self, 'transitionRoot').root)),
    waitUntil: method({
      waitUntil(promise) {
        const st = state(this, 'waitUntil');
        requireArgument(arguments.length, 'ViewTransition', 'waitUntil');
        if (st.phase === 'done') return;
        if (st.waiting >= 1024) throw new DOMException('Too many pending promises', 'QuotaExceededError');
        ++st.waiting;
        const settled = () => { --st.waiting; finish(st); };
        promiseThen.call(PromiseCtor.resolve(promise), settled, settled);
      },
    }.waitUntil),
    skipTransition: method({
      skipTransition() {
        const st = state(this, 'skipTransition');
        if (st.phase !== 'done') skip(st, abortError('Transition was skipped'));
      },
    }.skipTransition),
    [Symbol.toStringTag]: { value: 'ViewTransition', configurable: true },
  });
  Object.defineProperty(ViewTransition, 'prototype', { writable: false });

  // "Skip the view transition": `ready` rejects with `reason` unless it has
  // settled, the update callback still runs, `finished` follows it. `ready`
  // is not marked handled: an unobserved rejection reaches `unhandledrejection`
  // (Chrome). `finished` follows an internal copy of the callback's outcome so
  // `updateCallbackDone` stays unhandled too.
  // `pyroOnly`: a skip Chrome would not make (one of Pyro's limits): its `ready` rejection is
  // marked handled, so it raises no `unhandledrejection` (a Playwright `pageerror`) where Chrome
  // runs the transition.
  function skip(st, reason, pyroOnly) {
    if (st.phase === 'done') return;
    if (pyroOnly && !st.readySettled) handled(st.ready.promise);
    const before = st.phase === 'pending-capture';
    if (st.runs) releaseRuns(st);
    if (before) pending.delete(st.scope);
    if (st.admitted) { captureValid(st.root, false, true, st.scope); st.admitted = false; }
    suppress(st, false);
    unmark(st);
    st.phase = 'done';
    if (st.timer !== null) { clearTimeoutFn.call(global, st.timer); st.timer = null; }
    if (active.get(st.scope) === st.self) active.delete(st.scope);
    live.delete(st);
    if (!st.readySettled) { st.readySettled = true; st.ready.reject(reason); }
    // A document that is not fully active runs no tasks: its callback runs
    // from a microtask so `finished` still settles.
    if (before) {
      if (st.inactive) promiseThen.call(PromiseCtor.resolve(), () => callUpdate(st));
      else {
        pendingSkips++;
        setTimeout_(() => {
          pendingSkips--;
          callUpdate(st);
        }, 0);
      }
    }
    promiseThen.call(st.updateDone.promise, () => st.finished.resolve(), (e) => st.finished.reject(e));
  }

  // After the update callback: capture the new state, then run the transition's animations.
  function animate(st) {
    if (st.phase === 'done') return;
    suppress(st, false);
    // The new state is captured at the scope's own size.
    if (st.marked) scopeState(st.scope, 1);
    if (!capture(st)) return;
    try { st.runs = transitionAnimations(st.root); } catch (_) { st.runs = null; }
    if (!st.runs) { skip(st, new DOMException('Cannot animate transition boxes', 'InvalidStateError'), true); return; }
    if (!native.sample(st.root, st.runs.sample(), st.runs.scripted())) { skip(st, abortError('Cannot sample transition boxes'), true); return; }
    st.phase = 'animating';
    st.readySettled = true;
    st.ready.resolve();
    let frames = 0;
    later(function checkAnimations() {
      if (st.phase !== 'animating') return;
      // The document became hidden while the transition ran: it is skipped (css-view-transitions-1 "update the
      // rendering": a hidden document skips its active transition).
      if (native.isHidden(st.root)) { skip(st, new DOMException('Document is hidden', 'InvalidStateError')); return; }
      if (!syncGeometry(st.root, st.scope)) { skip(st, abortError('Cannot sync transition geometry'), true); return; }
      const entries = transitionAnimations(st.root, true);
      // The window was resized since the old state was captured: the transition is skipped.
      if (sizeChanged(st.root, st.scope)) { skip(st, new DOMException('The snapshot containing block size changed', 'InvalidStateError')); return; }
      if (entries === null || ++frames > 4096) { skip(st, abortError('Transition animation limit reached'), true); return; }
      st.runs.sync(entries);
      if (!native.sample(st.root, st.runs.sample(), st.runs.scripted())) { skip(st, abortError('Cannot sample transition boxes'), true); return; }
      sendEvents(st, st.runs.events());
      // (A listener may have skipped the transition.)
      if (st.phase !== 'animating') return;
      if (st.runs.active()) { st.animationDone = false; st.idleFrames = 0; later(checkAnimations); return; }
      // The frame that sees the animations done keeps the pseudo-elements and the active
      // transition (script in that frame and its tasks still read them); the next frame cleans
      // up and resolves `finished`, ahead of that frame's animation frame callbacks (Chrome).
      if (!st.idleFrames++) { later(checkAnimations); return; }
      st.animationDone = true;
      finish(st);
      if (st.phase === 'animating') later(checkAnimations);
    });
  }

  function callUpdate(st) {
    if (st.called) return;
    st.called = true;
    if (st.phase !== 'done') suppress(st, true);
    if (st.phase !== 'done') st.timer = setTimeout_(() => skip(st, new DOMException('Update callback timed out', 'TimeoutError')), 4000);
    let result;
    try {
      if (!isFunction(st.update)) result = PromiseCtor.resolve();
      // A callback of a destroyed realm (a removed iframe's) is not run.
      else if (callbackGone(st.update)) result = PromiseCtor.reject(abortError('The update callback belongs to a detached document'));
      else result = PromiseCtor.resolve(st.update.call(undefined));
    } catch (e) {
      result = PromiseCtor.reject(e);
    }
    promiseThen.call(result, () => {
      if (st.timer !== null) { clearTimeoutFn.call(global, st.timer); st.timer = null; }
      st.updateCallbackDone.resolve();
      st.updateDone.resolve();
      animate(st);
    }, (e) => {
      st.updateCallbackDone.reject(e);
      st.updateDone.reject(e);
      suppress(st, false);
      if (st.phase !== 'done') skip(st, e);
    });
  }

  function start(scope, root, arg, hidden, inactive) {
    let update = null;
    let types = [];
    if (isFunction(arg)) {
      update = arg;
    } else if (arg !== undefined && arg !== null) {
      if (typeof arg !== 'object') throw new TypeError("Failed to execute 'startViewTransition': The provided value is not of type '(StartViewTransitionOptions or ViewTransitionUpdateCallback)'.");
      const u = arg.update;
      if (u !== undefined && u !== null) {
        if (!isFunction(u)) throw new TypeError("Failed to execute 'startViewTransition': The 'update' property is not a function.");
        update = u;
      }
      const t = arg.types;
      if (t !== undefined && t !== null) types = Array.from(t, String);
    }
    const self = Object.create(ViewTransition.prototype);
    const st = {
      self, scope, root, update, phase: 'pending-capture', called: false, readySettled: false, inactive, marked: false,
      types: typeSet(types), timer: null, waiting: 0, animationDone: false, idleFrames: 0, suppressing: false,
      updateCallbackDone: deferred(), ready: deferred(), finished: deferred(), updateDone: deferred(),
    };
    handled(st.updateDone.promise);
    states.set(self, st);
    // A document that is not fully active skips with AbortError and never
    // becomes the scope's active transition (Chrome).
    if (inactive) {
      skip(st, abortError('The document is not fully active'));
      return self;
    }
    const prior = active.get(scope);
    if (prior !== undefined) skip(states.get(prior), abortError('Old view transition aborted by new view transition.'));
    active.set(scope, self);
    live.add(st);
    if (hidden) {
      skip(st, new DOMException('Document is hidden', 'InvalidStateError'));
      return self;
    }
    st.admitted = captureValid(root, false, false, scope, true);
    if (!st.admitted) {
      skip(st, new DOMException('View transition capture limit reached', 'InvalidStateError'), true);
      return self;
    }
    st.marked = true;
    scopeState(scope, 2);
    typeSetOwners.set(st.types, st);
    markActive(st);
    pending.set(scope, st);
    if (!pumpQueued) {
      pumpQueued = true;
      later(() => {
        const batch = Array.from(pending.values());
        pending.clear();
        pumpQueued = false;
        for (const next of batch) {
          if (next.phase !== 'pending-capture' || !capture(next)) continue;
          next.phase = 'update-callback-called';
          callUpdate(next);
        }
      });
    }
    return self;
  }

  // Cross-document view transitions (css-view-transitions-2 "setup the outbound transition" and
  // "setup the inbound transition"): the outbound object `pageswap` carries, the old state of
  // which Rust captures after the event (`captureOutbound`) and hands to the next document, and the
  // inbound object `pagereveal` carries, which starts from that old state.
  function crossDocument(scope, root, types) {
    const self = Object.create(ViewTransition.prototype);
    const st = {
      self, scope, root, update: null, phase: 'update-callback-called', called: true, readySettled: false, inactive: false,
      marked: false, types: typeSet(types), timer: null, waiting: 0, animationDone: false, idleFrames: 0, suppressing: false,
      updateCallbackDone: deferred(), ready: deferred(), finished: deferred(), updateDone: deferred(), admitted: false,
    };
    handled(st.updateDone.promise);
    states.set(self, st);
    return st;
  }
  function startOutbound(scope, root, types) {
    const prior = active.get(scope);
    if (prior !== undefined) skip(states.get(prior), abortError('Old view transition aborted by new view transition.'));
    const st = crossDocument(scope, root, types);
    // The outbound transition has no update callback: it is done at once. It never becomes ready
    // (the document unloads first), unless script skips it.
    st.updateCallbackDone.resolve();
    st.updateDone.resolve();
    st.admitted = captureValid(root, false, false, scope, true);
    if (!st.admitted) return null;
    active.set(scope, st.self);
    live.add(st);
    return st.self;
  }
  // The old state, once `pageswap`'s listeners ran: false when script skipped the transition or the
  // state cannot be captured (the transition is skipped then).
  function captureOutbound(self) {
    const st = states.get(self);
    if (st === undefined || st.phase === 'done') return false;
    if (captureValid(st.root, true, false, st.scope)) return true;
    skip(st, new DOMException('Cannot capture view transition state', 'InvalidStateError'));
    return false;
  }
  // Rust installed the old state as the scope's capture before this call.
  function startInbound(scope, root, types) {
    const st = crossDocument(scope, root, types);
    st.admitted = true;
    typeSetOwners.set(st.types, st);
    markActive(st);
    active.set(scope, st.self);
    live.add(st);
    return st.self;
  }
  // The inbound transition's update callback is done as soon as `pagereveal`'s listeners ran; the
  // new state is captured in the same rendering update, before its animation frame callbacks.
  function revealed(self) {
    const st = states.get(self);
    if (st === undefined) return;
    st.updateCallbackDone.resolve();
    st.updateDone.resolve();
    animate(st);
  }

  function syncOne(st) {
    if (!st || st.phase !== 'animating' || !st.runs) return;
    syncGeometry(st.root, st.scope);
    const entries = transitionAnimations(st.root, true);
    st.runs.sync(entries === null ? [] : entries);
    native.sample(st.root, st.runs.sample(), st.runs.scripted());
  }

  function syncSample(scope) {
    if (scope === undefined) {
      for (const st of live) syncOne(st);
      return;
    }
    const self = active.get(scope);
    if (self) syncOne(states.get(self));
  }

  function skipAll() {
    for (const st of Array.from(live)) {
      if (st.phase !== 'done') {
        skip(st, abortError('Document is entering back-forward cache.'));
      }
    }
  }
  return { start, startOutbound, captureOutbound, startInbound, revealed, syncSample, skipAll, ViewTransition, ViewTransitionTypeSet, active: scope => active.get(scope) || null };
})
