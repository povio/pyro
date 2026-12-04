//! CSS Layout API: `CSS.layoutWorklet`, `LayoutWorkletGlobalScope`, `registerLayout`,
//! and synchronous layout/intrinsicSizes invocation during Blitz layout.

use std::cell::RefCell;
use std::rc::Rc;

use pyro_dom::custom_layout::{
    CustomChildFragmentPlacement, CustomChildFragmentResult, CustomLayoutChildInfo, CustomLayoutConstraintsInput,
    CustomLayoutHost, CustomLayoutNodeInfo, CustomLayoutOutput, CustomLayoutPropValue,
};
use pyro_js::{JsResult, Object, RealmOptions, Scope, Value};
use rustc_hash::FxHashMap;

use crate::page::PageDom;
use crate::paint_worklet::{loaded_or_threw, run_module};

const LAYOUT_HELPER_KEY: &str = "__lpLayoutWorkletHelper";

const PRELUDE: &str = r#"(function (global, typedOmHelpers) {
  'use strict';
  const definitions = new Map();
  const TypeErrorC = TypeError;
  const illegalToken = Symbol('LayoutWorklet');

  if (typeof global.DOMException !== 'function') {
    class DOMException extends Error {
      constructor(message = '', name = 'Error') {
        super(String(message));
        this.name = String(name);
      }
    }
    Object.defineProperty(global, 'DOMException', { value: DOMException, writable: true, configurable: true });
  }

  const toSequence = (value, what) => {
    if (value === undefined) return [];
    if (value === null || (typeof value !== 'object' && typeof value !== 'function') || typeof value[Symbol.iterator] !== 'function') {
      throw new TypeErrorC(`Failed to execute 'registerLayout' on 'LayoutWorkletGlobalScope': The '${what}' property is not iterable.`);
    }
    return Array.from(value, String);
  };

  const isConstructor = (f) => {
    if (typeof f !== 'function') return false;
    try { Reflect.construct(String, [], f); return true; } catch { return false; }
  };

  // Structured clone for constraints.data and fragment.data within the worklet realm.
  const structuredCloneData = (val, seen = new WeakMap()) => {
    if (val === null || val === undefined) return val;
    const t = typeof val;
    if (t === 'boolean' || t === 'number' || t === 'string' || t === 'bigint') return val;
    if (t === 'symbol' || t === 'function') {
      throw new global.DOMException('The object could not be cloned.', 'DataCloneError');
    }
    if (typeof SharedArrayBuffer !== 'undefined' && val instanceof SharedArrayBuffer) {
      throw new global.DOMException('SharedArrayBuffer cannot be cloned.', 'DataCloneError');
    }
    if (val instanceof Promise || val instanceof WeakMap || val instanceof WeakSet) {
      throw new global.DOMException('The object could not be cloned.', 'DataCloneError');
    }
    if (seen.has(val)) return seen.get(val);
    if (val instanceof Date) return new Date(val.getTime());
    if (val instanceof RegExp) return new RegExp(val.source, val.flags);
    if (val instanceof ArrayBuffer) return val.slice(0);
    if (ArrayBuffer.isView(val)) {
      if (val instanceof DataView) {
        return new DataView(val.buffer.slice(val.byteOffset, val.byteOffset + val.byteLength));
      }
      return new val.constructor(val.buffer.slice(val.byteOffset, val.byteOffset + val.byteLength));
    }
    if (val instanceof Map) {
      const out = new Map();
      seen.set(val, out);
      for (const [k, v] of val) out.set(structuredCloneData(k, seen), structuredCloneData(v, seen));
      return out;
    }
    if (val instanceof Set) {
      const out = new Set();
      seen.set(val, out);
      for (const v of val) out.add(structuredCloneData(v, seen));
      return out;
    }
    if (Array.isArray(val)) {
      const out = new Array(val.length);
      seen.set(val, out);
      for (let i = 0; i < val.length; i++) {
        if (i in val) out[i] = structuredCloneData(val[i], seen);
      }
      return out;
    }
    const out = {};
    seen.set(val, out);
    for (const key of Object.keys(val)) {
      out[key] = structuredCloneData(val[key], seen);
    }
    return out;
  };

  // Storage for structured-cloned data across nested layout() calls.
  const dataStore = new Map();
  let nextDataId = 1;
  const storeData = (val) => {
    if (val === undefined || val === null) return 0;
    const cloned = structuredCloneData(val);
    const id = nextDataId++;
    dataStore.set(id, cloned);
    return id;
  };
  const takeClonedData = (id) => {
    if (!id) return null;
    if (!dataStore.has(id)) return null;
    return structuredCloneData(dataStore.get(id));
  };

  class LayoutEdges {
    #is; #ie; #bs; #be;
    constructor(token, is, ie, bs, be) {
      if (token !== illegalToken) throw new TypeErrorC('Illegal constructor');
      this.#is = is; this.#ie = ie; this.#bs = bs; this.#be = be;
    }
    get inlineStart() { return this.#is; }
    get inlineEnd() { return this.#ie; }
    get blockStart() { return this.#bs; }
    get blockEnd() { return this.#be; }
    get inline() { return this.#is + this.#ie; }
    get block() { return this.#bs + this.#be; }
  }

  class LayoutConstraints {
    #ais; #abs; #fis; #fbs; #pis; #pbs; #bft; #bfs; #data;
    constructor(token, ais, abs, fis, fbs, pis, pbs, bft, bfs, data) {
      if (token !== illegalToken) throw new TypeErrorC('Illegal constructor');
      this.#ais = ais; this.#abs = abs;
      this.#fis = fis; this.#fbs = fbs;
      this.#pis = pis; this.#pbs = pbs;
      this.#bft = bft; this.#bfs = bfs;
      this.#data = data;
    }
    get availableInlineSize() { return this.#ais; }
    get availableBlockSize() { return this.#abs; }
    get fixedInlineSize() { return this.#fis; }
    get fixedBlockSize() { return this.#fbs; }
    get percentageInlineSize() { return this.#pis; }
    get percentageBlockSize() { return this.#pbs; }
    get blockFragmentationType() { return this.#bft; }
    get blockFragmentSize() { return this.#bfs; }
    get data() { return this.#data; }
  }

  class IntrinsicSizes {
    #min; #max;
    constructor(token, min, max) {
      if (token !== illegalToken) throw new TypeErrorC('Illegal constructor');
      this.#min = min; this.#max = max;
    }
    get minContentSize() { return this.#min; }
    get maxContentSize() { return this.#max; }
  }

  class LayoutFragment {
    #is; #bs; #io = 0; #bo = 0; #data; #baseline; #breakToken;
    constructor(token, is, bs, data, baseline, breakToken) {
      if (token !== illegalToken) throw new TypeErrorC('Illegal constructor');
      this.#is = is; this.#bs = bs;
      this.#data = data; this.#baseline = baseline;
      this.#breakToken = breakToken;
    }
    get inlineSize() { return this.#is; }
    get blockSize() { return this.#bs; }
    get inlineOffset() { return this.#io; }
    set inlineOffset(v) { const n = Number(v); if (Number.isFinite(n)) this.#io = n; }
    get blockOffset() { return this.#bo; }
    set blockOffset(v) { const n = Number(v); if (Number.isFinite(n)) this.#bo = n; }
    get data() { return this.#data; }
    get baseline() { return this.#baseline; }
    get breakToken() { return this.#breakToken; }
  }

  // Per-invocation frame state so nested/re-entrant custom layouts stay isolated
  // and async child calls drain microtasks cleanly between top-level JS entries.
  let nextFrameId = 1;
  const frames = new Map();
  let currentFrame = null;

  const fragmentMeta = new WeakMap();

  const sanitizeSizeClamp = (v) => {
    if (v === undefined || v === null) return null;
    const n = Number(v);
    if (!Number.isFinite(n)) return null;
    return n < 0 ? 0 : n;
  };
  const sanitizeBlockAvail = (v) => {
    if (v === undefined || v === null) return null;
    const n = Number(v);
    if (!Number.isFinite(n) || n < 0) return null;
    return n;
  };

  class LayoutChild {
    #index; #styleMap;
    constructor(token, index, styleMap) {
      if (token !== illegalToken) throw new TypeErrorC('Illegal constructor');
      this.#index = index;
      this.#styleMap = styleMap;
    }
    get styleMap() { return this.#styleMap; }
    intrinsicSizes() {
      const frame = currentFrame;
      if (!frame || frame.kind !== 'intrinsic' || !frame.activeChildren.has(this)) {
        return Promise.reject(new TypeErrorC('LayoutChild is no longer valid.'));
      }
      const idx = this.#index;
      return new Promise((resolve, reject) => {
        frame.pendingReqs.push({ kind: 'intrinsic', index: idx, resolve, reject });
      });
    }
    layoutNextFragment(constraintsOptions = {}, _breakToken = null) {
      const frame = currentFrame;
      if (!frame || frame.kind !== 'layout' || !frame.activeChildren.has(this)) {
        return Promise.reject(new TypeErrorC('LayoutChild is no longer valid.'));
      }
      if (constraintsOptions !== null && constraintsOptions !== undefined && typeof constraintsOptions !== 'object') {
        return Promise.reject(new TypeErrorC('constraintsOptions must be an object.'));
      }
      const opts = constraintsOptions || {};
      let dataId = 0;
      try {
        if ('data' in opts && opts.data !== undefined && opts.data !== null) {
          dataId = storeData(opts.data);
        }
      } catch (e) {
        return Promise.reject(e);
      }
      const ais = sanitizeSizeClamp(opts.availableInlineSize);
      const abs = sanitizeSizeClamp(opts.availableBlockSize);
      const fis = sanitizeSizeClamp(opts.fixedInlineSize);
      const fbs = sanitizeSizeClamp(opts.fixedBlockSize);
      const pis = sanitizeSizeClamp(opts.percentageInlineSize);
      const pbs = (opts.percentageBlockSize !== undefined && opts.percentageBlockSize !== null)
        ? sanitizeBlockAvail(opts.percentageBlockSize)
        : (opts.availableBlockSize !== undefined && opts.availableBlockSize !== null && Number(opts.availableBlockSize) < 0)
          ? null
          : abs;
      const idx = this.#index;
      return new Promise((resolve, reject) => {
        frame.pendingReqs.push({
          kind: 'layout',
          index: idx,
          ais, abs, fis, fbs, pis, pbs,
          dataId,
          resolve,
          reject,
        });
      });
    }
  }

  for (const [name, cls] of Object.entries({ LayoutEdges, LayoutConstraints, IntrinsicSizes, LayoutFragment, LayoutChild })) {
    Object.defineProperty(global, name, { value: cls, writable: true, configurable: true });
  }

  Object.defineProperty(global, 'registerLayout', {
    value: function registerLayout(name, layoutCtor) {
      if (arguments.length < 2) throw new TypeErrorC(`Failed to execute 'registerLayout' on 'LayoutWorkletGlobalScope': 2 arguments required, but only ${arguments.length} present.`);
      name = String(name);
      if (name === '') throw new TypeErrorC("Failed to execute 'registerLayout' on 'LayoutWorkletGlobalScope': The empty string is not a valid name.");
      if (definitions.has(name)) {
        throw new global.DOMException(`A class with name:'${name}' is already registered.`, 'InvalidModificationError');
      }
      if (!isConstructor(layoutCtor)) throw new TypeErrorC("Failed to execute 'registerLayout' on 'LayoutWorkletGlobalScope': The provided callback is not a constructor.");
      const inputProperties = toSequence(layoutCtor.inputProperties, 'inputProperties');
      const childInputProperties = toSequence(layoutCtor.childInputProperties, 'childInputProperties');
      const layoutOptions = layoutCtor.layoutOptions;
      let childDisplay = 'block';
      let sizing = 'block-like';
      if (layoutOptions !== undefined && layoutOptions !== null) {
        if (typeof layoutOptions !== 'object') {
          throw new TypeErrorC("Failed to execute 'registerLayout' on 'LayoutWorkletGlobalScope': The 'layoutOptions' property is not an object.");
        }
        if (layoutOptions.childDisplay !== undefined) {
          childDisplay = String(layoutOptions.childDisplay);
          if (childDisplay !== 'block' && childDisplay !== 'normal') {
            throw new TypeErrorC(`Invalid childDisplay '${childDisplay}'.`);
          }
        }
        if (layoutOptions.sizing !== undefined) {
          sizing = String(layoutOptions.sizing);
          if (sizing !== 'block-like' && sizing !== 'manual') {
            throw new TypeErrorC(`Invalid sizing '${sizing}'.`);
          }
        }
      }
      const prototype = layoutCtor.prototype;
      if (prototype === null || (typeof prototype !== 'object' && typeof prototype !== 'function')) {
        throw new TypeErrorC("Failed to execute 'registerLayout' on 'LayoutWorkletGlobalScope': The 'prototype' object on the class does not exist.");
      }
      if (typeof prototype.intrinsicSizes !== 'function') {
        throw new TypeErrorC("Failed to execute 'registerLayout' on 'LayoutWorkletGlobalScope': The 'intrinsicSizes' function on the prototype does not exist.");
      }
      if (typeof prototype.layout !== 'function') {
        throw new TypeErrorC("Failed to execute 'registerLayout' on 'LayoutWorkletGlobalScope': The 'layout' function on the prototype does not exist.");
      }
      definitions.set(name, {
        layoutCtor,
        inputProperties,
        childInputProperties,
        childDisplayBlock: childDisplay === 'block',
        sizingManual: sizing === 'manual',
        intrinsicFn: prototype.intrinsicSizes,
        layoutFn: prototype.layout,
        instance: undefined,
        invalid: false,
      });
    },
    writable: true, configurable: true,
  });

  const getInstance = (def) => {
    if (def.invalid) return null;
    if (def.instance === undefined) {
      try {
        def.instance = new def.layoutCtor();
      } catch {
        def.invalid = true;
        return null;
      }
    }
    return def.instance;
  };

  return {
    hasDefinition(name) {
      return definitions.has(name);
    },
    getMeta(name) {
      const def = definitions.get(name);
      if (!def) return null;
      return [def.inputProperties, def.childInputProperties, def.childDisplayBlock, def.sizingManual];
    },
    startIntrinsicSizes(name, edgesArr, propEntries, childrenPropEntries) {
      const def = definitions.get(name);
      if (!def || def.invalid) return 0;
      const inst = getInstance(def);
      if (!inst) return 0;

      const id = nextFrameId++;
      const curChildren = new Set();
      const children = childrenPropEntries.map((entries, idx) => {
        const c = new LayoutChild(illegalToken, idx, typedOmHelpers.paintStyleMap(entries));
        curChildren.add(c);
        return c;
      });
      const frame = {
        id,
        kind: 'intrinsic',
        prevFrame: currentFrame,
        activeChildren: curChildren,
        activeFragments: null,
        pendingReqs: [],
        nextReqIdx: 0,
        settled: false,
        ok: false,
        value: null,
      };
      frames.set(id, frame);
      currentFrame = frame;

      try {
        const edges = new LayoutEdges(illegalToken, edgesArr[0], edgesArr[1], edgesArr[2], edgesArr[3]);
        const styleMap = typedOmHelpers.paintStyleMap(propEntries);
        const ret = def.intrinsicFn.call(inst, children, edges, styleMap);
        if (!ret || typeof ret.then !== 'function') {
          frames.delete(id);
          currentFrame = frame.prevFrame;
          return 0;
        }
        ret.then(
          (val) => {
            frame.activeChildren.clear();
            if (!val || typeof val !== 'object') {
              frame.settled = true;
              frame.ok = false;
              return;
            }
            const minS = Number(val.minContentSize);
            const maxS = Number(val.maxContentSize);
            if (!Number.isFinite(minS) || !Number.isFinite(maxS)) {
              frame.settled = true;
              frame.ok = false;
              return;
            }
            const minClamped = minS < 0 ? 0 : minS;
            const maxClamped = maxS < 0 ? 0 : maxS;
            frame.settled = true;
            frame.ok = true;
            frame.value = [Math.min(minClamped, maxClamped), maxClamped];
          },
          () => {
            frame.activeChildren.clear();
            frame.settled = true;
            frame.ok = false;
          }
        );
        return id;
      } catch {
        frames.delete(id);
        currentFrame = frame.prevFrame;
        return 0;
      }
    },
    startLayout(name, edgesArr, constraintsArr, propEntries, childrenPropEntries) {
      const def = definitions.get(name);
      if (!def || def.invalid) return 0;
      const inst = getInstance(def);
      if (!inst) return 0;

      const id = nextFrameId++;
      const curChildren = new Set();
      const curFragments = new Set();
      const children = childrenPropEntries.map((entries, idx) => {
        const c = new LayoutChild(illegalToken, idx, typedOmHelpers.paintStyleMap(entries));
        curChildren.add(c);
        return c;
      });
      const frame = {
        id,
        kind: 'layout',
        prevFrame: currentFrame,
        activeChildren: curChildren,
        activeFragments: curFragments,
        pendingReqs: [],
        nextReqIdx: 0,
        settled: false,
        ok: false,
        value: null,
      };
      frames.set(id, frame);
      currentFrame = frame;

      try {
        const edges = new LayoutEdges(illegalToken, edgesArr[0], edgesArr[1], edgesArr[2], edgesArr[3]);
        const cData = constraintsArr[6] ? takeClonedData(constraintsArr[6]) : null;
        const constraints = new LayoutConstraints(
          illegalToken,
          constraintsArr[0], constraintsArr[1],
          constraintsArr[2], constraintsArr[3],
          constraintsArr[4], constraintsArr[5],
          'none', null, cData
        );
        const styleMap = typedOmHelpers.paintStyleMap(propEntries);
        const ret = def.layoutFn.call(inst, children, edges, constraints, styleMap);
        if (!ret || typeof ret.then !== 'function') {
          frames.delete(id);
          currentFrame = frame.prevFrame;
          return 0;
        }
        ret.then(
          (val) => {
            const validFrags = new Set(frame.activeFragments);
            frame.activeChildren.clear();
            frame.activeFragments.clear();
            if (!val || typeof val !== 'object') {
              frame.settled = true;
              frame.ok = false;
              return;
            }
            let autoBlockSize = null;
            if (val.autoBlockSize !== undefined && val.autoBlockSize !== null) {
              const n = Number(val.autoBlockSize);
              autoBlockSize = Number.isFinite(n) ? (n < 0 ? 0 : n) : null;
            }
            let baseline = null;
            if (val.baseline !== undefined && val.baseline !== null) {
              const b = Number(val.baseline);
              if (Number.isFinite(b)) baseline = b;
            }
            let dataId = 0;
            if ('data' in val && val.data !== undefined && val.data !== null) {
              try {
                dataId = storeData(val.data);
              } catch {
                frame.settled = true;
                frame.ok = false;
                return;
              }
            }
            const fragsOut = [];
            if (val.childFragments !== undefined && val.childFragments !== null) {
              if (typeof val.childFragments[Symbol.iterator] !== 'function') {
                frame.settled = true;
                frame.ok = false;
                return;
              }
              for (const f of val.childFragments) {
                if (!validFrags.has(f)) {
                  frame.settled = true;
                  frame.ok = false;
                  return;
                }
                const meta = fragmentMeta.get(f);
                if (!meta) {
                  frame.settled = true;
                  frame.ok = false;
                  return;
                }
                fragsOut.push([
                  meta.childIndex,
                  f.inlineOffset,
                  f.blockOffset,
                  meta.ais, meta.abs, meta.fis, meta.fbs, meta.pis, meta.pbs, meta.dataId,
                ]);
              }
            }
            frame.settled = true;
            frame.ok = true;
            frame.value = [autoBlockSize, baseline, dataId, fragsOut];
          },
          () => {
            frame.activeChildren.clear();
            frame.activeFragments.clear();
            frame.settled = true;
            frame.ok = false;
          }
        );
        return id;
      } catch {
        frames.delete(id);
        currentFrame = frame.prevFrame;
        return 0;
      }
    },
    pollFrame(frameId) {
      const frame = frames.get(frameId);
      if (!frame) return [2];
      if (frame.nextReqIdx < frame.pendingReqs.length) {
        const reqIdx = frame.nextReqIdx++;
        const req = frame.pendingReqs[reqIdx];
        if (req.kind === 'intrinsic') {
          return [0, reqIdx, 0, req.index];
        }
        return [0, reqIdx, 1, req.index, req.ais, req.abs, req.fis, req.fbs, req.pis, req.pbs, req.dataId];
      }
      if (frame.settled) {
        frames.delete(frameId);
        currentFrame = frame.prevFrame;
        return [1, frame.ok, frame.value];
      }
      frames.delete(frameId);
      currentFrame = frame.prevFrame;
      return [2];
    },
    resolveReq(frameId, reqIdx, a, b, c, d) {
      const frame = frames.get(frameId);
      if (!frame) return;
      const req = frame.pendingReqs[reqIdx];
      if (!req) return;
      currentFrame = frame;
      if (req.kind === 'intrinsic') {
        req.resolve(new IntrinsicSizes(illegalToken, a, b));
      } else {
        const childData = d ? takeClonedData(d) : null;
        const frag = new LayoutFragment(illegalToken, a, b, childData, c ?? null, null);
        frame.activeFragments.add(frag);
        fragmentMeta.set(frag, {
          childIndex: req.index,
          ais: req.ais, abs: req.abs, fis: req.fis, fbs: req.fbs, pis: req.pis, pbs: req.pbs, dataId: req.dataId,
        });
        req.resolve(frag);
      }
    },
  };
})"#;

pub(crate) fn layout_worklet<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Option<Value<'s>>> {
    if !crate::secure_context::secure(s, page) {
        return Ok(None);
    }
    let factory = crate::paint_worklet::MODULE.module(s, page)?.get("layoutWorklet")?;
    let factory = factory.as_object().expect("paint_worklet.js layoutWorklet");
    let backend = natives(s)?;
    factory.call(None, &[backend.value()]).map(Some)
}

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    let active = s.function("active", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.is_fully_active())))?;
    native.set_atom("active", active.value())?;
    let evaluate_fn = s.function("evaluate", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let source = a.get(0).to_string()?;
        let url = a.get(1).to_string()?;
        let credentials = a.get(2).to_string()?;
        let graph = a.get(3).to_number()? as u64;
        let referrer_policy = s
            .unwrap::<crate::response::Response>(a.get(4))
            .and_then(|r| r.raw_header("referrer-policy"));
        evaluate(s, &page, &source, &url, &credentials, referrer_policy.as_deref(), graph)
    })?;
    native.set_atom("evaluate", evaluate_fn.value())?;
    let state = s.function("moduleState", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let url = a.get(0).to_string()?;
        let state = match page.layout_worklet_modules.borrow().get(&url) {
            Some(m) if m.fetched => "fetched",
            Some(_) => "fetching",
            None => "none",
        };
        Ok(s.string(state))
    })?;
    native.set_atom("moduleState", state.value())?;
    let module_graph = s.function("moduleGraph", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let url = a.get(0).to_string()?;
        let graph = page.layout_worklet_modules.borrow().get(&url).map_or(-1.0, |m| m.graph as f64);
        Ok(s.number(graph))
    })?;
    native.set_atom("moduleGraph", module_graph.value())?;
    let await_graph_fn = s.function("awaitGraph", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let url = a.get(0).to_string()?;
        await_graph(s, &page, &url)
    })?;
    native.set_atom("awaitGraph", await_graph_fn.value())?;
    let module_fetch = crate::fetch::internal_fetch(s, pyro_net::csp::RequestDest::PaintWorklet)?;
    native.set_atom("fetch", module_fetch.value())?;
    Ok(native)
}

#[derive(Clone)]
struct CrossGroupSettle {
    deferred: Rc<RefCell<Option<pyro_js::Deferred>>>,
    caller: pyro_js::WeakRealm,
}

impl CrossGroupSettle {
    fn new(s: &Scope<'_>, deferred: pyro_js::Deferred) -> Self {
        Self {
            deferred: Rc::new(RefCell::new(Some(deferred))),
            caller: s.realm().downgrade(),
        }
    }

    fn now(&self, s: &Scope<'_>, result: Result<(), Value<'_>>) -> JsResult<()> {
        let Some(d) = self.deferred.borrow_mut().take() else { return Ok(()) };
        match result {
            Ok(()) => d.resolve(s, s.undefined()),
            Err(e) => d.reject(s, e),
        }
    }

    fn settle_from_worklet(&self, ok: bool, err_name: String, err_msg: String) {
        let Some(d) = self.deferred.borrow_mut().take() else { return };
        let Some(realm) = self.caller.upgrade() else { return };
        let Ok(cs) = realm.scope() else { return };
        if ok {
            let _ = d.resolve(&cs, cs.undefined());
            return;
        }
        let err_val = match err_name.as_str() {
            "SyntaxError" => pyro_js::JsError::Syntax(err_msg.into()).to_value(&cs),
            "TypeError" => pyro_js::JsError::Type(err_msg.into()).to_value(&cs),
            "RangeError" => pyro_js::JsError::Range(err_msg.into()).to_value(&cs),
            "ReferenceError" => pyro_js::JsError::Reference(err_msg.into()).to_value(&cs),
            _ => pyro_js::JsError::Type(err_msg.into()).to_value(&cs),
        };
        let _ = d.reject(&cs, err_val);
    }

    fn extract_err(_ws: &Scope<'_>, v: Value<'_>) -> (String, String) {
        v.as_object()
            .and_then(|obj| {
                let name = obj.get_atom("name").ok()?.as_string().unwrap_or_else(|| "Error".into());
                let msg = obj.get_atom("message").ok().and_then(|m| m.as_string()).unwrap_or_default();
                Some((name, msg))
            })
            .unwrap_or_else(|| ("Error".into(), String::new()))
    }

    fn when<'s>(
        &self,
        s: &Scope<'s>,
        ws: &Scope<'_>,
        promise: Value<'_>,
        next: impl for<'w> Fn(&Scope<'w>, Value<'w>) -> Option<JsResult<Value<'w>>> + 'static,
    ) -> JsResult<()> {
        let (ok, err) = (self.clone(), self.clone());
        let next = Rc::new(next);
        let on_ok = ws.function("fulfilled", move |ws, _, a| {
            match next(ws, a.get(0)) {
                None => ok.settle_from_worklet(true, String::new(), String::new()),
                Some(Err(e)) => {
                    let (n, m) = Self::extract_err(ws, e.to_value(ws));
                    ok.settle_from_worklet(false, n, m);
                }
                Some(Ok(after)) => {
                    if let Err(e) = ok.when_worklet(ws, after) {
                        let (n, m) = Self::extract_err(ws, e.to_value(ws));
                        ok.settle_from_worklet(false, n, m);
                    }
                }
            }
            Ok(ws.undefined())
        })?;
        let on_err = ws.function("rejected", move |ws, _, a| {
            let (n, m) = Self::extract_err(ws, a.get(0));
            err.settle_from_worklet(false, n, m);
            Ok(ws.undefined())
        })?;
        let then = promise.as_object().map(|p| p.get_atom("then")).transpose()?.and_then(|t| t.as_object());
        match (then, promise.as_object()) {
            (Some(then), Some(p)) => {
                then.call(Some(p), &[on_ok.value(), on_err.value()])?;
                Ok(())
            }
            _ => self.now(s, Ok(())),
        }
    }

    fn when_worklet(&self, ws: &Scope<'_>, value: Value<'_>) -> JsResult<()> {
        let then = value.as_object().map(|p| p.get_atom("then")).transpose()?.and_then(|t| t.as_object());
        let Some((then, p)) = then.zip(value.as_object()) else {
            self.settle_from_worklet(true, String::new(), String::new());
            return Ok(());
        };
        let (ok, err) = (self.clone(), self.clone());
        let on_ok = ws.function("fulfilled", move |ws, _, _| {
            ok.settle_from_worklet(true, String::new(), String::new());
            Ok(ws.undefined())
        })?;
        let on_err = ws.function("rejected", move |ws, _, a| {
            let (n, m) = Self::extract_err(ws, a.get(0));
            err.settle_from_worklet(false, n, m);
            Ok(ws.undefined())
        })?;
        then.call(Some(p), &[on_ok.value(), on_err.value()])?;
        Ok(())
    }
}

fn ensure_worklet_realm(s: &Scope<'_>, page: &Rc<PageDom>) -> JsResult<Rc<pyro_js::Realm>> {
    let mut slot = page.layout_worklet.borrow_mut();
    if let Some(r) = slot.as_ref() {
        return Ok(r.clone());
    }
    let mut engine_slot = page.layout_worklet_engine.borrow_mut();
    if engine_slot.is_none() {
        *engine_slot = Some(pyro_js::Engine::new_detached()?);
    }
    let engine = engine_slot.as_ref().unwrap();
    let realm = engine.create_realm(RealmOptions {
        name: "layout-worklet".into(),
        global_class: None,
        origin: crate::storage::tuple_origin(s, page),
    })?;
    {
        let ws = realm.scope()?;
        // Define DOMException before evaluating typed_om.js (`const DE = DOMException`).
        let _ = ws.eval(
            "if (typeof globalThis.DOMException !== 'function') { class DOMException extends Error { constructor(m = '', n = 'Error') { super(String(m)); this.name = String(n); } } Object.defineProperty(globalThis, 'DOMException', { value: DOMException, writable: true, configurable: true }); }",
            Some("pyro://internal/layout-worklet-domexception.js"),
            1,
        )?;
        let tom_natives = crate::typed_om::natives(&ws)?;
        let tom_factory = ws.eval(include_str!("typed_om.js"), Some("pyro://internal/typed_om.js"), 1)?;
        let tom_exports = tom_factory
            .as_object()
            .expect("typed_om.js factory")
            .call(None, &[tom_natives.value()])?;
        if let Some(tom_obj) = tom_exports.as_object() {
            for name in [
                "CSSStyleValue", "CSSUnparsedValue", "CSSVariableReferenceValue", "CSSKeywordValue",
                "CSSNumericValue", "CSSUnitValue", "CSSMathValue", "CSSMathSum", "CSSMathProduct",
                "CSSMathNegate", "CSSMathInvert", "CSSMathMin", "CSSMathMax", "CSSMathClamp",
                "CSSNumericArray", "StylePropertyMapReadOnly", "CSSTransformValue", "CSSTransformComponent",
                "CSSTranslate", "CSSRotate", "CSSScale", "CSSSkew", "CSSSkewX", "CSSSkewY",
                "CSSPerspective", "CSSMatrixComponent", "CSSImageValue",
            ] {
                if let Ok(v) = tom_obj.get_atom(name) {
                    let _ = ws.global().set_atom(name, v);
                }
            }
        }
        let init = ws.eval(PRELUDE, Some("pyro://internal/layout-worklet-global.js"), 1)?;
        if let Some(init_fn) = init.as_object() {
            let helper = init_fn.call(None, &[ws.global().value(), tom_exports])?;
            ws.keep_value(LAYOUT_HELPER_KEY, helper);
        }
    }
    let rc = Rc::new(realm);
    *slot = Some(rc.clone());
    Ok(rc)
}

fn evaluate<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    source: &str,
    url: &str,
    credentials: &str,
    referrer_policy: Option<&str>,
    graph: u64,
) -> JsResult<Value<'s>> {
    let deferred = s.deferred()?;
    let promise = deferred.promise.get(s);
    let realm = ensure_worklet_realm(s, page)?;
    realm.set_module_fetcher(
        s.realm()
            .module_fetcher()
            .and_then(|f| f.for_worklet_graph(credentials, referrer_policy, page.layout_worklet_modules.clone(), graph)),
    );
    let ws = realm.scope()?;
    let settle = CrossGroupSettle::new(s, deferred);
    let page_weak = Rc::downgrade(page);
    let invalidate_layout = move || {
        if let Some(p) = page_weak.upgrade() {
            if let Ok(mut l) = p.layout.try_borrow_mut() {
                l.style_mut().invalidate();
            }
        }
    };
    match ws.load_module_graph(source, url) {
        Ok(Some(loading)) => {
            let loaded = loaded_or_threw(&ws, loading)?;
            let url = url.to_owned();
            let inv = invalidate_layout.clone();
            settle.when(s, &ws, loaded, move |ws, _| {
                let res = run_module(ws, &url);
                inv();
                Some(res)
            })?
        }
        Ok(None) => match ws.eval_module(source, url) {
            Ok(evaluation) => settle.when(s, &ws, evaluation, move |_, _| {
                invalidate_layout();
                None
            })?,
            Err(e) => settle.now(s, Err(e.to_value(s)))?,
        },
        Err(e) => settle.now(s, Err(e.to_value(s)))?,
    }
    Ok(promise)
}

fn await_graph<'s>(s: &Scope<'s>, page: &Rc<PageDom>, url: &str) -> JsResult<Value<'s>> {
    let Some(realm) = page.layout_worklet.borrow().clone() else { return Ok(s.null()) };
    let ws = realm.scope()?;
    let Some(loading) = ws.load_registered_module_graph(url)? else { return Ok(s.null()) };
    let deferred = s.deferred()?;
    let promise = deferred.promise.get(s);
    let settle = CrossGroupSettle::new(s, deferred);
    let loaded = loaded_or_threw(&ws, loading)?;
    let url = url.to_owned();
    settle.when(s, &ws, loaded, move |ws, _| Some(run_module(ws, &url)))?;
    Ok(promise)
}

struct PageCustomLayoutHost {
    realm: Rc<pyro_js::Realm>,
    meta_cache: RefCell<FxHashMap<String, (Vec<String>, Vec<String>, bool, bool)>>,
}

impl PageCustomLayoutHost {
    fn get_meta(&self, name: &str) -> Option<(Vec<String>, Vec<String>, bool, bool)> {
        if let Some(cached) = self.meta_cache.borrow().get(name) {
            return Some(cached.clone());
        }
        let ws = self.realm.scope().ok()?;
        let helper = ws.kept_value(LAYOUT_HELPER_KEY)?.as_object()?;
        let get_meta = helper.get_atom("getMeta").ok()?.as_object()?;
        let val = get_meta.call(Some(helper), &[ws.string(name)]).ok()?;
        let arr = val.as_object()?;
        let read_str_arr = |v: Value<'_>| -> Vec<String> {
            let Some(o) = v.as_object() else { return Vec::new() };
            let len = o.get_atom("length").ok().and_then(|l| l.to_number().ok()).unwrap_or(0.0) as u32;
            (0..len)
                .filter_map(|i| o.get_index(i).ok().and_then(|x| x.to_string().ok()))
                .collect()
        };
        let in_props = read_str_arr(arr.get_index(0).ok()?);
        let child_props = read_str_arr(arr.get_index(1).ok()?);
        let child_display_block = arr.get_index(2).ok().map(|v| v.to_bool()).unwrap_or(true);
        let sizing_manual = arr.get_index(3).ok().map(|v| v.to_bool()).unwrap_or(false);
        let meta = (in_props, child_props, child_display_block, sizing_manual);
        self.meta_cache.borrow_mut().insert(name.to_owned(), meta.clone());
        Some(meta)
    }

    fn build_prop_entries<'w>(ws: &Scope<'w>, props: &[(String, CustomLayoutPropValue)]) -> JsResult<Value<'w>> {
        let mut entries = Vec::with_capacity(props.len());
        for (prop_name, prop_val) in props {
            let entry_val = match prop_val {
                CustomLayoutPropValue::Standard(text) => {
                    ws.array(&[ws.string(prop_name), ws.string("standard"), ws.string(text)])?
                }
                CustomLayoutPropValue::Custom(text) => {
                    ws.array(&[ws.string(prop_name), ws.string("custom"), ws.string(text)])?
                }
                CustomLayoutPropValue::Registered(comps) => {
                    let mut comp_vals = Vec::with_capacity(comps.len());
                    for (kind, text) in comps {
                        comp_vals.push(ws.array(&[ws.string(kind), ws.string(text)])?.value());
                    }
                    let arr = ws.array(&comp_vals)?;
                    ws.array(&[ws.string(prop_name), ws.string("registered"), arr.value()])?
                }
            };
            entries.push(entry_val.value());
        }
        ws.array(&entries).map(|a| a.value())
    }
}

impl CustomLayoutHost for PageCustomLayoutHost {
    fn is_registered(&self, name: &str) -> bool {
        self.get_meta(name).is_some()
    }

    fn input_properties(&self, name: &str) -> Vec<String> {
        self.get_meta(name).map(|m| m.0).unwrap_or_default()
    }

    fn child_input_properties(&self, name: &str) -> Vec<String> {
        self.get_meta(name).map(|m| m.1).unwrap_or_default()
    }

    fn layout_options(&self, name: &str) -> (bool, bool) {
        self.get_meta(name).map(|m| (m.2, m.3)).unwrap_or((true, false))
    }

    fn run_intrinsic_sizes(
        &self,
        name: &str,
        container: &CustomLayoutNodeInfo,
        children: &[CustomLayoutChildInfo],
        compute_child_intrinsic: &mut dyn FnMut(usize) -> (f32, f32),
    ) -> Option<(f32, f32)> {
        let ws = self.realm.scope().ok()?;
        let helper = ws.kept_value(LAYOUT_HELPER_KEY)?.as_object()?;
        let start_fn = helper.get_atom("startIntrinsicSizes").ok()?.as_object()?;
        let poll_fn = helper.get_atom("pollFrame").ok()?.as_object()?;
        let resolve_fn = helper.get_atom("resolveReq").ok()?.as_object()?;

        let edges_arr = ws.array(&[
            ws.number(f64::from(container.edges.inline_start)),
            ws.number(f64::from(container.edges.inline_end)),
            ws.number(f64::from(container.edges.block_start)),
            ws.number(f64::from(container.edges.block_end)),
        ]).ok()?;
        let prop_entries = Self::build_prop_entries(&ws, &container.properties).ok()?;
        let mut child_props = Vec::with_capacity(children.len());
        for c in children {
            child_props.push(Self::build_prop_entries(&ws, &c.properties).ok()?);
        }
        let children_arr = ws.array(&child_props).ok()?;

        let frame_id = start_fn
            .call(
                Some(helper),
                &[
                    ws.string(name),
                    edges_arr.value(),
                    prop_entries,
                    children_arr.value(),
                ],
            )
            .ok()
            .and_then(|v| v.to_number().ok())
            .unwrap_or(0.0);
        if frame_id == 0.0 {
            return None;
        }
        let frame_id_val = ws.number(frame_id);

        loop {
            let poll = poll_fn.call(Some(helper), &[frame_id_val]).ok()?.as_object()?;
            let status = poll.get_index(0).ok()?.to_number().ok()? as i32;
            match status {
                0 => {
                    let req_idx = poll.get_index(1).ok()?;
                    let child_idx = poll.get_index(3).ok()?.to_number().ok()? as usize;
                    let (min_s, max_s) = compute_child_intrinsic(child_idx);
                    resolve_fn
                        .call(
                            Some(helper),
                            &[frame_id_val, req_idx, ws.number(f64::from(min_s)), ws.number(f64::from(max_s))],
                        )
                        .ok()?;
                }
                1 => {
                    let ok = poll.get_index(1).ok()?.to_bool();
                    if !ok {
                        return None;
                    }
                    let val = poll.get_index(2).ok()?.as_object()?;
                    let min_s = val.get_index(0).ok()?.to_number().ok()? as f32;
                    let max_s = val.get_index(1).ok()?.to_number().ok()? as f32;
                    return Some((min_s, max_s));
                }
                _ => return None,
            }
        }
    }

    fn run_layout(
        &self,
        name: &str,
        container: &CustomLayoutNodeInfo,
        children: &[CustomLayoutChildInfo],
        layout_child: &mut dyn FnMut(usize, CustomLayoutConstraintsInput) -> CustomChildFragmentResult,
    ) -> Option<CustomLayoutOutput> {
        let ws = self.realm.scope().ok()?;
        let helper = ws.kept_value(LAYOUT_HELPER_KEY)?.as_object()?;
        let start_fn = helper.get_atom("startLayout").ok()?.as_object()?;
        let poll_fn = helper.get_atom("pollFrame").ok()?.as_object()?;
        let resolve_fn = helper.get_atom("resolveReq").ok()?.as_object()?;

        let edges_arr = ws.array(&[
            ws.number(f64::from(container.edges.inline_start)),
            ws.number(f64::from(container.edges.inline_end)),
            ws.number(f64::from(container.edges.block_start)),
            ws.number(f64::from(container.edges.block_end)),
        ]).ok()?;

        fn opt_num<'w>(ws: &Scope<'w>, v: Option<f32>) -> Value<'w> {
            v.map_or_else(|| ws.null(), |n| ws.number(f64::from(n)))
        }
        let c = &container.constraints;
        let constraints_arr = ws.array(&[
            opt_num(&ws, c.available_inline_size),
            opt_num(&ws, c.available_block_size),
            opt_num(&ws, c.fixed_inline_size),
            opt_num(&ws, c.fixed_block_size),
            opt_num(&ws, c.percentage_inline_size),
            opt_num(&ws, c.percentage_block_size),
            ws.number(c.data_id.unwrap_or(0) as f64),
        ]).ok()?;

        let prop_entries = Self::build_prop_entries(&ws, &container.properties).ok()?;
        let mut child_props = Vec::with_capacity(children.len());
        for ch in children {
            child_props.push(Self::build_prop_entries(&ws, &ch.properties).ok()?);
        }
        let children_arr = ws.array(&child_props).ok()?;

        let frame_id = start_fn
            .call(
                Some(helper),
                &[
                    ws.string(name),
                    edges_arr.value(),
                    constraints_arr.value(),
                    prop_entries,
                    children_arr.value(),
                ],
            )
            .ok()
            .and_then(|v| v.to_number().ok())
            .unwrap_or(0.0);
        if frame_id == 0.0 {
            return None;
        }
        let frame_id_val = ws.number(frame_id);

        let val = loop {
            let poll = poll_fn.call(Some(helper), &[frame_id_val]).ok()?.as_object()?;
            let status = poll.get_index(0).ok()?.to_number().ok()? as i32;
            match status {
                0 => {
                    let req_idx = poll.get_index(1).ok()?;
                    let child_idx = poll.get_index(3).ok()?.to_number().ok()? as usize;
                    let opt = |i: u32| -> Option<f32> {
                        let v = poll.get_index(i).ok()?;
                        if v.is_null() || v.is_undefined() { None } else { v.to_number().ok().map(|n| n as f32) }
                    };
                    let data_id_raw = poll.get_index(10).ok().and_then(|v| v.to_number().ok()).unwrap_or(0.0) as u64;
                    let res = layout_child(
                        child_idx,
                        CustomLayoutConstraintsInput {
                            available_inline_size: opt(4),
                            available_block_size: opt(5),
                            fixed_inline_size: opt(6),
                            fixed_block_size: opt(7),
                            percentage_inline_size: opt(8),
                            percentage_block_size: opt(9),
                            data_id: (data_id_raw != 0).then_some(data_id_raw),
                        },
                    );
                    let baseline_val = res.baseline.map_or_else(|| ws.null(), |b| ws.number(f64::from(b)));
                    resolve_fn
                        .call(
                            Some(helper),
                            &[
                                frame_id_val,
                                req_idx,
                                ws.number(f64::from(res.inline_size)),
                                ws.number(f64::from(res.block_size)),
                                baseline_val,
                                ws.number(res.data_id.unwrap_or(0) as f64),
                            ],
                        )
                        .ok()?;
                }
                1 => {
                    let ok = poll.get_index(1).ok()?.to_bool();
                    if !ok {
                        return None;
                    }
                    break poll.get_index(2).ok()?.as_object()?;
                }
                _ => return None,
            }
        };
        let auto_block_size = {
            let v = val.get_index(0).ok()?;
            if v.is_null() || v.is_undefined() { None } else { Some(v.to_number().ok()? as f32) }
        };
        let baseline = {
            let v = val.get_index(1).ok()?;
            if v.is_null() || v.is_undefined() { None } else { Some(v.to_number().ok()? as f32) }
        };
        let data_id_raw = val.get_index(2).ok().and_then(|v| v.to_number().ok()).unwrap_or(0.0) as u64;
        let frags_arr = val.get_index(3).ok()?.as_object()?;
        let len = frags_arr.get_atom("length").ok().and_then(|v| v.to_number().ok()).unwrap_or(0.0) as u32;
        let mut child_fragments = Vec::with_capacity(len as usize);
        for i in 0..len {
            let f = frags_arr.get_index(i).ok()?.as_object()?;
            let child_index = f.get_index(0).ok()?.to_number().ok()? as usize;
            let inline_offset = f.get_index(1).ok()?.to_number().ok()? as f32;
            let block_offset = f.get_index(2).ok()?.to_number().ok()? as f32;
            let opt = |idx: u32| -> Option<f32> {
                let v = f.get_index(idx).ok()?;
                if v.is_null() || v.is_undefined() { None } else { v.to_number().ok().map(|n| n as f32) }
            };
            let c_data_raw = f.get_index(9).ok().and_then(|v| v.to_number().ok()).unwrap_or(0.0) as u64;
            child_fragments.push(CustomChildFragmentPlacement {
                child_index,
                inline_offset,
                block_offset,
                constraints: CustomLayoutConstraintsInput {
                    available_inline_size: opt(3),
                    available_block_size: opt(4),
                    fixed_inline_size: opt(5),
                    fixed_block_size: opt(6),
                    percentage_inline_size: opt(7),
                    percentage_block_size: opt(8),
                    data_id: (c_data_raw != 0).then_some(c_data_raw),
                },
            });
        }

        Some(CustomLayoutOutput {
            auto_block_size,
            baseline,
            data_id: (data_id_raw != 0).then_some(data_id_raw),
            child_fragments,
        })
    }
}

/// Installs this page's `layoutWorklet` host in Blitz's thread-local slot if a layout worklet exists.
pub(crate) fn install_active_host(page: &PageDom) {
    if let Some(realm) = page.layout_worklet.borrow().clone() {
        pyro_dom::custom_layout::set_custom_layout_host(Some(Rc::new(PageCustomLayoutHost {
            realm,
            meta_cache: RefCell::new(FxHashMap::default()),
        })));
    }
}
