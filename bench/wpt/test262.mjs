// test262 runner for run.mjs --kind test262: discovers WPT's test262 files with their exact manifest URLs
// (.test262.html, .test262.strict.html, .test262-module.html) and executes them inside isolated iframe realms
// over a persistent `pyro serve` CDP session.
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import path from 'node:path';
import { areaOf, requireBench } from './lib.mjs';

export const TEST262_DIRS = ['third_party/test262/test', 'infrastructure/test262'];
const NON_TEST_DIRS = new Set(['.git', 'harness', 'resources', 'support', 'tools']);

/** Parses test262 `/*--- ... ---*\/` YAML frontmatter. Returns null if absent. */
export function parseFrontmatter(src) {
  const m = src.match(/\/\*---([\s\S]*?)---\*\//);
  if (!m) return null;
  const cleaned = m[1].replace(/[\x7f-\x9f]/g, ' ').trim();
  if (!cleaned) return { flags: [], includes: [], negative: null, features: [] };
  let parsed = null;
  try {
    parsed = globalThis.Bun?.YAML ? Bun.YAML.parse(cleaned) : null;
  } catch {}
  if (!parsed || typeof parsed !== 'object') {
    // Minimal fallback for unusual YAML scalars if Bun.YAML fails.
    parsed = {};
    const flags = cleaned.match(/^flags:\s*\[([^\]]*)\]/m);
    if (flags) parsed.flags = flags[1].split(',').map((s) => s.trim()).filter(Boolean);
    const inc = cleaned.match(/^includes:\s*\[([^\]]*)\]/m);
    if (inc) parsed.includes = inc[1].split(',').map((s) => s.trim()).filter(Boolean);
    const negType = cleaned.match(/^negative:[\s\S]*?^\s+type:\s*(\S+)/m);
    const negPhase = cleaned.match(/^negative:[\s\S]*?^\s+phase:\s*(\S+)/m);
    if (negType || negPhase) parsed.negative = { ...(negPhase ? { phase: negPhase[1] } : {}), ...(negType ? { type: negType[1] } : {}) };
  }
  return {
    flags: Array.isArray(parsed.flags) ? parsed.flags.map(String) : [],
    includes: Array.isArray(parsed.includes) ? parsed.includes.map(String) : [],
    negative: parsed.negative && typeof parsed.negative === 'object' ? parsed.negative : null,
    features: Array.isArray(parsed.features) ? parsed.features.map(String) : [],
  };
}

function walkJs(dir, out = []) {
  let entries;
  try { entries = fs.readdirSync(dir, { withFileTypes: true }); } catch { return out; }
  for (const e of entries) {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) {
      if (!NON_TEST_DIRS.has(e.name)) walkJs(p, out);
    } else if (e.name.endsWith('.js') && !e.name.endsWith('_FIXTURE.js')) {
      out.push(p);
    }
  }
  return out;
}

/** Discovers test262 tests using WPT's exact manifest URL mapping. */
export function discoverTest262(wpt, dirs) {
  const tests = [];
  const seen = new Set();
  for (const d of dirs) {
    for (const f of walkJs(path.join(wpt, d))) {
      const rel = path.relative(wpt, f).split(path.sep).join('/');
      if (seen.has(rel) || !rel.split('/').slice(0, -1).includes('test262')) continue;
      seen.add(rel);
      const src = fs.readFileSync(f, 'utf8');
      const fm = parseFrontmatter(src);
      if (!fm) continue;
      const isModule = fm.flags.includes('module');
      const isStrict = fm.flags.includes('onlyStrict');
      const suffix = isModule ? '.test262-module.html' : isStrict ? '.test262.strict.html' : '.test262.html';
      tests.push({
        dir: areaOf(rel),
        url: rel.replace(/\.js$/, suffix),
        file: rel,
        long: false,
        strict: isStrict,
        module: isModule,
        raw: fm.flags.includes('raw'),
        async: fm.flags.includes('async'),
        includes: fm.includes,
        negative: fm.negative,
      });
    }
  }
  tests.sort((a, b) => (a.url < b.url ? -1 : 1));
  return { tests, excluded: {} };
}

/** Checks whether an execution outcome satisfies a test's negative expectation. */
export function checkTest262Outcome(negative, errorInfo) {
  if (!negative) {
    if (!errorInfo) return { pass: true, msg: '' };
    return { pass: false, msg: errorInfo.message || errorInfo.name || 'unexpected error' };
  }
  if (!errorInfo) return { pass: false, msg: `expected ${negative.phase ?? ''} ${negative.type ?? 'error'}, got none`.trim() };
  if (negative.type && errorInfo.name !== negative.type && !String(errorInfo.message).includes(negative.type)) {
    return { pass: false, msg: `expected ${negative.type}, got ${errorInfo.name || errorInfo.message}` };
  }
  return { pass: true, msg: '' };
}

function freePort() {
  return new Promise((resolve, reject) => {
    const s = net.createServer();
    s.once('error', reject);
    s.listen(0, '127.0.0.1', () => { const p = s.address().port; s.close(() => resolve(p)); });
  });
}

function startStaticServer(wpt) {
  const srv = http.createServer((req, res) => {
    const pathname = decodeURIComponent((req.url ?? '/').split('?')[0]);
    if (pathname === '/runner.html') {
      const html = '<!doctype html><meta charset="utf-8"><body></body>';
      res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
      res.end(html);
      return;
    }
    const full = path.resolve(wpt, '.' + pathname);
    if (!full.startsWith(wpt + path.sep) || !fs.existsSync(full) || fs.statSync(full).isDirectory()) {
      res.writeHead(404);
      res.end('Not found');
      return;
    }
    res.writeHead(200, { 'content-type': full.endsWith('.js') ? 'text/javascript; charset=utf-8' : 'application/octet-stream' });
    fs.createReadStream(full).pipe(res);
  });
  return new Promise((resolve) => srv.listen(0, '127.0.0.1', () => resolve({ server: srv, port: srv.address().port })));
}

// Evaluates one test262 script inside a fresh isolated iframe realm on runner.html.
async function runInPage(page, { file, code, preamble, isModule, isAsync, timeout }) {
  return page.evaluate(({ file, code, preamble, isModule, isAsync, timeout }) => {
    return new Promise((resolve) => {
      const iframe = document.createElement('iframe');
      iframe.style.display = 'none';
      document.body.appendChild(iframe);
      const win = iframe.contentWindow;
      const cleanup = (res) => {
        clearTimeout(timer);
        try { iframe.remove(); } catch {}
        resolve(res);
      };
      let settled = false;
      let captured = null;
      const done = (res) => { if (!settled) { settled = true; cleanup(res); } };
      const timer = setTimeout(() => done({ timeout: true }), timeout);

      const recordError = (err, msg) => {
        if (captured) return;
        const name = err?.name || (typeof msg === 'string' && msg.match(/^(\w*Error):/)?.[1]) || 'Error';
        const message = err?.message || String(msg || err || 'Error');
        captured = { name, message };
      };
      win.addEventListener('error', (ev) => {
        recordError(ev.error, ev.message);
        ev.preventDefault();
      });
      win.addEventListener('unhandledrejection', (ev) => {
        recordError(ev.reason, ev.reason);
        ev.preventDefault();
      });

      const makeRealm = (w) => ({
        global: w,
        evalScript(src) { return w.eval(src); },
        createRealm() {
          const f = w.document.createElement('iframe');
          f.style.display = 'none';
          w.document.body.appendChild(f);
          return makeRealm(f.contentWindow);
        },
        detachArrayBuffer(ab) {
          try { return w.structuredClone(ab, { transfer: [ab] }); } catch { return undefined; }
        },
        gc() {},
      });
      win.$262 = makeRealm(win);

      let asyncDone = false;
      if (isAsync) {
        win.$DONE = (err) => {
          if (asyncDone) return;
          asyncDone = true;
          if (err !== undefined && err !== null && err !== false) {
            recordError(err, typeof err === 'string' ? err : err?.message ?? String(err));
          }
          done({ error: captured });
        };
      }

      const runClassic = (src) => {
        const s = win.document.createElement('script');
        s.textContent = src;
        win.document.head.appendChild(s);
      };

      try {
        for (const p of preamble) {
          runClassic(p);
          if (captured) return done({ error: captured });
        }
        if (isModule) {
          const s = win.document.createElement('script');
          s.type = 'module';
          s.src = '/' + file;
          s.onload = () => {
            if (!isAsync || captured) return done({ error: captured });
          };
          s.onerror = () => {
            if (!captured) recordError(new SyntaxError('Module load/parse/resolution error'), 'Module error');
            done({ error: captured });
          };
          win.document.head.appendChild(s);
        } else {
          runClassic(code);
          if (!isAsync || captured) done({ error: captured });
        }
      } catch (e) {
        recordError(e, e?.message);
        done({ error: captured });
      }
    });
  }, { file, code, preamble, isModule, isAsync, timeout });
}

/** Runs test262 tests in parallel worker pages over a persistent `pyro serve` CDP server. */
export async function runTest262Suite({ wpt, bin, tests, jobs = 8, timeout = 10000, label = 'test262' }) {
  const { chromium } = requireBench('playwright-core');
  const staticSrv = await startStaticServer(wpt);
  const harnessDir = path.join(wpt, 'third_party', 'test262', 'harness');
  const harnessCache = new Map();
  const readHarness = (name) => {
    if (harnessCache.has(name)) return harnessCache.get(name);
    const p = path.join(harnessDir, name);
    const src = fs.existsSync(p) ? fs.readFileSync(p, 'utf8') : '';
    harnessCache.set(name, src);
    return src;
  };

  let child = null, browser = null;
  const killBrowser = () => {
    if (child) { try { process.kill(-child.pid, 'SIGKILL'); } catch {} child = null; }
  };
  async function startBrowser() {
    killBrowser();
    const port = await freePort();
    child = spawn(bin, ['serve', '--host', '127.0.0.1', '--port', String(port), '--log-level', 'error', '--cdp-max-connections', '64'], {
      stdio: 'ignore',
      detached: true,
      env: { ...process.env, LIGHTPANDA_DISABLE_TELEMETRY: 'true', PYRO_PARENT_PID: String(process.pid) },
    });
    for (let i = 0; i < 1000; i++) {
      try {
        const r = await fetch(`http://127.0.0.1:${port}/json/version`);
        if (r.ok) {
          browser = await chromium.connectOverCDP(`http://127.0.0.1:${port}`, { timeout: 15000 });
          return;
        }
      } catch {}
      await new Promise((r) => setTimeout(r, 10));
    }
    throw new Error('pyro serve did not start for test262');
  }

  let restarting = null;
  const ensureBrowser = async () => {
    if (!restarting) restarting = startBrowser().finally(() => { restarting = null; });
    return restarting;
  };

  await ensureBrowser();
  const runnerUrl = `http://127.0.0.1:${staticSrv.port}/runner.html`;
  const results = [];
  let next = 0, done = 0, restarts = 0;
  const t0 = Date.now();

  async function worker() {
    let ctx = null, page = null, runsOnPage = 0;
    const resetPage = async () => {
      if (ctx) await ctx.close().catch(() => {});
      ctx = page = null;
      runsOnPage = 0;
    };
    while (next < tests.length) {
      const t = tests[next++];
      const testStart = Date.now();
      let status = 'complete', error, pass = false, msg = '';
      try {
        if (restarting) await restarting;
        if (!page || runsOnPage >= 250) {
          await resetPage();
          ctx = await browser.newContext();
          page = await ctx.newPage();
          await page.goto(runnerUrl, { waitUntil: 'load', timeout });
        }
        runsOnPage++;
        const src = fs.readFileSync(path.join(wpt, t.file), 'utf8');
        const code = t.strict && !t.raw ? `"use strict";\n${src}` : src;
        const preamble = t.raw ? [] : [readHarness('sta.js'), readHarness('assert.js'), ...t.includes.map(readHarness)].filter(Boolean);
        const outcome = await Promise.race([
          runInPage(page, { file: t.file, code, preamble, isModule: t.module, isAsync: t.async, timeout }),
          new Promise((r) => setTimeout(() => r({ timeout: true }), timeout + 5000)),
        ]);
        if (outcome.timeout) {
          status = 'timeout';
          error = `timed out after ${timeout} ms`;
          await resetPage();
        } else {
          const checked = checkTest262Outcome(t.negative, outcome.error);
          pass = checked.pass;
          msg = checked.msg;
        }
      } catch (e) {
        status = 'error';
        error = String(e.message ?? e).split('\n')[0].slice(0, 200);
        await resetPage();
        if (/ECONNREFUSED|has been closed|Target page, context or browser has been closed/.test(error)) {
          restarts++;
          await ensureBrowser();
        }
      }
      results.push({
        dir: t.dir,
        url: t.url,
        status,
        ms: Date.now() - testStart,
        ...(error ? { error } : {}),
        subtests: status === 'complete' ? [{ name: 'test262', status: pass ? 'Pass' : 'Fail', msg: msg.slice(0, 200) }] : [],
      });
      if (++done % 500 === 0) console.error(`${label}: ${done}/${tests.length} (${((Date.now() - t0) / 1000).toFixed(0)} s)`);
    }
    await resetPage();
  }

  try {
    await Promise.all(Array.from({ length: Math.min(jobs, Math.max(1, tests.length)) }, () => worker()));
    return { results, browserCpuS: 0, restarts, watchdogKills: 0 };
  } finally {
    await browser?.close().catch(() => {});
    killBrowser();
    await new Promise((r) => staticSrv.server.close(r));
  }
}
