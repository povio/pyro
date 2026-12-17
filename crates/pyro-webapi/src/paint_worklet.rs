//! CSS Painting API: `CSS.paintWorklet` and `Worklet` (made in JS, paint_worklet.js), and the page's
//! paint worklet global: a realm of its own (no window, no DOM: the JS built-ins, `registerPaint`
//! and `devicePixelRatio`), made on the first `addModule()`, where each module is evaluated as a
//! module script. `registerPaint` validates and records a paint definition as the spec's
//! "registerPaint(name, paintCtor)" steps do. pyro does not draw `paint()` images (the style engine
//! parses them; blitz-paint leaves them empty), so a registered painter is never invoked.
//! `[SecureContext]` (`crate::secure_context`).

use std::cell::RefCell;
use std::rc::Rc;

use pyro_js::{JsResult, Object, Persistent, RealmOptions, Scope, Value};

use crate::lazy_module::LazyModule;
use crate::page::PageDom;

#[derive(Clone, Debug)]
pub(crate) struct DocumentPaintDef {
    input_properties: Vec<String>,
    input_arguments: Vec<String>,
    alpha: bool,
    invalid: bool,
}

pub(crate) static MODULE: LazyModule = LazyModule {
    key: "lpPaintWorklet",
    source: include_str!("paint_worklet.js"),
    url: "pyro://internal/paint_worklet.js",
    natives: Some(natives),
};

/// The worklet global's own members: `registerPaint` (validated, recorded), `devicePixelRatio`,
/// `PaintSize`, and internal helpers for invoking registered painters during rendering.
const PRELUDE: &str = r#"(function (global, getDpr, registerDocDef) {
  'use strict';
  const definitions = new Map();
  const TypeErrorC = TypeError;
  const illegalToken = Symbol('PaintSize');
  // The worklet global has a lightweight DOMException so Typed OM and Canvas2D helpers work.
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
      throw new TypeErrorC(`Failed to execute 'registerPaint' on 'PaintWorkletGlobalScope': The '${what}' property is not iterable.`);
    }
    return Array.from(value, String);
  };
  const isConstructor = (f) => {
    if (typeof f !== 'function') return false;
    try { Reflect.construct(String, [], f); return true; } catch { return false; }
  };
  class PaintSize {
    #w; #h;
    constructor(token, w, h) {
      if (token !== illegalToken) throw new TypeErrorC('Illegal constructor');
      this.#w = w;
      this.#h = h;
    }
    get width() { return this.#w; }
    get height() { return this.#h; }
  }
  Object.defineProperty(global, 'PaintSize', { value: PaintSize, writable: true, configurable: true });
  Object.defineProperty(global, 'registerPaint', {
    value: function registerPaint(name, paintCtor) {
      if (arguments.length < 2) throw new TypeErrorC(`Failed to execute 'registerPaint' on 'PaintWorkletGlobalScope': 2 arguments required, but only ${arguments.length} present.`);
      name = String(name);
      if (name === '') throw new TypeErrorC("Failed to execute 'registerPaint' on 'PaintWorkletGlobalScope': The empty string is not a valid name.");
      if (definitions.has(name)) {
        throw new global.DOMException(`A class with name:'${name}' is already registered.`, 'InvalidModificationError');
      }
      if (typeof paintCtor !== 'function') throw new TypeErrorC("Failed to execute 'registerPaint' on 'PaintWorkletGlobalScope': The provided callback is not a function.");
      const inputProperties = toSequence(paintCtor.inputProperties, 'inputProperties');
      const inputArguments = toSequence(paintCtor.inputArguments, 'inputArguments');
      const contextOptions = paintCtor.contextOptions;
      if (contextOptions !== undefined && contextOptions !== null && typeof contextOptions !== 'object' && typeof contextOptions !== 'function') {
        throw new TypeErrorC("Failed to execute 'registerPaint' on 'PaintWorkletGlobalScope': The 'contextOptions' property is not an object.");
      }
      const alpha = contextOptions == null || contextOptions.alpha === undefined ? true : !!contextOptions.alpha;
      if (!isConstructor(paintCtor)) throw new TypeErrorC("Failed to execute 'registerPaint' on 'PaintWorkletGlobalScope': The provided callback is not a constructor.");
      const prototype = paintCtor.prototype;
      if (prototype === null || (typeof prototype !== 'object' && typeof prototype !== 'function')) {
        throw new TypeErrorC("Failed to execute 'registerPaint' on 'PaintWorkletGlobalScope': The 'prototype' object on the class does not exist.");
      }
      if (typeof prototype.paint !== 'function') {
        throw new TypeErrorC("Failed to execute 'registerPaint' on 'PaintWorkletGlobalScope': The 'paint' function on the prototype does not exist.");
      }
      if (!registerDocDef(name, inputProperties, inputArguments, alpha)) {
        throw new global.DOMException(`A class with name:'${name}' was already registered with different options.`, 'InvalidModificationError');
      }
      definitions.set(name, { paintCtor, inputProperties, inputArguments, alpha, paintFn: prototype.paint, instance: undefined, invalid: false });
    },
    writable: true, configurable: true,
  });
  Object.defineProperty(global, 'devicePixelRatio', { get() { return getDpr(); }, configurable: true, enumerable: true });
  return {
    listDefinitions() {
      const out = [];
      for (const [name, def] of definitions) {
        out.push([name, def.inputProperties, def.alpha]);
      }
      return out;
    },
    invoke(name, ctx, w, h, styleMap, args) {
      const def = definitions.get(name);
      if (!def || def.invalid) return false;
      if (def.instance === undefined) {
        try {
          def.instance = new def.paintCtor();
        } catch {
          def.invalid = true;
          return false;
        }
      }
      try {
        const size = new PaintSize(illegalToken, w, h);
        def.paintFn.call(def.instance, ctx, size, styleMap, args);
        return true;
      } catch {
        return false;
      }
    },
  };
})"#;

const PAINT_HELPER_KEY: &str = "__lpPaintWorkletHelper";

fn natives<'s>(s: &Scope<'s>) -> JsResult<Object<'s>> {
    let native = s.object();
    let active = s.function("active", |s, _, _| Ok(s.boolean(crate::target::page_of(s)?.is_fully_active())))?;
    native.set_atom("active", active.value())?;
    let evaluate = s.function("evaluate", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let source = a.get(0).to_string()?;
        let url = a.get(1).to_string()?;
        let credentials = a.get(2).to_string()?;
        let graph = a.get(3).to_number()? as u64;
        let referrer_policy = s.unwrap::<crate::response::Response>(a.get(4)).and_then(|r| r.raw_header("referrer-policy"));
        evaluate(s, &page, &source, &url, &credentials, referrer_policy.as_deref(), graph)
    })?;
    native.set_atom("evaluate", evaluate.value())?;
    // moduleState(url) -> 'fetched' | 'fetching' | 'none': the URL in the worklet's module map.
    let state = s.function("moduleState", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let url = a.get(0).to_string()?;
        let state = match page.paint_worklet_modules.borrow().get(&url) {
            Some(m) if m.fetched => "fetched",
            Some(_) => "fetching",
            None => "none",
        };
        Ok(s.string(state))
    })?;
    native.set_atom("moduleState", state.value())?;
    // moduleGraph(url) -> the id of the graph that fetched the URL (evaluate's `graph`), or -1.
    let module_graph = s.function("moduleGraph", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let url = a.get(0).to_string()?;
        let graph = page.paint_worklet_modules.borrow().get(&url).map_or(-1.0, |m| m.graph as f64);
        Ok(s.number(graph))
    })?;
    native.set_atom("moduleGraph", module_graph.value())?;
    // awaitGraph(url) -> promise of the graph of a module in the worklet's module map, or null when
    // this engine cannot wait for one.
    let await_graph_fn = s.function("awaitGraph", |s, _, a| {
        let page = crate::target::page_of(s)?;
        let url = a.get(0).to_string()?;
        await_graph(s, &page, &url)
    })?;
    native.set_atom("awaitGraph", await_graph_fn.value())?;
    // fetch(url, init) -> fetch() of the worklet's module: a "paintworklet" request (CSP's
    // script-src-elem, not connect-src).
    let module_fetch = crate::fetch::internal_fetch(s, pyro_net::csp::RequestDest::PaintWorklet)?;
    native.set_atom("fetch", module_fetch.value())?;
    Ok(native)
}

fn read_str_seq(val: &Value<'_>) -> Vec<String> {
    let mut out = Vec::new();
    let Some(arr) = val.as_object() else { return out };
    let len = arr.get_atom("length").ok().and_then(|v| v.to_number().ok()).unwrap_or(0.0) as u32;
    for i in 0..len {
        if let Ok(s) = arr.get_index(i).and_then(|v| v.to_string()) {
            out.push(s);
        }
    }
    out
}

fn ensure_worklet_realm(
    s: &Scope<'_>,
    page: &Rc<PageDom>,
    second: bool,
) -> JsResult<Rc<pyro_js::Realm>> {
    let cell = if second { &page.paint_worklet_second } else { &page.paint_worklet };
    let mut slot = cell.borrow_mut();
    if let Some(realm) = slot.as_ref() {
        return Ok(realm.clone());
    }
    let realm = pyro_js::Engine::create_realm_in_current_thread(RealmOptions {
        name: "paint-worklet".into(),
        global_class: None,
        origin: crate::storage::tuple_origin(s, page),
    })?;
    {
        let ws = realm.scope()?;
        let page_for_dpr = Rc::downgrade(page);
        let get_dpr = ws.function("getDpr", move |ws, _, _| {
            let dpr = page_for_dpr
                .upgrade()
                .and_then(|p| p.try_layout().map(|l| l.viewport().device_scale_factor))
                .unwrap_or(1.0);
            Ok(ws.number(dpr))
        })?;
        let page_for_defs = Rc::downgrade(page);
        let register_doc_def = ws.function("registerDocDef", move |ws, _, a| {
            let Some(page) = page_for_defs.upgrade() else { return Ok(ws.boolean(true)) };
            let name = a.get(0).to_string()?;
            let input_properties = read_str_seq(&a.get(1));
            let input_arguments = read_str_seq(&a.get(2));
            let alpha = a.get(3).to_bool();
            let mut defs = page.paint_worklet_defs.borrow_mut();
            let ok = match defs.get_mut(&name) {
                None => {
                    defs.insert(
                        name,
                        DocumentPaintDef {
                            input_properties,
                            input_arguments,
                            alpha,
                            invalid: false,
                        },
                    );
                    true
                }
                Some(existing) if existing.invalid => true,
                Some(existing) => {
                    if existing.input_properties == input_properties
                        && existing.input_arguments == input_arguments
                        && existing.alpha == alpha
                    {
                        true
                    } else {
                        existing.invalid = true;
                        false
                    }
                }
            };
            Ok(ws.boolean(ok))
        })?;
        let init = ws.eval(PRELUDE, Some("pyro://internal/paint-worklet-global.js"), 1)?;
        if let Some(init_fn) = init.as_object() {
            let helper = init_fn.call(None, &[ws.global().value(), get_dpr.value(), register_doc_def.value()])?;
            ws.keep_value(PAINT_HELPER_KEY, helper);
        }
        // Expose Path2D / DOMMatrix / DOMPoint and CSS Typed OM value classes on the worklet global.
        if let Ok(c2d) = crate::canvas::MODULE.module(&ws, page) {
            for name in ["DOMMatrix", "DOMMatrixReadOnly", "DOMPoint", "DOMPointReadOnly", "Path2D", "CanvasGradient", "CanvasPattern"] {
                if let Ok(v) = c2d.get(name) {
                    let _ = ws.global().set_atom(name, v);
                }
            }
        }
        if let Ok(tom) = crate::typed_om::MODULE.module(&ws, page) {
            for name in [
                "CSSStyleValue", "CSSUnparsedValue", "CSSVariableReferenceValue", "CSSKeywordValue",
                "CSSNumericValue", "CSSUnitValue", "CSSMathValue", "CSSMathSum", "CSSMathProduct",
                "CSSMathNegate", "CSSMathInvert", "CSSMathMin", "CSSMathMax", "CSSMathClamp",
                "CSSNumericArray", "StylePropertyMapReadOnly", "CSSTransformValue", "CSSTransformComponent",
                "CSSTranslate", "CSSRotate", "CSSScale", "CSSSkew", "CSSSkewX", "CSSSkewY",
                "CSSPerspective", "CSSMatrixComponent", "CSSImageValue",
            ] {
                if let Ok(v) = tom.get(name) {
                    let _ = ws.global().set_atom(name, v);
                }
            }
        }
    }
    let realm = Rc::new(realm);
    *slot = Some(realm.clone());
    Ok(realm)
}

fn eval_in_worklet_realm<'w>(ws: &Scope<'w>, source: &str, url: &str) -> JsResult<Value<'w>> {
    match ws.load_module_graph(source, url)? {
        Some(loading) => {
            let loaded = loaded_or_threw(ws, loading)?;
            let d = Rc::new(ws.deferred()?);
            let promise = d.promise.get(ws);
            let (ok_d, err_d) = (d.clone(), d.clone());
            let url = url.to_owned();
            let on_ok = ws.function("loaded", move |ws, _, _| {
                match run_module(ws, &url) {
                    Ok(after) => {
                        let then = after.as_object().and_then(|p| p.get_atom("then").ok()).and_then(|t| t.as_object());
                        if let (Some(then), Some(p)) = (then, after.as_object()) {
                            let (ok2, err2) = (ok_d.clone(), ok_d.clone());
                            let f = ws.function("ok", move |ws, _, a| { let _ = ok2.resolve(ws, a.get(0)); Ok(ws.undefined()) })?;
                            let r = ws.function("err", move |ws, _, a| { let _ = err2.reject(ws, a.get(0)); Ok(ws.undefined()) })?;
                            then.call(Some(p), &[f.value(), r.value()])?;
                        } else {
                            let _ = ok_d.resolve(ws, after);
                        }
                    }
                    Err(e) => {
                        let _ = ok_d.reject(ws, e.to_value(ws));
                    }
                }
                Ok(ws.undefined())
            })?;
            let on_err = ws.function("failed", move |ws, _, a| {
                let _ = err_d.reject(ws, a.get(0));
                Ok(ws.undefined())
            })?;
            if let Some(p) = loaded.as_object() {
                if let Ok(then) = p.get_atom("then") {
                    if let Some(then_fn) = then.as_object() {
                        then_fn.call(Some(p), &[on_ok.value(), on_err.value()])?;
                        return Ok(promise);
                    }
                }
            }
            let _ = d.resolve(ws, loaded);
            Ok(promise)
        }
        None => ws.eval_module(source, url),
    }
}

/// Evaluates `source` (from `url`) as a module in the page's paint worklet globals (at least two per
/// CSS Painting API 1 §4.2, made on first use), its imports fetched with the graph's `credentials`
/// mode and recorded as graph `graph`'s.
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
    let realm = ensure_worklet_realm(s, page, false)?;
    let realm2 = ensure_worklet_realm(s, page, true)?;
    let fetcher = s
        .realm()
        .module_fetcher()
        .and_then(|f| f.for_worklet_graph(credentials, referrer_policy, page.paint_worklet_modules.clone(), graph));
    realm.set_module_fetcher(fetcher.clone());
    realm2.set_module_fetcher(fetcher);
    let ws = realm.scope()?;
    let settle = Settle::new(s, deferred);
    match eval_in_worklet_realm(&ws, source, url) {
        Ok(p1) => {
            let source2 = source.to_owned();
            let url2 = url.to_owned();
            let settle_ok = settle.clone();
            let settle_err = settle.clone();
            let run_second = move || {
                let Ok(ws2) = realm2.scope() else { return };
                match eval_in_worklet_realm(&ws2, &source2, &url2) {
                    Ok(p2) => {
                        if let Err(e) = settle_ok.when_worklet(&ws2, p2) {
                            settle_ok.from_worklet(Persistent::new(&ws2, e.to_value(&ws2)), false);
                        }
                    }
                    Err(e) => {
                        settle_ok.from_worklet(Persistent::new(&ws2, e.to_value(&ws2)), false);
                    }
                }
            };
            let is_thenable = p1
                .as_object()
                .and_then(|o| o.get_atom("then").ok())
                .and_then(|t| t.as_object())
                .is_some();
            if is_thenable {
                ws.then(
                    p1,
                    move |_, _| run_second(),
                    move |ws, err| settle_err.from_worklet(Persistent::new(ws, err), false),
                )?;
            } else {
                run_second();
            }
        }
        Err(e) => settle.now(s, Err(e.to_value(s)))?,
    }
    Ok(promise)
}

/// HTML "run a module script" (rethrow errors false) for the loaded graph of `url` in the worklet
/// realm `ws`: a link error is `Err` (the script's error to rethrow, which rejects `addModule()`);
/// otherwise a promise of `ws` that fulfills once the evaluation settles, an evaluation error
/// reported rather than rejecting it. (Chrome 158 and WPT worklets/resources/import-tests.js:
/// "Importing a script which throws should still resolve the given promise".)
pub(crate) fn run_module<'w>(ws: &Scope<'w>, url: &str) -> JsResult<Value<'w>> {
    let evaluation = match ws.link_and_evaluate_module(url) {
        Ok(evaluation) => evaluation,
        // JavaScriptCore throws the [[EvaluationError]] of a graph without top-level await
        // synchronously (JSModuleLoader::linkAndEvaluateModule rethrows the entry's error), also when
        // a module of the graph threw before: the module ran, so report it and fulfill.
        Err(pyro_js::JsError::Thrown(e)) if !is_link_error(ws, e.get(ws)) => {
            ws.note_module_evaluation_error(e.get(ws));
            ws.report_exception(&pyro_js::JsError::Thrown(e));
            return Ok(ws.undefined());
        }
        Err(e) => return Err(e),
    };
    let deferred = Rc::new(ws.deferred()?);
    let promise = deferred.promise.get(ws);
    let (ran, threw) = (deferred.clone(), deferred);
    ws.then(
        evaluation,
        move |ws, _| {
            let _ = ran.resolve(ws, ws.undefined());
        },
        move |ws, error| {
            ws.note_module_evaluation_error(error);
            ws.report_exception(&pyro_js::JsError::thrown(Persistent::new(ws, error)));
            let _ = threw.resolve(ws, ws.undefined());
        },
    )?;
    Ok(promise)
}

/// Whether `error`, which linking and evaluating a graph threw, failed its link rather than its
/// evaluation: a `SyntaxError` (an unresolvable or ambiguous import) that is no module's recorded
/// evaluation error. A heuristic, as `module_graph_has_script` in pyro-browser's loader: a module
/// that throws a `SyntaxError` of its own reads as a link error.
pub(crate) fn is_link_error(ws: &Scope<'_>, error: Value<'_>) -> bool {
    let Some(object) = error.as_object() else { return false };
    !ws.is_module_evaluation_error(error)
        && object.get_atom("name").ok().and_then(|n| n.as_string()).as_deref() == Some("SyntaxError")
}

/// `loading`, a graph load of the worklet realm `ws`, as a promise of `ws` that fulfills when it
/// fulfills and also when it rejects with a module's recorded evaluation error: JavaScriptCore
/// rejects a load that reaches a module whose evaluation threw (JSModuleLoader::loadModule), but
/// that graph did load; `run_module` then reports the error again, as HTML's rerun does. Any other
/// rejection (a failed fetch, a parse error) rejects it.
pub(crate) fn loaded_or_threw<'w>(ws: &Scope<'w>, loading: Value<'_>) -> JsResult<Value<'w>> {
    let deferred = Rc::new(ws.deferred()?);
    let promise = deferred.promise.get(ws);
    let (loaded, failed) = (deferred.clone(), deferred);
    ws.then(
        loading,
        move |ws, value| {
            let _ = loaded.resolve(ws, value);
        },
        move |ws, error| {
            let _ = if ws.is_module_evaluation_error(error) {
                failed.resolve(ws, ws.undefined())
            } else {
                failed.reject(ws, error)
            };
        },
    )?;
    Ok(promise)
}

/// The graph of `url`, a module of the worklet's module map (another graph's import, fetched or
/// being fetched): a promise of the calling realm that settles once the module and every module it
/// imports are fetched and evaluated (fulfilled, an evaluation error reported: `run_module`), or one
/// of them failed to load or link (rejected with the failure),
/// as "fetch a worklet script graph" ends; not when the module's own source arrived. `null` without
/// a worklet realm or an engine that loads graphs in phases (`Scope::load_registered_module_graph`).
fn await_graph<'s>(s: &Scope<'s>, page: &Rc<PageDom>, url: &str) -> JsResult<Value<'s>> {
    #[cfg(feature = "test-hooks")]
    if FORCE_GRAPH_FALLBACK.get() {
        return Ok(s.null());
    }
    let Some(realm) = page.paint_worklet.borrow().clone() else { return Ok(s.null()) };
    let ws = realm.scope()?;
    let Some(loading) = ws.load_registered_module_graph(url)? else { return Ok(s.null()) };
    let deferred = s.deferred()?;
    let promise = deferred.promise.get(s);
    let settle = Settle::new(s, deferred);
    // Loaded (or reached a module that threw before): link and evaluate it (a no-op for a module that
    // already ran), whose promise ends it; an evaluation error (also one a module threw before, which
    // JavaScriptCore throws again) is reported and fulfills it.
    let loaded = loaded_or_threw(&ws, loading)?;
    let url = url.to_owned();
    settle.when(s, &ws, loaded, move |ws, _| Some(run_module(ws, &url)))?;
    Ok(promise)
}

/// The calling realm's promise for a worklet operation, settled from the worklet realm's promises
/// (shared with `crate::audio_worklet`).
#[derive(Clone)]
pub(crate) struct Settle {
    deferred: Rc<RefCell<Option<pyro_js::Deferred>>>,
    caller: pyro_js::WeakRealm,
}

impl Settle {
    pub(crate) fn new(s: &Scope<'_>, deferred: pyro_js::Deferred) -> Settle {
        Settle { deferred: Rc::new(RefCell::new(Some(deferred))), caller: s.realm().downgrade() }
    }

    /// Settles it now, in `s` (the caller's realm): fulfilled with undefined, or rejected with the error.
    pub(crate) fn now(&self, s: &Scope<'_>, result: Result<(), Value<'_>>) -> JsResult<()> {
        let Some(d) = self.deferred.borrow_mut().take() else { return Ok(()) };
        match result {
            Ok(()) => d.resolve(s, s.undefined()),
            Err(e) => d.reject(s, e),
        }
    }

    /// Settles it from a value of the worklet realm (`Persistent`), in the caller's realm.
    /// Built-in errors (`SyntaxError`, `TypeError`, ...) are re-constructed in the caller's realm
    /// so `err instanceof window.SyntaxError` holds for `worklet.addModule()` rejections.
    fn from_worklet(&self, value: Persistent, ok: bool) {
        let Some(d) = self.deferred.borrow_mut().take() else { return };
        let Some(realm) = self.caller.upgrade() else { return };
        let Ok(cs) = realm.scope() else { return };
        if ok {
            let _ = d.resolve(&cs, cs.undefined());
            return;
        }
        let v = value.get(&cs);
        let mapped = v.as_object().and_then(|obj| {
            let name = obj.get_atom("name").ok()?.as_string()?;
            let msg = obj.get_atom("message").ok().and_then(|m| m.as_string()).unwrap_or_default();
            match name.as_str() {
                "SyntaxError" => Some(pyro_js::JsError::Syntax(msg.into()).to_value(&cs)),
                "TypeError" => Some(pyro_js::JsError::Type(msg.into()).to_value(&cs)),
                "RangeError" => Some(pyro_js::JsError::Range(msg.into()).to_value(&cs)),
                "ReferenceError" => Some(pyro_js::JsError::Reference(msg.into()).to_value(&cs)),
                "AbortError" => Some(pyro_js::JsError::dom("AbortError", &msg).to_value(&cs)),
                _ => None,
            }
        });
        let _ = d.reject(&cs, mapped.unwrap_or(v));
    }

    /// Settles it as `promise` (of the worklet realm `ws`) settles; when it fulfills, `next` may give
    /// the step after it (a value or promise it then settles as, or the error that rejects it).
    pub(crate) fn when<'s>(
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
                None => ok.from_worklet(Persistent::new(ws, a.get(0)), true),
                Some(Err(e)) => ok.from_worklet(Persistent::new(ws, e.to_value(ws)), false),
                Some(Ok(after)) => {
                    if let Err(e) = ok.when_worklet(ws, after) {
                        ok.from_worklet(Persistent::new(ws, e.to_value(ws)), false);
                    }
                }
            }
            Ok(ws.undefined())
        })?;
        let on_err = ws.function("rejected", move |ws, _, a| {
            err.from_worklet(Persistent::new(ws, a.get(0)), false);
            Ok(ws.undefined())
        })?;
        let then = promise.as_object().map(|p| p.get_atom("then")).transpose()?.and_then(|t| t.as_object());
        match (then, promise.as_object()) {
            (Some(then), Some(p)) => {
                then.call(Some(p), &[on_ok.value(), on_err.value()])?;
                Ok(())
            }
            // Not a promise: done.
            _ => self.now(s, Ok(())),
        }
    }

    /// Settles it as the worklet realm's `value` (a promise or not) settles.
    fn when_worklet(&self, ws: &Scope<'_>, value: Value<'_>) -> JsResult<()> {
        let then = value.as_object().map(|p| p.get_atom("then")).transpose()?.and_then(|t| t.as_object());
        let Some((then, p)) = then.zip(value.as_object()) else {
            self.from_worklet(Persistent::new(ws, ws.undefined()), true);
            return Ok(());
        };
        let (ok, err) = (self.clone(), self.clone());
        let on_ok = ws.function("fulfilled", move |ws, _, _| {
            ok.from_worklet(Persistent::new(ws, ws.undefined()), true);
            Ok(ws.undefined())
        })?;
        let on_err = ws.function("rejected", move |ws, _, a| {
            err.from_worklet(Persistent::new(ws, a.get(0)), false);
            Ok(ws.undefined())
        })?;
        then.call(Some(p), &[on_ok.value(), on_err.value()])?;
        Ok(())
    }
}

#[cfg(feature = "test-hooks")]
thread_local! {
    /// Tests: take paint_worklet.js's path for an engine without module graph phases.
    static FORCE_GRAPH_FALLBACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Tests only (feature `test-hooks`): on this thread, `addModule()` of another graph's import waits
/// as it does with a JavaScriptCore that cannot load a registered module's graph (without patch
/// 0037), so that path is tested on a patched build too.
#[cfg(feature = "test-hooks")]
pub fn force_graph_fallback_for_tests(on: bool) {
    FORCE_GRAPH_FALLBACK.set(on);
}

/// `CSS.paintWorklet`: the realm's paint `Worklet` in a secure context, else none.
pub(crate) fn paint_worklet<'s>(s: &Scope<'s>, page: &Rc<PageDom>) -> JsResult<Option<Value<'s>>> {
    if !crate::secure_context::secure(s, page) {
        return Ok(None);
    }
    MODULE.module(s, page)?.get("paintWorklet").map(Some)
}

/// `Worklet` on a window global (absent outside a secure context).
pub(crate) fn define_globals<W>(def: &mut pyro_js::ClassDef<W>)
where
    W: pyro_js::JsClass,
    W::Data: crate::window::WindowHost,
{
    def.global_value_accessor(
        "Worklet",
        |s, w| {
            let page = crate::window::WindowHost::page(w);
            if !crate::secure_context::secure(s, page) {
                return Ok(s.undefined());
            }
            MODULE.global(s, page, "Worklet")
        },
        |s, w, value| crate::lazy_module::replace(s, crate::window::WindowHost::page(w), "Worklet", value),
    );
}

impl PageDom {
    /// pyro: invokes registered CSS Painting API (`paint()`) painters for every element/pseudo-element
    /// using `paint(...)` in the laid-out document, returning raster bitmaps for the renderer.
    pub fn render_paint_worklets(self: &Rc<Self>) -> Vec<pyro_dom::geometry::PaintWorkletImage> {
        use pyro_dom::geometry::{PaintWorkletImage, PaintWorkletPropValue};
        use rustc_hash::FxHashMap;

        let Some(realm) = self.paint_worklet.borrow().clone() else {
            return Vec::new();
        };
        let Ok(ws) = realm.scope() else {
            return Vec::new();
        };
        let Some(helper) = ws.kept_value(PAINT_HELPER_KEY).and_then(|v| v.as_object()) else {
            return Vec::new();
        };
        let Ok(list_fn) = helper.get_atom("listDefinitions") else {
            return Vec::new();
        };
        let Some(list_fn) = list_fn.as_object() else {
            return Vec::new();
        };
        let Ok(defs_val) = list_fn.call(Some(helper), &[]) else {
            return Vec::new();
        };
        let Some(defs_arr) = defs_val.as_object() else {
            return Vec::new();
        };
        let def_len = defs_arr.get_atom("length").ok().and_then(|v| v.to_number().ok()).unwrap_or(0.0) as u32;
        if def_len == 0 {
            return Vec::new();
        }

        let mut input_properties: FxHashMap<String, Vec<String>> = FxHashMap::default();
        let mut alphas: FxHashMap<String, bool> = FxHashMap::default();
        let doc_defs = self.paint_worklet_defs.borrow();
        for i in 0..def_len {
            let Ok(entry) = defs_arr.get_index(i) else { continue };
            let Some(entry) = entry.as_object() else { continue };
            let Ok(name) = entry.get_index(0).and_then(|v| v.to_string()) else { continue };
            if doc_defs.get(&name).is_some_and(|d| d.invalid) {
                continue;
            }
            let alpha = entry.get_index(2).map(|v| v.to_bool()).unwrap_or(true);
            let mut props = Vec::new();
            if let Ok(p_arr) = entry.get_index(1) {
                if let Some(p_arr) = p_arr.as_object() {
                    let plen = p_arr.get_atom("length").ok().and_then(|v| v.to_number().ok()).unwrap_or(0.0) as u32;
                    for j in 0..plen {
                        if let Ok(p) = p_arr.get_index(j).and_then(|v| v.to_string()) {
                            props.push(p);
                        }
                    }
                }
            }
            input_properties.insert(name.clone(), props);
            alphas.insert(name, alpha);
        }

        let requests = {
            let Ok(dom) = self.dom.try_borrow() else { return Vec::new() };
            let Some(layout) = self.try_layout() else { return Vec::new() };
            layout.paint_worklet_requests(&dom, &input_properties)
        };
        if requests.is_empty() {
            return Vec::new();
        }

        let Ok(invoke_fn) = helper.get_atom("invoke") else {
            return Vec::new();
        };
        let Some(invoke_fn) = invoke_fn.as_object() else {
            return Vec::new();
        };

        let mut out = Vec::with_capacity(requests.len());
        for req in requests {
            let Some(&alpha) = alphas.get(&req.name) else {
                continue;
            };
            let css_w = req.width.round();
            let css_h = req.height.round();
            if !(css_w > 0.0 && css_h > 0.0 && css_w.is_finite() && css_h.is_finite()) {
                continue;
            }
            let dpr = if req.dpr.is_finite() && req.dpr > 0.0 { req.dpr } else { 1.0 };
            let px_w = (css_w * dpr).round().max(1.0) as u32;
            let px_h = (css_h * dpr).round().max(1.0) as u32;
            if !pyro_canvas::valid_size(px_w, px_h) {
                continue;
            }
            let Ok((ctx_obj, surface_rc)) = crate::canvas::new_paint_context(&ws, self, px_w, px_h, dpr, !alpha) else {
                continue;
            };

            // Build StylePropertyMapReadOnly entries: [name, kind, value].
            let mut prop_entries = Vec::with_capacity(req.properties.len());
            for (prop_name, prop_val) in &req.properties {
                let entry_val = match prop_val {
                    PaintWorkletPropValue::Standard(text) => {
                        ws.array(&[ws.string(prop_name), ws.string("standard"), ws.string(text)])
                    }
                    PaintWorkletPropValue::Custom(text) => {
                        ws.array(&[ws.string(prop_name), ws.string("custom"), ws.string(text)])
                    }
                    PaintWorkletPropValue::Registered(comps) => {
                        let mut comp_vals = Vec::with_capacity(comps.len());
                        for (kind, text) in comps {
                            if let Ok(pair) = ws.array(&[ws.string(kind), ws.string(text)]) {
                                comp_vals.push(pair.value());
                            }
                        }
                        ws.array(&comp_vals).and_then(|arr| {
                            ws.array(&[ws.string(prop_name), ws.string("registered"), arr.value()])
                        })
                    }
                };
                if let Ok(e) = entry_val {
                    prop_entries.push(e.value());
                }
            }
            let Ok(entries_arr) = ws.array(&prop_entries) else { continue };
            let Ok(style_map) = crate::typed_om::MODULE.helper(&ws, self, "paintStyleMap", &[entries_arr.value()]) else {
                continue;
            };

            // Build input arguments array (CSSUnparsedValue / plain strings for now).
            let mut arg_vals = Vec::with_capacity(req.arguments.len());
            for raw in &req.arguments {
                arg_vals.push(ws.string(raw));
            }
            let Ok(args_arr) = ws.array(&arg_vals) else { continue };

            let ok = invoke_fn
                .call(
                    Some(helper),
                    &[
                        ws.string(&req.name),
                        ctx_obj.value(),
                        ws.number(css_w),
                        ws.number(css_h),
                        style_map,
                        args_arr.value(),
                    ],
                )
                .map(|v| v.to_bool())
                .unwrap_or(false);
            if !ok {
                continue;
            }

            let mut surface = surface_rc.borrow_mut();
            let rgba = if surface.is_allocated() {
                surface.straight_rgba()
            } else if !alpha {
                // Opaque context with nothing drawn: solid opaque black.
                let mut black = vec![0u8; px_w as usize * px_h as usize * 4];
                for px in black.chunks_exact_mut(4) {
                    px[3] = 255;
                }
                Some(std::sync::Arc::new(black))
            } else {
                None
            };
            if let Some(rgba) = rgba {
                out.push(PaintWorkletImage {
                    key: req.key,
                    slot: req.slot,
                    width: px_w,
                    height: px_h,
                    rgba,
                });
            }
        }
        out
    }
}
