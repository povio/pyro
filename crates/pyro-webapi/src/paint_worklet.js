// CSS.paintWorklet (CSS Painting API) and the Worklet interface for one realm. addModule() fetches
// the module and evaluates it in the page's paint worklet global (paint_worklet.rs), where
// registerPaint() validates and records paint definitions. pyro does not draw paint() images: a
// registered painter is never invoked. natives:
//   active() -> whether the document is fully active
//   moduleState(url) -> 'fetched' | 'fetching' | 'none': the URL in the worklet global's module map,
//     which records every module its graphs fetched (imports included); 'fetched' is its source only
//   moduleGraph(url) -> id of the graph that fetched it (evaluate's `graph`), -1 for none
//   awaitGraph(url) -> promise of such a module's graph (it and its imports fetched and evaluated, or
//     failed), or null when the engine cannot wait for one
//   fetch(url, init) -> fetch() of a module, as a "paintworklet" request (CSP: script-src-elem)
//   evaluate(source, url, credentials, graph) -> promise of the module's evaluation in the worklet
//     global as graph `graph` (its imports recorded as that graph's),
//     its imports fetched with `credentials`; one graph at a time (see `graphs`). It rejects when the
//     graph fails to load or link, and fulfills once the module ran, also when evaluation threw
//     (reported, not rethrown)
// A Worklet takes these from its backend: `native` for CSS.paintWorklet, the natives
// audio_worklet.rs makes for each BaseAudioContext's audioWorklet (an `AudioWorklet`, made by
// `audioWorklet(backend)`).
(function (native) {
  'use strict';
  const token = Symbol('pyro');
  const O = Object;
  const PromiseC = Promise;
  const DOMExceptionC = DOMException;
  const TypeErrorC = TypeError;
  const URLC = URL;
  const StringC = String;
  const reject = (e) => PromiseC.reject(e);
  const worklets = new WeakSet();
  // Each worklet's natives (see above): the global its modules run in and that global's module map.
  const backends = new WeakMap();
  // Each worklet's module map ("module responses map"), by requested URL: a module being fetched or
  // evaluated, or one that loaded, answers a later addModule() of that URL without a new fetch. A
  // failed one leaves the map, so a later call fetches it again.
  const moduleMaps = new WeakMap();
  // The module graphs being fetched and evaluated run one after another: each installs a fetcher
  // carrying its own credentials mode, which must not serve another graph's imports.
  let graphs = PromiseC.resolve();
  // Each graph's evaluation, by id (moduleGraph's): what a module it fetched waits for when the engine
  // cannot wait for the module's own graph.
  const runs = new Map();
  let nextGraph = 1;
  class Worklet {
    constructor(...args) {
      const [t, backend = native] = args;
      if (t !== token) throw new TypeErrorC("Failed to construct 'Worklet': Illegal constructor");
      worklets.add(this);
      moduleMaps.set(this, new Map());
      backends.set(this, backend);
    }
    addModule(moduleURL, options = undefined) {
      try {
        if (!worklets.has(this)) throw new TypeErrorC("Failed to execute 'addModule' on 'Worklet': Illegal invocation");
        if (arguments.length < 1) throw new TypeErrorC("Failed to execute 'addModule' on 'Worklet': 1 argument required, but only 0 present.");
        const native = backends.get(this);
        if (!native.active()) throw new DOMExceptionC('This frame is not fully active.', 'InvalidStateError');
        let url;
        try {
          url = new URLC(StringC(moduleURL), document.baseURI).href;
        } catch {
          throw new DOMExceptionC(`Failed to execute 'addModule' on 'Worklet': The URL '${StringC(moduleURL)}' is invalid.`, 'SyntaxError');
        }
        let credentials = options == null ? undefined : options.credentials;
        credentials = credentials === undefined ? 'same-origin' : StringC(credentials);
        if (credentials !== 'omit' && credentials !== 'same-origin' && credentials !== 'include') {
          throw new TypeErrorC(`Failed to execute 'addModule' on 'Worklet': Failed to read the 'credentials' property from 'WorkletOptions': The provided value '${credentials}' is not a valid enum value of type RequestCredentials.`);
        }
        const map = moduleMaps.get(this);
        const known = map.get(url);
        if (known) return known.then(() => undefined);
        // A module another graph imported (fetched, or being fetched): no new fetch; it settles as its
        // own graph completes (it and its imports fetched and evaluated, or one failed), not when its
        // source arrived. A module whose fetch failed left the map and is fetched as an entry.
        if (native.moduleState(url) !== 'none') {
          const graph = native.awaitGraph(url);
          // An engine that cannot wait for a module's own graph: the graph that fetched it, which
          // contains its graph, rejection included.
          const later = graph === null ? (runs.get(native.moduleGraph(url)) ?? graphs).then(() => undefined) : graph;
          map.set(url, later);
          later.then(undefined, () => { if (map.get(url) === later) map.delete(url); });
          return later;
        }
        return fetchEntry();
        function fetchEntry() {
          // "fetch a worklet script graph": a failed fetch (network error, not ok) rejects with AbortError.
          const aborted = () => new DOMExceptionC('Unable to load a worklet\'s module.', 'AbortError');
          // Evaluated under the response's URL (after redirects), which import.meta.url and the module's
          // relative imports use.
          const loading = native.fetch(url, { credentials, mode: 'cors' }).then(
            (response) => {
              if (!response.ok) throw aborted();
              return response.text().then((source) => [source, response.url || url, response]);
            },
            () => { throw aborted(); },
          ).then(([source, finalUrl, response]) => {
            const id = nextGraph++;
            const run = graphs.then(() => native.evaluate(source, finalUrl, credentials, id, response));
            runs.set(id, run);
            run.then(undefined, () => {});
            graphs = run.then(() => {}, () => {});
            return run;
          });
          map.set(url, loading);
          loading.then(undefined, () => { if (map.get(url) === loading) map.delete(url); });
          return loading;
        }
      } catch (e) {
        return reject(e);
      }
    }
  }
  O.defineProperty(Worklet.prototype, Symbol.toStringTag, { value: 'Worklet', configurable: true });
  O.defineProperty(Worklet.prototype, 'addModule', { enumerable: true });
  // Web Audio's AudioWorklet: a Worklet whose modules run in its BaseAudioContext's own
  // AudioWorkletGlobalScope (audio_worklet.rs).
  const audioWorklets = new WeakMap();
  const ensureAudioPort = (st) => {
    if (!st.port) {
      const ch = new MessageChannel();
      st.port = ch.port1;
      st.far = ch.port2;
      st.far.onmessage = (e) => {
        if (st.deliver) st.deliver(e.data);
        else st.pending.push(e.data);
      };
    }
    return st.port;
  };
  class AudioWorklet extends Worklet {
    // (`...args`: AudioWorklet.length is 0, as its IDL declares no constructor arguments.)
    constructor(...args) {
      const [t, backend] = args;
      if (t !== token) throw new TypeErrorC("Failed to construct 'AudioWorklet': Illegal constructor");
      super(t, backend);
      const st = { port: null, far: null, deliver: null, pending: [] };
      audioWorklets.set(this, st);
      if (backend && typeof backend === 'object') {
        backend.bindGlobalPort = (deliver) => {
          st.deliver = deliver;
          for (const d of st.pending.splice(0)) deliver(d);
        };
        backend.postFromGlobal = (msg, transfer) => {
          ensureAudioPort(st);
          if (transfer === undefined) st.far.postMessage(msg);
          else st.far.postMessage(msg, transfer);
        };
        backend.closeFromGlobal = () => {
          if (st.far) st.far.close();
        };
      }
    }
    get port() {
      const st = audioWorklets.get(this);
      if (!st) throw new TypeErrorC('Illegal invocation');
      return ensureAudioPort(st);
    }
  }
  {
    const d = O.getOwnPropertyDescriptor(AudioWorklet.prototype, 'port');
    d.enumerable = true;
    O.defineProperty(AudioWorklet.prototype, 'port', d);
  }
  O.defineProperty(AudioWorklet.prototype, Symbol.toStringTag, { value: 'AudioWorklet', configurable: true });
  const audioWorklet = (backend) => new AudioWorklet(token, backend);
  const layoutWorklet = (backend) => new Worklet(token, backend);
  const animationWorklet = (backend) => new Worklet(token, backend);
  return { Worklet, AudioWorklet, audioWorklet, layoutWorklet, animationWorklet, paintWorklet: new Worklet(token) };
});
