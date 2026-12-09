//! CSS Animation Worklet API: `CSS.animationWorklet`, `AnimationWorkletGlobalScope`,
//! `registerAnimator`, `WorkletAnimationEffect`, `WorkletGroupEffect`, and animator
//! instance lifecycle for `WorkletAnimation`.

use std::rc::Rc;

use pyro_js::{JsResult, Object, RealmOptions, Scope, Value};

use crate::page::PageDom;
use crate::paint_worklet::{loaded_or_threw, run_module, Settle};

const ANIMATION_HELPER_KEY: &str = "__lpAnimationWorkletHelper";

const PRELUDE: &str = r#"(function (global) {
  'use strict';
  const definitions = new Map();
  const instances = new Map();
  let nextInstanceId = 1;
  const TypeErrorC = TypeError;
  const illegalToken = Symbol('AnimationWorklet');

  if (typeof global.DOMException !== 'function') {
    class DOMException extends Error {
      constructor(message = '', name = 'Error') {
        super(String(message));
        this.name = String(name);
      }
    }
    Object.defineProperty(global, 'DOMException', { value: DOMException, writable: true, configurable: true });
  }

  const isConstructor = (f) => {
    if (typeof f !== 'function') return false;
    try { Reflect.construct(String, [], f); return true; } catch { return false; }
  };

  function computeEffectTiming(t, localTime) {
    const duration = t.duration === 'auto' ? 0 : Math.max(0, Number(t.duration) || 0);
    const iterations = Number.isFinite(t.iterations) ? Math.max(0, t.iterations) : t.iterations;
    const activeDuration = (duration === 0 || iterations === 0) ? 0 : duration * iterations;
    const delay = Number(t.delay) || 0;
    const endDelay = Number(t.endDelay) || 0;
    const endTime = Math.max(delay + activeDuration + endDelay, 0);
    const fill = t.fill === 'auto' ? 'none' : (t.fill || 'none');

    if (localTime === null || localTime === undefined) {
      return {
        delay,
        endDelay,
        fill,
        iterationStart: t.iterationStart ?? 0,
        iterations,
        duration: t.duration === 'auto' ? 'auto' : duration,
        direction: t.direction || 'normal',
        easing: t.easing || 'linear',
        endTime,
        activeDuration,
        localTime: null,
        progress: null,
        currentIteration: null,
      };
    }

    const beforeActive = Math.max(Math.min(delay, endTime), 0);
    const activeAfter = Math.max(Math.min(delay + activeDuration, endTime), 0);
    let phase;
    if (localTime < beforeActive || localTime === beforeActive && false) {
      phase = 'before';
    } else if (localTime >= activeAfter) {
      phase = 'after';
    } else {
      phase = 'active';
    }

    let activeTime = null;
    if (phase === 'before') {
      if (fill === 'backwards' || fill === 'both') {
        activeTime = Math.max(localTime - delay, 0);
      }
    } else if (phase === 'active') {
      activeTime = localTime - delay;
    } else {
      if (fill === 'forwards' || fill === 'both') {
        activeTime = Math.max(Math.min(localTime - delay, activeDuration), 0);
      }
    }

    let progress = null;
    let currentIteration = null;
    if (activeTime !== null) {
      let overallProgress;
      if (activeDuration === 0) {
        overallProgress = phase === 'before' ? 0 : iterations;
      } else {
        overallProgress = activeTime / duration;
      }
      overallProgress += (t.iterationStart ?? 0);

      let simpleIterationProgress = overallProgress % 1;
      if (simpleIterationProgress === 0 && activeTime === activeDuration && activeDuration !== 0 && phase === 'after') {
        simpleIterationProgress = 1;
      }
      if (phase === 'after' && activeDuration === 0) {
        simpleIterationProgress = (iterations + (t.iterationStart ?? 0)) % 1;
        if (simpleIterationProgress === 0 && iterations > 0) simpleIterationProgress = 1;
      }

      if (iterations === Infinity) {
        currentIteration = Math.floor(overallProgress);
      } else if (simpleIterationProgress === 1 && overallProgress > 0) {
        currentIteration = Math.max(0, Math.ceil(overallProgress) - 1);
      } else {
        currentIteration = Math.floor(overallProgress);
      }

      const dir = t.direction || 'normal';
      let reversed = false;
      if (dir === 'reverse') reversed = true;
      else if (dir === 'alternate') reversed = (currentIteration % 2) === 1;
      else if (dir === 'alternate-reverse') reversed = (currentIteration % 2) === 0;

      progress = reversed ? 1 - simpleIterationProgress : simpleIterationProgress;
    }

    return {
      delay,
      endDelay,
      fill,
      iterationStart: t.iterationStart ?? 0,
      iterations,
      duration: t.duration === 'auto' ? 'auto' : duration,
      direction: t.direction || 'normal',
      easing: t.easing || 'linear',
      endTime,
      activeDuration,
      localTime,
      progress,
      currentIteration,
    };
  }

  class WorkletAnimationEffect {
    #timing;
    #localTime;
    constructor(token, timing, localTime) {
      if (token !== illegalToken) throw new TypeErrorC('Illegal constructor');
      this.#timing = timing;
      this.#localTime = localTime;
    }
    get localTime() { return this.#localTime; }
    set localTime(v) {
      if (v === null || v === undefined) {
        this.#localTime = null;
      } else {
        const n = Number(v);
        if (Number.isFinite(n)) this.#localTime = n;
      }
    }
    getTiming() {
      const t = this.#timing;
      return {
        delay: t.delay,
        endDelay: t.endDelay,
        fill: t.fill,
        iterationStart: t.iterationStart,
        iterations: t.iterations,
        duration: t.duration,
        direction: t.direction,
        easing: t.easing,
      };
    }
    getComputedTiming() {
      return computeEffectTiming(this.#timing, this.#localTime);
    }
    _updateTiming(timing) {
      this.#timing = timing;
    }
  }

  class WorkletGroupEffect {
    #children;
    constructor(token, children) {
      if (token !== illegalToken) throw new TypeErrorC('Illegal constructor');
      this.#children = children;
    }
    getChildren() {
      return this.#children.slice();
    }
  }

  Object.defineProperty(global, 'WorkletAnimationEffect', { value: WorkletAnimationEffect, writable: true, configurable: true });
  Object.defineProperty(global, 'WorkletGroupEffect', { value: WorkletGroupEffect, writable: true, configurable: true });

  Object.defineProperty(global, 'registerAnimator', {
    value: function registerAnimator(name, animatorCtor) {
      if (arguments.length < 2) {
        throw new TypeErrorC(`Failed to execute 'registerAnimator' on 'AnimationWorkletGlobalScope': 2 arguments required, but only ${arguments.length} present.`);
      }
      name = String(name);
      if (name === '') {
        throw new TypeErrorC("Failed to execute 'registerAnimator' on 'AnimationWorkletGlobalScope': The empty string is not a valid name.");
      }
      if (definitions.has(name)) {
        throw new global.DOMException(`An animator with name:'${name}' is already registered.`, 'InvalidModificationError');
      }
      if (!isConstructor(animatorCtor)) {
        throw new TypeErrorC("Failed to execute 'registerAnimator' on 'AnimationWorkletGlobalScope': The provided callback is not a constructor.");
      }
      const prototype = animatorCtor.prototype;
      if (prototype === null || (typeof prototype !== 'object' && typeof prototype !== 'function')) {
        throw new TypeErrorC("Failed to execute 'registerAnimator' on 'AnimationWorkletGlobalScope': The 'prototype' object on the class does not exist.");
      }
      if (typeof prototype.animate !== 'function') {
        throw new TypeErrorC("Failed to execute 'registerAnimator' on 'AnimationWorkletGlobalScope': The 'animate' function on the prototype does not exist.");
      }
      definitions.set(name, {
        ctor: animatorCtor,
        animateFn: prototype.animate,
        stateFn: typeof prototype.state === 'function' ? prototype.state : null,
      });
    },
    writable: true,
    configurable: true,
  });

  function createInstance(name, optionsJson) {
    const def = definitions.get(String(name));
    if (!def) return 0;
    const options = optionsJson ? JSON.parse(optionsJson) : undefined;
    const instance = new def.ctor(options);
    const id = nextInstanceId++;
    instances.set(id, { instance, def, effects: null });
    return id;
  }

  return {
    tickInstance(id, name, optionsJson, currentTime, timingsJson) {
      let entry = id > 0 ? instances.get(id) : null;
      if (!entry) {
        id = createInstance(name, optionsJson);
        if (id === 0) return null;
        entry = instances.get(id);
      }
      const timings = JSON.parse(timingsJson);
      if (!entry.effects || entry.effects.length !== timings.length) {
        entry.effects = timings.map((t, i) => {
          const prev = entry.effects && entry.effects[i] ? entry.effects[i].localTime : null;
          return new WorkletAnimationEffect(illegalToken, t, prev);
        });
      } else {
        for (let i = 0; i < timings.length; i++) {
          entry.effects[i]._updateTiming(timings[i]);
        }
      }
      const effectArg = entry.effects.length === 1
        ? entry.effects[0]
        : new WorkletGroupEffect(illegalToken, entry.effects);
      try {
        entry.def.animateFn.call(entry.instance, currentTime, effectArg);
      } catch (e) {
        // Ignore animator exceptions during frame tick so other animations continue.
      }
      const localTimes = entry.effects.map(e => e.localTime);
      return [id, JSON.stringify(localTimes)];
    },
    destroyInstance(id) {
      instances.delete(id);
    },
    hasAnimator(name) {
      return definitions.has(String(name));
    },
  };
});"#;

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    let active = s.function("active", |s, _, _| {
        Ok(s.boolean(crate::target::page_of(s)?.is_fully_active()))
    })?;
    native.set_atom("active", active.value())?;
    let eval = s.function("evaluate", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let source = a.get(0).to_string()?;
        let url = a.get(1).to_string()?;
        let credentials = a.get(2).to_string()?;
        let graph = a.get(3).to_number()? as u64;
        let referrer_policy = a
            .get(4)
            .as_object()
            .and_then(|r| r.get_atom("referrerPolicy").ok())
            .and_then(|v| v.as_string())
            .filter(|v| !v.is_empty());
        evaluate(s, &page, &source, &url, &credentials, referrer_policy.as_deref(), graph)
    })?;
    native.set_atom("evaluate", eval.value())?;
    let state = s.function("moduleState", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let url = a.get(0).to_string()?;
        let state = match page.animation_worklet_modules.borrow().get(&url) {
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
        let graph = page
            .animation_worklet_modules
            .borrow()
            .get(&url)
            .map_or(-1.0, |m| m.graph as f64);
        Ok(s.number(graph))
    })?;
    native.set_atom("moduleGraph", module_graph.value())?;
    let await_graph_fn = s.function("awaitGraph", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let url = a.get(0).to_string()?;
        await_graph(s, &page, &url)
    })?;
    native.set_atom("awaitGraph", await_graph_fn.value())?;
    let module_fetch = crate::fetch::internal_fetch(s, pyro_net::csp::RequestDest::Script)?;
    native.set_atom("fetch", module_fetch.value())?;
    Ok(native)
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
    let realm = {
        let mut slot = page.animation_worklet.borrow_mut();
        if slot.is_none() {
            let realm = pyro_js::Engine::create_realm_in_current_thread(RealmOptions {
                name: "animation-worklet".into(),
                global_class: None,
                origin: crate::storage::tuple_origin(s, page),
            })?;
            {
                let ws = realm.scope()?;
                let init = ws.eval(PRELUDE, Some("pyro://internal/animation-worklet-global.js"), 1)?;
                if let Some(init_fn) = init.as_object() {
                    let helper = init_fn.call(None, &[ws.global().value()])?;
                    ws.keep_value(ANIMATION_HELPER_KEY, helper);
                }
            }
            *slot = Some(Rc::new(realm));
        }
        slot.as_ref().expect("animation worklet realm").clone()
    };
    realm.set_module_fetcher(
        s.realm()
            .module_fetcher()
            .and_then(|f| f.for_worklet_graph(credentials, referrer_policy, page.animation_worklet_modules.clone(), graph)),
    );
    let ws = realm.scope()?;
    let settle = Settle::new(s, deferred);
    match ws.load_module_graph(source, url) {
        Ok(Some(loading)) => {
            let loaded = loaded_or_threw(&ws, loading)?;
            let url = url.to_owned();
            settle.when(s, &ws, loaded, move |ws, _| Some(run_module(ws, &url)))?;
        }
        Ok(None) => match ws.eval_module(source, url) {
            Ok(evaluation) => settle.when(s, &ws, evaluation, |_, _| None)?,
            Err(e) => settle.now(s, Err(e.to_value(s)))?,
        },
        Err(e) => settle.now(s, Err(e.to_value(s)))?,
    }
    Ok(promise)
}

fn await_graph<'s>(s: &Scope<'s>, page: &Rc<PageDom>, url: &str) -> JsResult<Value<'s>> {
    let Some(realm) = page.animation_worklet.borrow().clone() else {
        return Ok(s.null());
    };
    let ws = realm.scope()?;
    let Some(loading) = ws.load_registered_module_graph(url)? else {
        return Ok(s.null());
    };
    let deferred = s.deferred()?;
    let promise = deferred.promise.get(s);
    let settle = Settle::new(s, deferred);
    let loaded = loaded_or_threw(&ws, loading)?;
    let url = url.to_owned();
    settle.when(s, &ws, loaded, move |ws, _| Some(run_module(ws, &url)))?;
    Ok(promise)
}

/// `CSS.animationWorklet`: the realm's animation `Worklet` in a secure context, else none.
pub(crate) fn animation_worklet<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Option<Value<'s>>> {
    if !crate::secure_context::secure(s, page) {
        return Ok(None);
    }
    let factory = crate::paint_worklet::MODULE
        .module(s, page)?
        .get("animationWorklet")?;
    let factory = factory.as_object().expect("paint_worklet.js animationWorklet");
    let backend = natives(s)?;
    factory.call(None, &[backend.value()]).map(Some)
}

/// Ticks a `WorkletAnimation` animator instance in `AnimationWorkletGlobalScope`,
/// returning `[newInstanceId, localTimesJson]` or `null` if the animator is not registered.
pub(crate) fn tick_instance<'s>(
    s: &Scope<'s>,
    page: &Rc<PageDom>,
    id: u64,
    name: &str,
    options_json: &str,
    current_time: f64,
    timings_json: &str,
) -> JsResult<Value<'s>> {
    let Some(realm) = page.animation_worklet.borrow().clone() else {
        return Ok(s.null());
    };
    let ws = realm.scope()?;
    let Some(helper) = ws.kept_value(ANIMATION_HELPER_KEY).and_then(|v| v.as_object()) else {
        return Ok(s.null());
    };
    let Ok(tick_fn) = helper.get_atom("tickInstance") else {
        return Ok(s.null());
    };
    let Some(tick_fn) = tick_fn.as_object() else {
        return Ok(s.null());
    };
    let res = tick_fn.call(
        Some(helper),
        &[
            ws.number(id as f64),
            ws.string(name),
            ws.string(options_json),
            ws.number(current_time),
            ws.string(timings_json),
        ],
    )?;
    let Some(arr) = res.as_object() else {
        return Ok(s.null());
    };
    let new_id = arr.get_index(0)?.to_number()?;
    let local_times_json = arr.get_index(1)?.to_string()?;
    Ok(s.array(&[s.number(new_id), s.string(&local_times_json)])?.value())
}

/// Destroys an animator instance in `AnimationWorkletGlobalScope`.
pub(crate) fn destroy_instance(page: &Rc<PageDom>, id: u64) {
    if id == 0 {
        return;
    }
    let Some(realm) = page.animation_worklet.borrow().clone() else {
        return;
    };
    let Ok(ws) = realm.scope() else { return };
    let Some(helper) = ws.kept_value(ANIMATION_HELPER_KEY).and_then(|v| v.as_object()) else {
        return;
    };
    if let Ok(destroy_fn) = helper.get_atom("destroyInstance") {
        if let Some(destroy_fn) = destroy_fn.as_object() {
            let _ = destroy_fn.call(Some(helper), &[ws.number(id as f64)]);
        }
    }
}

/// Returns whether `name` has been registered via `registerAnimator` in `AnimationWorkletGlobalScope`.
pub(crate) fn has_animator(page: &Rc<PageDom>, name: &str) -> bool {
    let Some(realm) = page.animation_worklet.borrow().clone() else { return false };
    let Ok(ws) = realm.scope() else { return false };
    let Some(helper) = ws.kept_value(ANIMATION_HELPER_KEY).and_then(|v| v.as_object()) else { return false };
    let Ok(has_fn) = helper.get_atom("hasAnimator") else { return false };
    let Some(f) = has_fn.as_object() else { return false };
    f.call(Some(helper), &[ws.string(name)]).is_ok_and(|v| v.to_bool())
}
