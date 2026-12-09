// testdriver-vendor.js for pyro (README "testdriver"): WPT's testdriver.js calls window.test_driver_internal, and
// this file implements it on top of the runner, which drives the browser over CDP as wptrunner drives Chrome over
// WebDriver. Each call goes to the runner through the binding run.mjs exposes on every context
// (window.__pyroTestdriver, a function returning a promise of the runner's JSON answer). Elements cannot cross the
// binding: they go as their center in this frame's viewport, and the runner adds the offsets of the frames around it.
// Implemented: click, send_keys, action_sequence (pointer, key, wheel and none sources), and with them bless, and
// set_permission, get_computed_role, get_computed_label (from Pyro's accessibility tree) and get_accessibility_properties_for_element / _for_accessibility_node, delete_all_cookies, minimize_window / set_window_rect / get_window_rect / create_window / navigate; get_named_cookie and get_all_cookies;
// bidi.log.entry_added, bidi.permissions.set_permission and the bidi.emulation overrides the browser really has
// (geolocation, locale, touch, prefers-color-scheme/reduced-motion), and WebDriver's virtual authenticators. The rest keeps testdriver.js's own "not
// implemented" rejections. A command group is added with one `def` line below (td/index.mjs says how).
(function () {
  'use strict';
  const internal = window.test_driver_internal;
  if (!internal || typeof window.__pyroTestdriver !== 'function') return;
  internal.in_automation = true;

  const topOpener = (() => { try { return window.top !== window && window.top.opener ? window.top.opener : null; } catch { return null; } })();
  const inPopupIframe = topOpener !== null && (() => { try { return window.top.location.href === 'about:blank'; } catch { return true; } })();
  const popupToken = inPopupIframe ? (window.__pyroTdPopupToken ??= `${Math.random()}-${Date.now()}`) : null;
  if (!inPopupIframe) {
    window.addEventListener('message', async (e) => {
      if (!e.data || e.data.__pyroTdRelay !== true || !e.ports || !e.ports[0]) return;
      try {
        const json = await window.__pyroTestdriver(JSON.stringify({
          ...e.data.cmd,
          popupFrameHref: e.data.href,
          popupFrameToken: e.data.token,
        }));
        e.ports[0].postMessage({ json });
      } catch (err) {
        e.ports[0].postMessage({ error: String(err?.message ?? err) });
      }
    });
  }
  const sendCmd = async (cmd) => {
    if (!inPopupIframe) return await window.__pyroTestdriver(JSON.stringify(cmd));
    const mc = new MessageChannel();
    return await new Promise((resolve, reject) => {
      mc.port1.onmessage = (e) => {
        if (e.data?.error) reject(new Error(e.data.error));
        else resolve(e.data.json);
      };
      topOpener.postMessage({ __pyroTdRelay: true, cmd, href: location.href, token: popupToken }, '*', [mc.port2]);
    });
  };
  const call = async (cmd) => {
    const r = JSON.parse(await sendCmd(cmd));
    if (r && r.error) throw new Error(r.error);
    return r.result;
  };

  // Generic commands (td/index.mjs). `def('a.b.c', { elements, check })` makes `internal.a.b.c(...args)` send
  // `{ cmd: 'a.b.c', args }` to the runner's handler of that name. `elements`: indexes of element arguments, sent as
  // `{ element: id }` (the element carries a marker attribute for the call). A window anywhere in the arguments (a
  // `context` parameter) is sent as `{ window: id }`, the window carrying a mark the runner reads. `check(...args)`
  // runs synchronously first (WebDriver's invalid-argument errors throw before anything is sent).
  let marks = 0;
  const isWindow = (v) => { try { return !!v && typeof v === 'object' && v.window === v; } catch { return false; } };
  async function rpc(name, args, { elements = [], check } = {}) {
    const undo = [];
    const encode = (v, i) => {
      if (i !== undefined && elements.includes(i)) {
        if (!(v && v.nodeType === 1)) throw new Error('testdriver: not an element');
        const id = String(++marks);
        v.setAttribute('data-pyro-testdriver', id);
        undo.push(() => v.removeAttribute('data-pyro-testdriver'));
        return { element: id };
      }
      if (isWindow(v)) {
        const id = String(++marks);
        try { v.__pyroTdWindow = id; undo.push(() => { try { delete v.__pyroTdWindow; } catch {} }); } catch { throw new Error('testdriver: cannot address a cross-origin window'); }
        return { window: id };
      }
      if (Array.isArray(v)) return v.map((x) => encode(x));
      if (v && typeof v === 'object' && Object.getPrototypeOf(v) === Object.prototype) return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, encode(x)]));
      return v;
    };
    try { return await call({ cmd: name, args: args.map((v, i) => encode(v, i)) }); } finally { undo.forEach((f) => f()); }
  }
  function def(name, opts = {}) {
    const path = name.split('.');
    const fn = path.pop();
    let o = internal;
    for (const k of path) o = o[k] ??= {};
    o[fn] = (...args) => {
      if (opts.check) opts.check(...args);
      return rpc(name, args, opts);
    };
  }

  // Events from the runner (`window.__pyroTdEvent(name, data)`, td/index.mjs `ctx.emit`) to the listeners of `onEvent`.
  const listeners = new Map();
  const onEvent = (name, fn) => {
    if (!listeners.has(name)) listeners.set(name, new Set());
    listeners.get(name).add(fn);
    return () => listeners.get(name).delete(fn);
  };
  window.__pyroTdEvent = (name, data) => { for (const fn of [...(listeners.get(name) ?? [])]) { try { fn(data); } catch (e) { setTimeout(() => { throw e; }); } } };
  // WebDriver's in-view center point of the element's first client rect, after scrolling it into view, in the viewport of
  // the element's own frame. An element of another frame than this one (same origin: a test passing
  // `frames[0].document.body` as an origin) also says which: its frame element gets a marker attribute (`undo` removes it
  // after the call) and the runner maps the point through the frames around it (td/core.mjs `frameMap`), CSS transforms
  // of the frame elements included.
  let frameMarks = 0, originCount = 0;
  const originRefs = new Map(), frameMarkers = new Map();
  function point(el) {
    if (!(el instanceof Element) && !(el && el.nodeType === 1)) throw new Error('testdriver: not an element');
    if (!el.isConnected) throw new Error('testdriver: element is not attached');
    const w = el.ownerDocument.defaultView ?? window;
    const de = el.ownerDocument.documentElement;
    const vw = (de && de.clientWidth) || w.innerWidth;
    const vh = (de && de.clientHeight) || w.innerHeight;
    const r0 = el.getClientRects()[0] ?? el.getBoundingClientRect();
    const axisInView = (start, end, limit) => (start >= 0 && end <= limit) || (start <= 0 && end >= limit);
    let needsScroll = !((r0.width > 0 || r0.height > 0) && axisInView(r0.left, r0.right, vw) && axisInView(r0.top, r0.bottom, vh));
    if (!needsScroll) {
      for (let p = el.parentElement; p && p !== de; p = p.parentElement) {
        const ov = w.getComputedStyle(p);
        if (/(auto|scroll|hidden)/.test(ov.overflowX + ' ' + ov.overflowY)) {
          const pr = p.getBoundingClientRect();
          if (r0.bottom <= pr.top || r0.top >= pr.bottom || r0.right <= pr.left || r0.left >= pr.right) {
            needsScroll = true;
            break;
          }
        }
      }
    }
    if (needsScroll) el.scrollIntoView({ block: 'end', inline: 'nearest' });
    const rect = el.getClientRects()[0] ?? el.getBoundingClientRect();
    const left = Math.max(0, rect.left), right = Math.min(w.innerWidth, rect.right);
    const top = Math.max(0, rect.top), bottom = Math.min(w.innerHeight, rect.bottom);
    return { w, at: { x: Math.floor((left + right) / 2), y: Math.floor((top + bottom) / 2) } };
  }
  function center(el, undo = []) {
    const { w, at } = point(el);
    if (w !== window) {
      try {
        if (w.top !== window.top) {
          // A popup this page opened: the click goes to that page, in its own viewport (and any nested iframe in it).
          const id = String(++marks);
          w.top.__pyroTdWindow = id;
          undo.push(() => { try { delete w.top.__pyroTdWindow; } catch {} });
          at.window = id;
          if (w === w.top) return at;
        }
        if (w === w.top) at.frame = 'main';
        else {
          // A frame element is marked once however many users there are, and loses the marker with its last one. Users
          // overlap: one sequence names several elements of the same frame (`pointerMove(.., {origin: target})` twice) and
          // the runner resolves every marker only after the whole sequence is sent; and a call can still be in flight
          // when the next starts (`trusted_click` races `test_driver.click` against the button's own click event). A
          // marker overwritten, or removed by the first call's `undo`, is "the frame of the element is gone" for the other.
          const fe = w.frameElement;
          let mark = frameMarkers.get(fe);
          if (!mark) {
            mark = { id: 'f' + ++frameMarks + Math.random().toString(36).slice(2, 8), users: 0 };
            frameMarkers.set(fe, mark);
            fe.setAttribute('data-pyro-td-frame', mark.id);
          }
          mark.users++;
          undo.push(() => {
            if (--mark.users > 0) return;
            frameMarkers.delete(fe);
            try { fe.removeAttribute('data-pyro-td-frame'); } catch {}
          });
          at.frame = mark.id;
        }
      } catch { /* a window this one cannot reach: the point stays in this frame's viewport, as it always did */ }
    }
    return at;
  }

  internal.click = async (el) => {
    const undo = [];
    try { return await call({ cmd: 'click', at: center(el, undo) }); } finally { undo.forEach((f) => f()); }
  };

  internal.send_keys = async (el, keys) => {
    // WebDriver's Element Send Keys focuses the element (it does not click it), then types. It scrolls nothing
    // itself: scrolling `<body>` into view (as `center` does) moved the viewport to the end of a tall page before
    // the key was sent, so a keyboard scroll test saw the document scroll first (css-overflow/keyboard-scroll.html).
    // For `<input type="file">`, WebDriver sets the file list directly instead of focusing/typing.
    // (An element of another realm or without a box is fine: only its focus matters.)
    if (!(el && el.nodeType === 1)) throw new Error('testdriver: not an element');
    if (el.localName === 'input' && el.type === 'file') {
      const id = 'file' + ++marks + Math.random().toString(36).slice(2, 8);
      el.setAttribute('data-pyro-td-file', id);
      try { return await call({ cmd: 'set_files', id, files: String(keys).split('\n') }); }
      finally { try { el.removeAttribute('data-pyro-td-file'); } catch {} }
    }
    if (document.activeElement !== el) el.focus();
    return call({ cmd: 'send_keys', keys: String(keys) });
  };

  // `test_driver.set_test_context(window.top)` (a frame whose tests report to the top-level page: Storage Access's
  // embedded_responder.js): WebDriver commands then run in the top-level browsing context.
  let testContext = null;
  internal.set_test_context = (context) => { testContext = context; };
  // The permission for this document's origin (WebDriver's Set Permission), in the page's browser context. A frame with the
  // top-level page as its test context sets it for the top-level document's origin instead (the command's browsing context
  // is the top-level one); a cross-origin frame cannot read that origin, so the runner takes it from the page.
  internal.set_permission = (params) => {
    const topLevel = window !== window.top && testContext !== null && testContext === window.top;
    return call({ cmd: 'set_permission', descriptor: params.descriptor, state: params.state, origin: topLevel ? undefined : location.origin, topLevel });
  };

  // Computed role and name (WebDriver's Get Computed Role / Label) and the accessibility properties of an element or
  // node, from Pyro's accessibility tree (td/aria.mjs).
  def('get_computed_role', { elements: [0] });
  def('get_computed_label', { elements: [0] });
  def('get_accessibility_properties_for_element', { elements: [0] });
  def('get_accessibility_properties_for_accessibility_node');

  // WebDriver's window commands (td/window.mjs): Minimize Window, Set / Get Window Rect, New Window, Navigate To.
  def('minimize_window');
  def('set_window_rect');
  def('get_window_rect');
  def('create_window');
  def('navigate');

  // WebDriver's Delete All Cookies: the browser context's cookies.
  internal.delete_all_cookies = () => call({ cmd: 'delete_all_cookies' });

  // WebDriver's Get All Cookies / Get Named Cookie for the current document's URL (td/cookies.mjs). testdriver.js turns a
  // missing cookie (null) into its "no such cookie" error.
  def('get_all_cookies');
  def('get_named_cookie');
  def('generate_test_report');
  def('create_virtual_pressure_source');
  for (const name of ['get_fedcm_dialog_type', 'get_fedcm_dialog_title', 'get_fedcm_account_list', 'select_fedcm_account', 'click_fedcm_dialog_button', 'cancel_fedcm_dialog', 'set_fedcm_delay_enabled', 'reset_fedcm_cooldown']) def(name);
  def('update_virtual_pressure_source');
  def('remove_virtual_pressure_source');
  // WebDriver's Set Storage Access (td/storage_access.mjs).
  def('set_storage_access');
  // WebDriver's Run Bounce Tracking Mitigations (td/bounce.mjs).
  def('run_bounce_tracking_mitigations');
  // WebDriver's Virtual Authenticators (td/webauthn.mjs).
  for (const name of ['add_virtual_authenticator', 'remove_virtual_authenticator', 'add_credential', 'get_credentials', 'remove_credential', 'remove_all_credentials', 'set_user_verified', 'set_credential_properties']) def(name);
  // WebDriver's Set SPC Transaction Mode (td/spc.mjs).
  def('set_spc_transaction_mode');
  def('create_virtual_sensor'); def('update_virtual_sensor'); def('remove_virtual_sensor'); def('get_virtual_sensor_information');
  // WebDriver's Device Posture commands (td/posture.mjs).
  def('set_device_posture'); def('clear_device_posture');
  // WebDriver's Set Virtual Wallet Behavior, for Digital Credentials (td/wallet.mjs).
  def('set_virtual_wallet_behavior');

  // WebDriver BiDi (td/bidi.mjs). `subscribe` returns the function that removes the subscription.
  const bidiError = (m) => new Error(`invalid argument: ${m}`);
  // An entry reaches every listener once however many subscriptions matched it (the runner sends it once per subscription).
  const seen = new Set(), logListeners = new Set();
  onEvent('log.entry_added', (e) => {
    if (seen.has(e.id)) return;
    seen.add(e.id);
    if (seen.size > 4096) seen.delete(seen.values().next().value);
    for (const fn of [...logListeners]) { try { fn(e.entry); } catch (err) { setTimeout(() => { throw err; }); } }
  });
  internal.bidi ??= {};
  internal.bidi.log ??= {};
  internal.bidi.log.entry_added = {
    async subscribe(params = {}) {
      const { id } = await rpc('bidi.log.entry_added.subscribe', [params ?? {}]);
      return () => rpc('bidi.log.entry_added.unsubscribe', [id]);
    },
    on(callback) { return logListeners.add(callback), () => logListeners.delete(callback); },
  };
  def('bidi.permissions.set_permission', { check: (p) => { if (!p || !p.descriptor || typeof p.descriptor.name !== 'string' || !['granted', 'denied', 'prompt'].includes(p.state)) throw bidiError('descriptor and state are required'); } });
  def('bidi.emulation.set_geolocation_override', { check: (p = {}) => {
    const c = p.coordinates;
    if (c && p.error) throw bidiError('coordinates and error are mutually exclusive');
    if (p.error && p.error.type !== 'positionUnavailable') throw bidiError('unknown geolocation error type');
    if (c && (!Number.isFinite(c.latitude) || Math.abs(c.latitude) > 90 || !Number.isFinite(c.longitude) || Math.abs(c.longitude) > 180 || !(c.accuracy === undefined || c.accuracy >= 0))) throw bidiError('invalid coordinates');
  } });
  def('bidi.emulation.set_locale_override', { check: (p = {}) => { if (p.locale != null && typeof p.locale !== 'string') throw bidiError('locale must be a string'); } });
  def('bidi.emulation.set_screen_orientation_override', { check: (p = {}) => { if (p.screenOrientation != null && (typeof p.screenOrientation !== 'object' || !['portrait', 'landscape'].includes(p.screenOrientation.natural) || typeof p.screenOrientation.type !== 'string')) throw bidiError('screenOrientation must have a natural orientation and a type'); } });
  def('bidi.emulation.set_scrollbar_type_override', { check: (p = {}) => { if (p.scrollbarType != null && !['classic', 'overlay'].includes(p.scrollbarType)) throw bidiError('scrollbarType must be "classic", "overlay", or null'); } });
  def('bidi.emulation.set_touch_override', { check: (p = {}) => { if (p.maxTouchPoints != null && !(Number.isInteger(p.maxTouchPoints) && p.maxTouchPoints >= 1)) throw bidiError('maxTouchPoints must be an integer of at least 1'); } });
  def('bidi.emulation.set_viewport_meta_override', { check: (p = {}) => { if (p.viewportMeta != null && typeof p.viewportMeta !== 'boolean') throw bidiError('viewportMeta must be a boolean or null'); } });
  def('bidi.emulation.set_media_features_override', { check: (p = {}) => { if (p.features != null && (typeof p.features !== 'object' || Array.isArray(p.features))) throw bidiError('features must be an object'); } });
  def('bidi.user_agent_client_hints.set_client_hints_override', { check: (p = {}) => { if (p.clientHints != null && (typeof p.clientHints !== 'object' || Array.isArray(p.clientHints))) throw bidiError('clientHints must be an object or null'); } });

  // WebDriver BiDi Bluetooth (td/bidi.mjs -> CDP BluetoothEmulation.*).
  for (const cmd of [
    'handle_request_device_prompt', 'simulate_adapter', 'disable_simulation',
    'simulate_preconnected_peripheral', 'simulate_gatt_connection_response',
    'simulate_gatt_disconnection', 'simulate_service', 'simulate_characteristic',
    'simulate_characteristic_response', 'simulate_descriptor', 'simulate_descriptor_response',
  ]) def(`bidi.bluetooth.${cmd}`);
  internal.bidi.bluetooth ??= {};
  for (const ev of [
    'request_device_prompt_updated',
    'gatt_connection_attempted',
    'characteristic_event_generated',
    'descriptor_event_generated',
  ]) {
    const evListeners = new Set();
    const evSeen = new Set();
    onEvent(`bidi.bluetooth.${ev}`, (e) => {
      if (evSeen.has(e.id)) return;
      evSeen.add(e.id);
      if (evSeen.size > 4096) evSeen.delete(evSeen.values().next().value);
      for (const fn of [...evListeners]) { try { fn(e.payload); } catch (err) { setTimeout(() => { throw err; }); } }
    });
    internal.bidi.bluetooth[ev] = {
      async subscribe(params = {}) {
        const { id } = await rpc(`bidi.bluetooth.${ev}.subscribe`, [params ?? {}]);
        return () => rpc(`bidi.bluetooth.${ev}.unsubscribe`, [id]);
      },
      on(callback) { return evListeners.add(callback), () => evListeners.delete(callback); },
    };
  }

  // WebDriver BiDi Speculation (td/bidi.mjs -> CDP Preload.prefetchStatusUpdated).
  internal.bidi.speculation ??= {};
  {
    const evListeners = new Set();
    const evSeen = new Set();
    onEvent('bidi.speculation.prefetch_status_updated', (e) => {
      if (evSeen.has(e.id)) return;
      evSeen.add(e.id);
      if (evSeen.size > 4096) evSeen.delete(evSeen.values().next().value);
      for (const fn of [...evListeners]) { try { fn(e.payload); } catch (err) { setTimeout(() => { throw err; }); } }
    });
    internal.bidi.speculation.prefetch_status_updated = {
      async subscribe(params = {}) {
        const { id } = await rpc('bidi.speculation.prefetch_status_updated.subscribe', [params ?? {}]);
        return () => rpc('bidi.speculation.prefetch_status_updated.unsubscribe', [id]);
      },
      on(callback) { return evListeners.add(callback), () => evListeners.delete(callback); },
    };
  }

  internal.action_sequence = async (sources, context = null) => {
    // Element origins become the viewport coordinates of the element's center (in its own frame: `at.frame`).
    // WebDriver computes an element origin's center when the action is performed, not when the sequence is
    // sent: a drag source removed at `dragstart` moves what follows it, and the runner asks again for the
    // point (`window.__pyroTdMeasure`, td/core.mjs `actions`) with each action. `at` stays the point at send
    // time, for an element that is gone by then.
    const undo = [], mine = [];
    // `context` (`Actions.setContext(popup)`): the window the sequence is performed in, named to the runner by a mark on it
    // (as the other commands' window arguments are); the page itself when it is absent, this window, or a frame of this
    // tab (`setContext(frames[0])`, WPT infrastructure/testdriver/actions/iframe.html): a frame shares its tab's input
    // state, so the sequence is performed in this page as before (`top` is readable across origins).
    let target = null;
    const sameTab = (w) => { try { return w.top === window.top; } catch { return false; } };
    if (context && context !== window && !sameTab(context)) {
      if (!isWindow(context)) throw new Error('testdriver: invalid argument: a context must be a window');
      const id = String(++marks);
      try { context.__pyroTdWindow = id; undo.push(() => { try { delete context.__pyroTdWindow; } catch {} }); } catch { throw new Error('testdriver: cannot address a cross-origin window'); }
      target = { window: id };
    }
    window.__pyroTdMeasure ??= (ref) => { try { return point(originRefs.get(ref)).at; } catch { return null; } };
    try {
      const out = sources.map((s) => ({
        ...s,
        actions: s.actions.map((a) => {
          if (!(a.origin && typeof a.origin === 'object')) return a;
          const ref = ++originCount;
          originRefs.set(ref, a.origin);
          mine.push(ref);
          return { ...a, origin: 'element', at: center(a.origin, undo), ref };
        }),
      }));
      return await call({ cmd: 'actions', sources: out, context: target });
    } finally { undo.forEach((f) => f()); mine.forEach((ref) => originRefs.delete(ref)); }
  };
})();
