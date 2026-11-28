// `Profiler` for one realm (JS Self-Profiling, https://wicg.github.io/js-self-profiling/). profiler.rs gives this module
// JavaScriptCore's sampling profiler and a few answers about the document:
//   native.active()            the realm's document is fully active
//   native.allowed()           its `Document-Policy` allows `js-profiling`
//   native.enable()/disable()  this realm's first profiler started / its last one stopped (enable: false = no sampler)
//   native.take()              the samples taken while this realm ran script since it last asked, already filtered for
//                              its document, each `[time, name, resource, name, resource, ...]` (the sampler's clock in
//                              seconds, then the stack root first; resource undefined for native code)
//   native.clock()             now on the clock of those times (monotonic seconds)
//   native.timer(ms, fn) / native.clearTimer(id)  a host timer that takes no setTimeout id and does not keep the page
//                              busy (the page's event loop can go idle while a profiler runs)
// The sampler sees the whole thread (every frame, popup and tab on it), so this module is never given what it sees:
// profiler.rs parses it, keeps the samples of this realm's script and cuts what the document may not look into, and
// only that reaches here. Nothing in this file touches another document's data, and (the module being made after page
// script ran) nothing in it relies on a built-in a page could have replaced for data that is not the page's own: the
// loops are plain index loops. Each running profiler keeps the samples taken after its start, no closer together than
// its sampleInterval (the sampler's own period is finer), up to its maxBufferSize; stop() resolves with the trace in
// the spec's resources/frames/stacks/samples form. Frames are deduplicated by (name, resource): JavaScriptCore
// reports where a frame was executing, not where its function starts, so `line` and `column` are left out (both are
// optional).
(function (native) {
  'use strict';
  const O = Object;
  const PromiseC = Promise;
  const DOMExceptionC = DOMException;
  const TypeErrorC = TypeError;
  const RangeErrorC = RangeError;
  const MapC = Map;
  const WeakMapC = WeakMap;
  const ReflectC = Reflect;
  const EventTargetC = EventTarget;
  const EventC = Event;
  const dispatchEvent = EventTargetC.prototype.dispatchEvent;
  const reportErrorC = globalThis.reportError;
  const perf = globalThis.performance;
  const nowOf = perf.now;
  const now = () => ReflectC.apply(nowOf, perf, []);

  // How often the running profilers collect what the sampler has taken (a stopping profiler collects at once).
  const DRAIN_MS = 20;
  // The sampler's period (profiler.rs: `JSC_sampleInterval`), the finest sampleInterval a profiler can have.
  const SAMPLER_MS = 10;
  // The most samples one profiler keeps, whatever its maxBufferSize (at the sampler's 100 per second that is hours).
  const MAX_BUFFER = 1 << 16;
  // The most stacks + frames + resources one profiler keeps: a sample adds up to 256 of them, so the samples alone do
  // not bound its memory. Past it the buffer is full.
  const MAX_NODES = 1 << 17;
  // The most profilers one realm has running at once.
  const MAX_PROFILERS = 8;

  const running = [];
  const states = new WeakMapC();
  let timer = null;
  let generation = 0;

  const report = (e) => {
    if (typeof reportErrorC === 'function') ReflectC.apply(reportErrorC, globalThis, [e]);
  };

  // ---- samples to profilers
  // The trace's resources, frames and stacks of one profiler gain the stack `item` ([time, name, resource, ...], the
  // root first) and its sample.
  const nodes = (state) => state.stacks.length + state.frames.length + state.resources.length;
  const addSample = (state, time, item) => {
    let stackId;
    for (let k = 1; k < item.length; k += 2) {
      const name = item[k];
      const url = item[k + 1];
      let resourceId;
      if (url !== undefined) {
        resourceId = state.resourceIds.get(url);
        if (resourceId === undefined) {
          resourceId = state.resources.length;
          state.resources.push(url);
          state.resourceIds.set(url, resourceId);
        }
      }
      const frameKey = `${resourceId === undefined ? '' : resourceId}\0${name}`;
      let frameId = state.frameIds.get(frameKey);
      if (frameId === undefined) {
        frameId = state.frames.length;
        state.frames.push(resourceId === undefined ? { name } : { name, resourceId });
        state.frameIds.set(frameKey, frameId);
      }
      const stackKey = `${stackId === undefined ? '' : stackId}:${frameId}`;
      let id = state.stackIds.get(stackKey);
      if (id === undefined) {
        id = state.stacks.length;
        state.stacks.push(stackId === undefined ? { frameId } : { parentId: stackId, frameId });
        state.stackIds.set(stackKey, id);
      }
      stackId = id;
    }
    state.samples.push(stackId === undefined ? { timestamp: time } : { timestamp: time, stackId });
  };

  // `samplebufferfull` is fired in a task of its own, never from inside stop() or the middle of a drain.
  let fullQueue = [];
  const fireFull = () => {
    const queue = fullQueue;
    fullQueue = [];
    for (let i = 0; i < queue.length; i++) {
      const state = queue[i];
      if (state.stopped) continue;
      try {
        ReflectC.apply(dispatchEvent, state.profiler, [new EventC('samplebufferfull')]);
      } catch (e) {
        report(e);
      }
    }
  };
  const bufferFull = (state) => {
    if (state.fullReported) return;
    state.fullReported = true;
    fullQueue.push(state);
    let id = -1;
    try { id = native.timer(0, fireFull); } catch (_) { /* no event loop */ }
    if (id < 0) fireFull();
  };

  // Hands this realm's samples to the running profilers.
  const ingest = (items) => {
    if (items.length === 0) return;
    // The samples' clock to performance.now(): both read now.
    const at = now();
    const offset = native.clock();
    for (let i = 0; i < items.length; i++) {
      const item = items[i];
      const taken = item[0];
      // performance.now() has steps of 100 microseconds.
      let time = Math.floor((at - (offset - taken) * 1000) * 10) / 10;
      if (time > at) time = at;
      for (let j = 0; j < running.length; j++) {
        const state = running[j];
        // Taken before this profiler started (compared on the sampler's clock, which has no rounding).
        if (taken < state.startClock || time - state.last < state.gap) continue;
        if (state.samples.length < state.max && nodes(state) < MAX_NODES) {
          state.last = time;
          addSample(state, time < state.start ? state.start : time, item);
        }
        // The buffer is full: later samples are dropped, and the page hears of it once.
        if ((state.samples.length >= state.max || nodes(state) >= MAX_NODES) && !state.stopping) bufferFull(state);
      }
    }
  };

  const drain = () => {
    let items;
    try {
      items = native.take();
    } catch (_) {
      return;
    }
    ingest(items);
  };

  const tick = () => {
    timer = null;
    if (!native.active()) {
      // The document is gone: nothing will read these profilers' traces.
      for (let i = 0; i < running.length; i++) running[i].stopped = true;
      running.length = 0;
      native.disable();
      return;
    }
    drain();
    schedule();
  };
  const schedule = () => {
    if (timer !== null || running.length === 0) return;
    const mine = ++generation;
    let id;
    try {
      id = native.timer(DRAIN_MS, () => { if (mine === generation) tick(); });
    } catch (_) {
      id = -1;
    }
    // No event loop to time it: samples are collected when a profiler stops.
    if (id >= 0) timer = id;
  };
  const cancelTimer = () => {
    if (timer === null) return;
    generation++;
    if (timer > 0) { try { native.clearTimer(timer); } catch (_) { /* gone with its document */ } }
    timer = null;
  };

  // ---- Profiler
  const stateOf = (self, what) => {
    const state = states.get(self);
    if (state === undefined) throw new TypeErrorC(`Failed to execute '${what}' on 'Profiler': Illegal invocation`);
    return state;
  };

  // ProfilerInitOptions: required DOMHighResTimeStamp sampleInterval, required unsigned long maxBufferSize.
  const toInit = (options) => {
    const fail = (what) => new TypeErrorC(`Failed to construct 'Profiler': ${what}`);
    if (options === null || (typeof options !== 'object' && typeof options !== 'function')) {
      throw fail('The provided value is not of type \'ProfilerInitOptions\'.');
    }
    const rawInterval = options.sampleInterval;
    if (rawInterval === undefined) throw fail("Failed to read the 'sampleInterval' property from 'ProfilerInitOptions': Required member is undefined.");
    const interval = +rawInterval;
    if (!Number.isFinite(interval)) throw fail("The provided double value for 'sampleInterval' is non-finite.");
    const rawMax = options.maxBufferSize;
    if (rawMax === undefined) throw fail("Failed to read the 'maxBufferSize' property from 'ProfilerInitOptions': Required member is undefined.");
    // [unsigned long] without [EnforceRange]: modulo 2^32.
    const max = +rawMax;
    return { interval, max: Number.isFinite(max) ? (Math.trunc(max) % 4294967296 + 4294967296) % 4294967296 : 0 };
  };

  class Profiler extends EventTargetC {
    constructor(options) {
      if (arguments.length < 1) throw new TypeErrorC("Failed to construct 'Profiler': 1 argument required, but only 0 present.");
      const init = toInit(options);
      if (init.interval < 0) throw new RangeErrorC("Failed to construct 'Profiler': The sampleInterval must not be negative.");
      if (!native.active()) throw new DOMExceptionC('The document is not fully active.', 'InvalidStateError');
      if (!native.allowed()) throw new DOMExceptionC('JS profiling is not allowed by the document policy.', 'NotAllowedError');
      if (running.length >= MAX_PROFILERS) throw new DOMExceptionC('Too many profilers are running.', 'QuotaExceededError');
      super();
      if (running.length === 0 && !native.enable()) throw new DOMExceptionC('JS profiling is not supported.', 'NotSupportedError');
      if (running.length === 0) {
        // What the sampler took before this profiler: not its.
        try { native.take(); } catch (_) { /* nothing to drop */ }
      }
      const state = {
        profiler: this,
        // The sampler cannot go below its own period; a coarser interval keeps the samples that far apart (its
        // timing varies by a fifth).
        interval: Math.max(init.interval, SAMPLER_MS),
        gap: init.interval > SAMPLER_MS ? init.interval * 0.8 : 0,
        // A page cannot ask for more samples than this: the buffer is memory of the browser's.
        max: init.max < MAX_BUFFER ? init.max : MAX_BUFFER,
        start: now(),
        startClock: native.clock(),
        last: -Infinity,
        stopped: false,
        stopping: false,
        fullReported: false,
        resources: [],
        resourceIds: new MapC(),
        frames: [],
        frameIds: new MapC(),
        stacks: [],
        stackIds: new MapC(),
        samples: [],
      };
      states.set(this, state);
      running[running.length] = state;
      schedule();
    }
    get sampleInterval() { return stateOf(this, 'sampleInterval').interval; }
    get stopped() { return stateOf(this, 'stopped').stopped; }
    stop() {
      let state;
      try {
        state = stateOf(this, 'stop');
      } catch (e) {
        return PromiseC.reject(e);
      }
      if (state.stopped) return PromiseC.reject(new DOMExceptionC('The profiler has already been stopped.', 'InvalidStateError'));
      // The samples taken so far, then no more.
      state.stopping = true;
      drain();
      state.stopped = true;
      running.splice(running.indexOf(state), 1);
      if (running.length === 0) {
        cancelTimer();
        native.disable();
      }
      return PromiseC.resolve({ resources: state.resources, frames: state.frames, stacks: state.stacks, samples: state.samples });
    }
  }

  O.defineProperty(Profiler.prototype, Symbol.toStringTag, { value: 'Profiler', configurable: true });
  for (const k of O.getOwnPropertyNames(Profiler.prototype)) {
    if (k === 'constructor') continue;
    const d = O.getOwnPropertyDescriptor(Profiler.prototype, k);
    d.enumerable = true;
    O.defineProperty(Profiler.prototype, k, d);
  }
  return { Profiler };
});
