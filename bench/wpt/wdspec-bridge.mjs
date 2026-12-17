// W3C WebDriver Classic (HTTP) + WebDriver BiDi (WebSocket) bridge over Pyro's CDP endpoint.
// Used by wdspec.mjs and aamtest.mjs so WPT's pytest suites can drive Pyro.
import crypto from 'node:crypto';
import http from 'node:http';
import { requireBench } from './lib.mjs';

const ELEMENT_KEY = 'element-6066-11e4-a52e-4f735466cecf';
const SHADOW_KEY = 'shadow-6066-11e4-a52e-4f735466cecf';
const PLATFORM_NAME = process.platform === 'darwin' ? 'mac' : process.platform === 'win32' ? 'windows' : 'linux';

const ERROR_STATUS = {
  'invalid argument': 400,
  'invalid selector': 400,
  'invalid session id': 404,
  'no such alert': 404,
  'no such cookie': 404,
  'no such element': 404,
  'no such frame': 404,
  'no such shadow root': 404,
  'no such window': 404,
  'unknown command': 404,
  'unknown method': 405,
  'timeout': 408,
  'script timeout': 500,
  'javascript error': 500,
  'unsupported operation': 501,
};

class WdError extends Error {
  constructor(code, message) {
    super(message);
    this.wdCode = code;
  }
}

function mergeCaps(body) {
  const caps = body?.capabilities ?? {};
  const always = caps.alwaysMatch ?? {};
  const first = Array.isArray(caps.firstMatch) && caps.firstMatch.length ? caps.firstMatch[0] : {};
  return { ...always, ...first };
}

function readJsonBody(req) {
  return new Promise((resolve, reject) => {
    let raw = '';
    req.on('data', (c) => { raw += c; });
    req.on('end', () => {
      if (!raw) return resolve({});
      try { resolve(JSON.parse(raw)); } catch (e) { reject(new WdError('invalid argument', e.message)); }
    });
    req.on('error', reject);
  });
}

function sendJson(res, status, value) {
  const buf = Buffer.from(JSON.stringify({ value }));
  res.writeHead(status, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-cache', 'content-length': buf.length });
  res.end(buf);
}

function sendError(res, err) {
  const code = err?.wdCode ?? 'unknown error';
  const status = ERROR_STATUS[code] ?? 500;
  sendJson(res, status, { error: code, message: String(err?.message ?? err), stacktrace: '' });
}

function toRemoteValue(v) {
  if (v === undefined) return { type: 'undefined' };
  if (v === null) return { type: 'null' };
  if (typeof v === 'boolean') return { type: 'boolean', value: v };
  if (typeof v === 'string') return { type: 'string', value: v };
  if (typeof v === 'number') {
    if (Number.isNaN(v)) return { type: 'number', value: 'NaN' };
    if (Object.is(v, -0)) return { type: 'number', value: '-0' };
    if (v === Infinity) return { type: 'number', value: 'Infinity' };
    if (v === -Infinity) return { type: 'number', value: '-Infinity' };
    return { type: 'number', value: v };
  }
  if (Array.isArray(v)) return { type: 'array', value: v.map(toRemoteValue) };
  if (typeof v === 'object') return { type: 'object', value: Object.entries(v).map(([k, val]) => [k, toRemoteValue(val)]) };
  return { type: 'object' };
}

function fromBidiArg(a) {
  if (!a || typeof a !== 'object') return a;
  switch (a.type) {
    case 'undefined': return undefined;
    case 'null': return null;
    case 'boolean':
    case 'string': return a.value;
    case 'number':
      if (a.value === 'NaN') return NaN;
      if (a.value === '-0') return -0;
      if (a.value === 'Infinity') return Infinity;
      if (a.value === '-Infinity') return -Infinity;
      return Number(a.value);
    case 'bigint': return BigInt(a.value);
    case 'array': return (a.value ?? []).map(fromBidiArg);
    case 'object': return Object.fromEntries((a.value ?? []).map(([k, v]) => [k, fromBidiArg(v)]));
    default: return a.value;
  }
}

export async function startWdspecBridge({ endpoint, browserPid = 0, proxy = null } = {}) {
  const { chromium } = requireBench('playwright-core');
  const { WebSocketServer } = requireBench('ws');
  const browser = await chromium.connectOverCDP(endpoint, { timeout: 15000 });
  const sessions = new Map();
  let port = 0;

  async function createSession(requestedCaps = {}) {
    const id = crypto.randomUUID();
    const ctxOpts = {
      viewport: { width: 800, height: 600 },
      ignoreHTTPSErrors: true,
      ...(proxy ? { proxy: { server: `http://127.0.0.1:${proxy.port}`, bypass: '<-loopback>' } } : {}),
    };
    const ctx = await browser.newContext(ctxOpts);
    const s = {
      id,
      ctx,
      pages: new Map(),
      pageIds: new WeakMap(),
      frameIds: new WeakMap(),
      framesById: new Map(),
      currentWindowId: null,
      currentFrame: null,
      timeouts: { script: 30000, pageLoad: 300000, implicit: 0 },
      elements: new Map(),
      shadows: new Map(),
      lastAlert: null,
      subs: new Set(),
      wsClients: new Set(),
      cdp: new WeakMap(),
    };
    const registerFrame = (frame) => {
      let fid = s.frameIds.get(frame);
      if (!fid) {
        fid = crypto.randomUUID();
        s.frameIds.set(frame, fid);
        s.framesById.set(fid, frame);
      }
      return fid;
    };
    const emit = (method, params) => {
      if (!s.subs.has(method) && !s.subs.has(method.split('.')[0])) return;
      const msg = JSON.stringify({ type: 'event', method, params });
      for (const ws of s.wsClients) if (ws.readyState === 1) ws.send(msg);
    };
    const attachPage = (page) => {
      const wid = registerFrame(page.mainFrame());
      s.pages.set(wid, page);
      s.pageIds.set(page, wid);
      if (!s.currentWindowId) {
        s.currentWindowId = wid;
        s.currentFrame = page.mainFrame();
      }
      page.on('dialog', (d) => { s.lastAlert = d; });
      page.on('frameattached', (f) => {
        const fid = registerFrame(f);
        emit('browsingContext.contextCreated', { context: fid, parent: f.parentFrame() ? registerFrame(f.parentFrame()) : null, url: f.url(), userContext: 'default' });
      });
      page.on('load', () => {
        emit('browsingContext.load', { context: wid, navigation: null, timestamp: Date.now(), url: page.url() });
      });
      page.on('domcontentloaded', () => {
        emit('browsingContext.domContentLoaded', { context: wid, navigation: null, timestamp: Date.now(), url: page.url() });
      });
      page.on('close', () => {
        s.pages.delete(wid);
        if (s.currentWindowId === wid) {
          const next = s.pages.entries().next().value;
          s.currentWindowId = next ? next[0] : null;
          s.currentFrame = next ? next[1].mainFrame() : null;
        }
        emit('browsingContext.contextDestroyed', { context: wid, parent: null, url: 'about:blank', userContext: 'default' });
      });
      return wid;
    };
    ctx.on('page', attachPage);
    const page = await ctx.newPage();
    attachPage(page);
    sessions.set(id, s);
    const caps = {
      browserName: 'pyro',
      browserVersion: '0.1',
      platformName: PLATFORM_NAME,
      acceptInsecureCerts: true,
      pageLoadStrategy: 'normal',
      timeouts: { ...s.timeouts },
      'pyro:processID': browserPid,
      ...(requestedCaps.webSocketUrl ? { webSocketUrl: `ws://127.0.0.1:${port}/session/${id}` } : {}),
    };
    return { session: s, capabilities: caps };
  }

  async function deleteSession(id) {
    const s = sessions.get(id);
    if (!s) return;
    sessions.delete(id);
    for (const ws of s.wsClients) try { ws.close(); } catch {}
    await s.ctx.close().catch(() => {});
  }

  function getSession(id) {
    const s = sessions.get(id);
    if (!s) throw new WdError('invalid session id', `No session ${id}`);
    return s;
  }

  function currentPage(s) {
    const p = s.currentWindowId && s.pages.get(s.currentWindowId);
    if (!p) throw new WdError('no such window', 'Current window is closed');
    return p;
  }

  function currentFrame(s) {
    currentPage(s);
    if (!s.currentFrame || s.currentFrame.isDetached()) s.currentFrame = currentPage(s).mainFrame();
    return s.currentFrame;
  }

  async function cdpFor(s, page) {
    let cdp = s.cdp.get(page);
    if (!cdp) {
      cdp = await s.ctx.newCDPSession(page);
      s.cdp.set(page, cdp);
    }
    return cdp;
  }

  async function findElements(s, { using, value }, rootHandle, multiple) {
    const frame = currentFrame(s);
    try {
      const rootEl = rootHandle ? s.elements.get(rootHandle) : null;
      if (rootHandle && !rootEl) throw new WdError('no such element', `No element ${rootHandle}`);
      const handle = await frame.evaluateHandle(
        ([el, u, v, m]) => {
          const r = el ?? document;
          const pick = (all) => {
            if (u === 'css selector' || u === 'tag name') return all ? [...r.querySelectorAll(v)] : r.querySelector(v);
            if (u === 'link text') { const a = [...r.querySelectorAll('a')].filter((x) => x.textContent.trim() === v); return all ? a : a[0] ?? null; }
            if (u === 'partial link text') { const a = [...r.querySelectorAll('a')].filter((x) => x.textContent.includes(v)); return all ? a : a[0] ?? null; }
            if (u === 'xpath') {
              const snap = document.evaluate(v, r, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
              if (!all) return snap.snapshotLength ? snap.snapshotItem(0) : null;
              const out = []; for (let i = 0; i < snap.snapshotLength; i++) out.push(snap.snapshotItem(i)); return out;
            }
            throw new Error(`invalid selector:${u}`);
          };
          return pick(m);
        },
        [rootEl, using, value, multiple],
      );
      if (!multiple) {
        const isNull = await handle.evaluate((x) => x == null);
        if (isNull) { await handle.dispose(); throw new WdError('no such element', `Unable to locate element: ${using}=${value}`); }
        const id = crypto.randomUUID();
        s.elements.set(id, handle);
        return { [ELEMENT_KEY]: id };
      }
      const len = await handle.evaluate((arr) => arr.length);
      const out = [];
      for (let i = 0; i < len; i++) {
        const item = await handle.evaluateHandle((arr, idx) => arr[idx], i);
        const id = crypto.randomUUID();
        s.elements.set(id, item);
        out.push({ [ELEMENT_KEY]: id });
      }
      await handle.dispose();
      return out;
    } catch (e) {
      if (e instanceof WdError) throw e;
      throw new WdError('invalid selector', e.message);
    }
  }

  function unwrapArgs(s, args) {
    if (!Array.isArray(args)) return [];
    return args.map((a) => {
      if (a && typeof a === 'object' && a[ELEMENT_KEY]) {
        const h = s.elements.get(a[ELEMENT_KEY]);
        if (!h) throw new WdError('stale element reference', 'Element no longer exists');
        return h;
      }
      return a;
    });
  }

  function getEl(s, id) {
    const h = s.elements.get(id);
    if (!h) throw new WdError('no such element', `No element ${id}`);
    return h;
  }

  async function handleClassic(method, pathname, body) {
    if (method === 'GET' && pathname === '/status') return { ready: true, message: 'pyro wdspec bridge' };
    if (method === 'POST' && pathname === '/session') {
      const { session, capabilities } = await createSession(mergeCaps(body));
      return { sessionId: session.id, capabilities };
    }
    const m = pathname.match(/^\/session\/([^/]+)(\/.*)?$/);
    if (!m) throw new WdError('unknown command', `${method} ${pathname}`);
    const sid = m[1], rest = m[2] ?? '';
    if (method === 'DELETE' && rest === '') { await deleteSession(sid); return null; }
    const s = getSession(sid);

    if (method === 'GET' && rest === '/url') return currentPage(s).url();
    if (method === 'POST' && rest === '/url') {
      await currentPage(s).goto(body.url, { waitUntil: 'load', timeout: s.timeouts.pageLoad });
      s.currentFrame = currentPage(s).mainFrame();
      return null;
    }
    if (method === 'POST' && rest === '/back') { await currentPage(s).goBack({ timeout: s.timeouts.pageLoad }); return null; }
    if (method === 'POST' && rest === '/forward') { await currentPage(s).goForward({ timeout: s.timeouts.pageLoad }); return null; }
    if (method === 'POST' && rest === '/refresh') { await currentPage(s).reload({ timeout: s.timeouts.pageLoad }); return null; }
    if (method === 'GET' && rest === '/title') return currentPage(s).title();
    if (method === 'GET' && rest === '/source') return currentPage(s).content();
    if (method === 'GET' && rest === '/timeouts') return { ...s.timeouts };
    if (method === 'POST' && rest === '/timeouts') {
      for (const k of ['script', 'pageLoad', 'implicit']) if (typeof body[k] === 'number') s.timeouts[k] = body[k];
      return null;
    }
    if (method === 'GET' && rest === '/window') { currentPage(s); return s.currentWindowId; }
    if (method === 'GET' && rest === '/window/handles') return [...s.pages.keys()];
    if (method === 'POST' && rest === '/window') {
      const p = s.pages.get(body.handle);
      if (!p) throw new WdError('no such window', `No window ${body.handle}`);
      s.currentWindowId = body.handle;
      s.currentFrame = p.mainFrame();
      return null;
    }
    if (method === 'DELETE' && rest === '/window') {
      const p = currentPage(s);
      await p.close();
      return [...s.pages.keys()];
    }
    if (method === 'POST' && rest === '/window/new') {
      const p = await s.ctx.newPage();
      return { handle: s.pageIds.get(p), type: body.type === 'window' ? 'window' : 'tab' };
    }
    if (method === 'GET' && rest === '/window/rect') {
      const vp = currentPage(s).viewportSize() ?? { width: 800, height: 600 };
      return { x: 0, y: 0, width: vp.width, height: vp.height };
    }
    if (method === 'POST' && rest === '/window/rect') {
      const vp = currentPage(s).viewportSize() ?? { width: 800, height: 600 };
      await currentPage(s).setViewportSize({ width: body.width ?? vp.width, height: body.height ?? vp.height });
      const next = currentPage(s).viewportSize() ?? vp;
      return { x: body.x ?? 0, y: body.y ?? 0, width: next.width, height: next.height };
    }
    if (method === 'POST' && rest === '/frame') {
      const page = currentPage(s);
      if (body.id == null) { s.currentFrame = page.mainFrame(); return null; }
      const frames = currentFrame(s).childFrames();
      if (typeof body.id === 'number') {
        if (!frames[body.id]) throw new WdError('no such frame', `No child frame ${body.id}`);
        s.currentFrame = frames[body.id];
        return null;
      }
      if (body.id?.[ELEMENT_KEY]) {
        const el = getEl(s, body.id[ELEMENT_KEY]);
        const f = await (await el.asElement())?.contentFrame();
        if (!f) throw new WdError('no such frame', 'Element is not a frame');
        s.currentFrame = f;
        return null;
      }
      throw new WdError('invalid argument', 'Invalid frame id');
    }
    if (method === 'POST' && rest === '/frame/parent') {
      const p = currentFrame(s).parentFrame();
      if (p) s.currentFrame = p;
      return null;
    }
    if (method === 'POST' && rest === '/execute/sync') {
      const f = currentFrame(s);
      const args = unwrapArgs(s, body.args);
      try {
        return await f.evaluate(([src, a]) => (new Function('...arguments', src))(...a), [body.script, args]);
      } catch (e) {
        throw new WdError('javascript error', e.message);
      }
    }
    if (method === 'POST' && rest === '/execute/async') {
      const f = currentFrame(s);
      const args = unwrapArgs(s, body.args);
      try {
        return await f.evaluate(([src, a]) => new Promise((resolve) => { (new Function('...arguments', src))(...a, resolve); }), [body.script, args]);
      } catch (e) {
        throw new WdError('javascript error', e.message);
      }
    }
    if (method === 'POST' && rest === '/element') return findElements(s, body, null, false);
    if (method === 'POST' && rest === '/elements') return findElements(s, body, null, true);
    if (method === 'GET' && rest === '/element/active') {
      const h = await currentFrame(s).evaluateHandle(() => document.activeElement);
      const id = crypto.randomUUID();
      s.elements.set(id, h);
      return { [ELEMENT_KEY]: id };
    }
    const em = rest.match(/^\/element\/([^/]+)(\/.*)$/);
    if (em) {
      const eid = em[1], sub = em[2];
      if (method === 'POST' && sub === '/element') return findElements(s, body, eid, false);
      if (method === 'POST' && sub === '/elements') return findElements(s, body, eid, true);
      const h = getEl(s, eid);
      if (method === 'GET' && sub === '/text') return h.evaluate((el) => el.innerText ?? el.textContent ?? '');
      if (method === 'GET' && sub === '/name') return h.evaluate((el) => el.tagName.toLowerCase());
      if (method === 'GET' && sub.startsWith('/attribute/')) return h.evaluate((el, n) => el.getAttribute(n), decodeURIComponent(sub.slice('/attribute/'.length)));
      if (method === 'GET' && sub.startsWith('/property/')) return h.evaluate((el, n) => el[n] ?? null, decodeURIComponent(sub.slice('/property/'.length)));
      if (method === 'GET' && sub.startsWith('/css/')) return h.evaluate((el, n) => getComputedStyle(el).getPropertyValue(n), decodeURIComponent(sub.slice('/css/'.length)));
      if (method === 'GET' && sub === '/rect') return h.evaluate((el) => { const r = el.getBoundingClientRect(); return { x: r.x, y: r.y, width: r.width, height: r.height }; });
      if (method === 'GET' && sub === '/enabled') return h.evaluate((el) => !el.disabled);
      if (method === 'GET' && sub === '/selected') return h.evaluate((el) => Boolean(el.checked ?? el.selected));
      if (method === 'GET' && sub === '/displayed') return h.evaluate((el) => { const cs = getComputedStyle(el); return cs.display !== 'none' && cs.visibility !== 'hidden'; });
      if (method === 'POST' && sub === '/click') { await h.asElement().click(); return null; }
      if (method === 'POST' && sub === '/clear') { await h.asElement().fill(''); return null; }
      if (method === 'POST' && sub === '/value') { await h.asElement().type(String(body.text ?? '')); return null; }
      if (method === 'GET' && sub === '/screenshot') return (await h.asElement().screenshot({ type: 'png' })).toString('base64');
      if (method === 'GET' && (sub === '/computedrole' || sub === '/computedlabel')) {
        const cdp = await cdpFor(s, currentPage(s));
        const obj = await h.evaluateHandle((el) => el);
        const remote = obj._objectId ?? null;
        if (remote) {
          const { nodes } = await cdp.send('Accessibility.getPartialAXTree', { objectId: remote, fetchRelatives: false });
          return sub === '/computedrole' ? (nodes?.[0]?.role?.value ?? '') : (nodes?.[0]?.name?.value ?? '');
        }
        return '';
      }
    }
    if (method === 'GET' && rest === '/cookie') return s.ctx.cookies();
    if (method === 'GET' && rest.startsWith('/cookie/')) {
      const name = decodeURIComponent(rest.slice('/cookie/'.length));
      const c = (await s.ctx.cookies()).find((x) => x.name === name);
      if (!c) throw new WdError('no such cookie', `No cookie ${name}`);
      return c;
    }
    if (method === 'POST' && rest === '/cookie') {
      const c = body.cookie ?? {};
      await s.ctx.addCookies([{ name: c.name, value: c.value, url: currentPage(s).url(), path: c.path ?? '/', httpOnly: !!c.httpOnly, secure: !!c.secure }]);
      return null;
    }
    if (method === 'DELETE' && rest === '/cookie') { await s.ctx.clearCookies(); return null; }
    if (method === 'DELETE' && rest.startsWith('/cookie/')) {
      const name = decodeURIComponent(rest.slice('/cookie/'.length));
      const all = await s.ctx.cookies();
      await s.ctx.clearCookies();
      const kept = all.filter((x) => x.name !== name);
      if (kept.length) await s.ctx.addCookies(kept);
      return null;
    }
    if (method === 'GET' && rest === '/screenshot') return (await currentPage(s).screenshot({ type: 'png' })).toString('base64');
    if (method === 'POST' && rest === '/print') {
      const cdp = await cdpFor(s, currentPage(s));
      const res = await cdp.send('Page.printToPDF', {
        paperWidth: (body.page?.width ?? 21.59) / 2.54,
        paperHeight: (body.page?.height ?? 27.94) / 2.54,
        marginTop: (body.margin?.top ?? 1) / 2.54,
        marginBottom: (body.margin?.bottom ?? 1) / 2.54,
        marginLeft: (body.margin?.left ?? 1) / 2.54,
        marginRight: (body.margin?.right ?? 1) / 2.54,
        printBackground: Boolean(body.background),
        scale: body.scale ?? 1,
      });
      return res.data;
    }
    if (method === 'GET' && rest === '/alert/text') {
      if (!s.lastAlert) throw new WdError('no such alert', 'No alert open');
      return s.lastAlert.message();
    }
    if (method === 'POST' && rest === '/alert/accept') {
      if (!s.lastAlert) throw new WdError('no such alert', 'No alert open');
      const d = s.lastAlert; s.lastAlert = null; await d.accept(); return null;
    }
    if (method === 'POST' && rest === '/alert/dismiss') {
      if (!s.lastAlert) throw new WdError('no such alert', 'No alert open');
      const d = s.lastAlert; s.lastAlert = null; await d.dismiss(); return null;
    }
    if (method === 'POST' && rest === '/actions') return null;
    if (method === 'DELETE' && rest === '/actions') return null;
    throw new WdError('unknown command', `${method} ${pathname}`);
  }

  async function handleBidi(ws, state, msg) {
    const { id, method, params = {} } = msg;
    const ok = (result) => ws.send(JSON.stringify({ type: 'success', id, result }));
    const err = (code, message) => ws.send(JSON.stringify({ type: 'error', id, error: code, message: String(message), stacktrace: '' }));
    try {
      if (method === 'session.status') return ok({ ready: true, message: 'pyro wdspec bridge' });
      if (method === 'session.new') {
        const { session, capabilities } = await createSession(mergeCaps(params));
        state.session = session;
        session.wsClients.add(ws);
        return ok({ sessionId: session.id, capabilities });
      }
      const s = state.session;
      if (!s) return err('invalid session id', 'No active BiDi session');
      if (method === 'session.end') { await deleteSession(s.id); state.session = null; return ok({}); }
      if (method === 'session.subscribe') { for (const ev of params.events ?? []) s.subs.add(ev); return ok({ subscription: crypto.randomUUID() }); }
      if (method === 'session.unsubscribe') { for (const ev of params.events ?? []) s.subs.delete(ev); return ok({}); }
      if (method === 'browsingContext.getTree') {
        const nodeOf = (f, depth) => ({
          context: s.frameIds.get(f) ?? crypto.randomUUID(),
          url: f.url(),
          userContext: 'default',
          parent: f.parentFrame() ? (s.frameIds.get(f.parentFrame()) ?? null) : null,
          children: depth === 0 ? [] : f.childFrames().map((c) => nodeOf(c, depth == null ? null : depth - 1)),
        });
        const roots = params.root ? [s.framesById.get(params.root)].filter(Boolean) : [...s.pages.values()].map((p) => p.mainFrame());
        if (params.root && !roots.length) return err('no such frame', `No context ${params.root}`);
        return ok({ contexts: roots.map((r) => nodeOf(r, params.maxDepth ?? null)) });
      }
      if (method === 'browsingContext.create') {
        const p = await s.ctx.newPage();
        return ok({ context: s.pageIds.get(p) });
      }
      if (method === 'browsingContext.close') {
        const p = s.pages.get(params.context);
        if (!p) return err('no such frame', `No context ${params.context}`);
        await p.close();
        return ok({});
      }
      if (method === 'browsingContext.navigate') {
        const f = s.framesById.get(params.context);
        if (!f) return err('no such frame', `No context ${params.context}`);
        const waitUntil = params.wait === 'interactive' ? 'domcontentloaded' : params.wait === 'complete' ? 'load' : 'commit';
        await f.goto(params.url, { waitUntil, timeout: s.timeouts.pageLoad });
        return ok({ navigation: crypto.randomUUID(), url: f.url() });
      }
      if (method === 'browsingContext.reload') {
        const p = s.pages.get(params.context);
        if (!p) return err('no such frame', `No context ${params.context}`);
        await p.reload({ waitUntil: 'load', timeout: s.timeouts.pageLoad });
        return ok({ navigation: crypto.randomUUID(), url: p.url() });
      }
      if (method === 'browsingContext.activate') {
        const p = s.pages.get(params.context);
        if (!p) return err('no such frame', `No context ${params.context}`);
        await p.bringToFront();
        return ok({});
      }
      if (method === 'browsingContext.setViewport') {
        const p = s.pages.get(params.context);
        if (!p) return err('no such frame', `No context ${params.context}`);
        if (params.viewport) await p.setViewportSize(params.viewport);
        return ok({});
      }
      if (method === 'browsingContext.captureScreenshot') {
        const p = s.pages.get(params.context);
        if (!p) return err('no such frame', `No context ${params.context}`);
        return ok({ data: (await p.screenshot({ type: 'png' })).toString('base64') });
      }
      if (method === 'browsingContext.print') {
        const p = s.pages.get(params.context);
        if (!p) return err('no such frame', `No context ${params.context}`);
        const cdp = await cdpFor(s, p);
        const r = await cdp.send('Page.printToPDF', { printBackground: Boolean(params.background), scale: params.scale ?? 1 });
        return ok({ data: r.data });
      }
      if (method === 'script.evaluate' || method === 'script.callFunction') {
        const targetId = params.target?.context ?? s.currentWindowId;
        const f = s.framesById.get(targetId);
        if (!f) return err('no such frame', `No context ${targetId}`);
        const realm = targetId;
        try {
          const val = method === 'script.evaluate'
            ? await f.evaluate((expr) => (0, eval)(expr), params.expression)
            : await f.evaluate(([decl, args]) => (0, eval)(`(${decl})`)(...args), [params.functionDeclaration, (params.arguments ?? []).map(fromBidiArg)]);
          return ok({ type: 'success', realm, result: toRemoteValue(val) });
        } catch (e) {
          return ok({ type: 'exception', realm, exceptionDetails: { text: String(e.message ?? e), lineNumber: 0, columnNumber: 0, exception: toRemoteValue(String(e.message ?? e)), stackTrace: { callFrames: [] } } });
        }
      }
      if (method === 'script.getRealms') {
        const realms = [...s.framesById.entries()].map(([fid, f]) => ({ realm: fid, origin: (() => { try { return new URL(f.url()).origin; } catch { return 'null'; } })(), type: 'window', context: fid }));
        return ok({ realms });
      }
      if (method === 'storage.getCookies') {
        const cookies = await s.ctx.cookies();
        return ok({ cookies: cookies.map((c) => ({ name: c.name, value: { type: 'string', value: c.value }, domain: c.domain, path: c.path, size: c.name.length + c.value.length, httpOnly: c.httpOnly, secure: c.secure, sameSite: (c.sameSite ?? 'none').toLowerCase() })), partitionKey: {} });
      }
      if (method === 'storage.setCookie') {
        const c = params.cookie ?? {};
        await s.ctx.addCookies([{ name: c.name, value: c.value?.value ?? '', domain: c.domain ?? 'web-platform.test', path: c.path ?? '/', httpOnly: !!c.httpOnly, secure: !!c.secure }]);
        return ok({ partitionKey: {} });
      }
      if (method === 'storage.deleteCookies') { await s.ctx.clearCookies(); return ok({ partitionKey: {} }); }
      if (method === 'permissions.setPermission') {
        const cdp = await cdpFor(s, currentPage(s));
        await cdp.send('Browser.setPermission', { permission: { name: params.descriptor?.name }, setting: params.state, origin: params.origin });
        return ok({});
      }
      if (method === 'emulation.setGeolocationOverride') {
        const cdp = await cdpFor(s, currentPage(s));
        await cdp.send('Emulation.setGeolocationOverride', params.coordinates ?? {});
        return ok({});
      }
      return err('unknown command', `Unsupported BiDi method: ${method}`);
    } catch (e) {
      return err(e?.wdCode ?? 'unknown error', e?.message ?? e);
    }
  }

  const server = http.createServer(async (req, res) => {
    try {
      const u = new URL(req.url, 'http://127.0.0.1');
      const body = (req.method === 'POST' || req.method === 'PUT') ? await readJsonBody(req) : {};
      const value = await handleClassic(req.method, u.pathname, body);
      sendJson(res, 200, value);
    } catch (e) {
      sendError(res, e);
    }
  });

  const wss = new WebSocketServer({ noServer: true });
  server.on('upgrade', (req, socket, head) => {
    const u = new URL(req.url, 'http://127.0.0.1');
    const m = u.pathname.match(/^\/session(?:\/([^/]+))?$/);
    if (!m) { socket.destroy(); return; }
    wss.handleUpgrade(req, socket, head, (ws) => {
      const session = m[1] ? sessions.get(m[1]) : null;
      const state = { session };
      if (session) session.wsClients.add(ws);
      ws.on('message', (raw) => {
        let msg;
        try { msg = JSON.parse(String(raw)); } catch { return; }
        handleBidi(ws, state, msg);
      });
      ws.on('close', () => { state.session?.wsClients.delete(ws); });
    });
  });

  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  port = server.address().port;

  return {
    port,
    url: `http://127.0.0.1:${port}`,
    async close() {
      for (const id of [...sessions.keys()]) await deleteSession(id);
      wss.close();
      await new Promise((r) => server.close(r));
      await browser.close().catch(() => {});
    },
  };
}
