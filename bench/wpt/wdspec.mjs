// wdspec (WebDriver Classic & BiDi pytest) runner for run.mjs --kind wdspec (and shared by aamtest.mjs).
import { execFile, spawn } from 'node:child_process';
import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';
import { areaOf } from './lib.mjs';
import { startWdspecBridge } from './wdspec-bridge.mjs';
import { pythonFor } from './wptserve.mjs';

const execFileAsync = promisify(execFile);

export const WDSPEC_DIRS = ['webdriver', 'infrastructure'];
const NON_TEST_DIRS = new Set(['.git', 'resources', 'support', 'tools', 'conftest']);

export function walkPy(dir, out = []) {
  let entries;
  try { entries = fs.readdirSync(dir, { withFileTypes: true }); } catch { return out; }
  for (const e of entries) {
    const p = path.join(dir, e.name);
    if (e.isDirectory()) {
      if (!NON_TEST_DIRS.has(e.name)) walkPy(p, out);
    } else if (e.name.endsWith('.py') && e.name !== '__init__.py' && e.name !== 'conftest.py') {
      out.push(p);
    }
  }
  return out;
}

/** WPT manifest `name_is_webdriver`: .py files under webdriver/<sub...> or infrastructure/webdriver/<sub...>. */
export function isWdspecPath(rel) {
  const parts = rel.split('/');
  const base = parts[parts.length - 1];
  if (!base.endsWith('.py') || base === '__init__.py' || base === 'conftest.py') return false;
  if (parts.some((p) => NON_TEST_DIRS.has(p))) return false;
  return (parts[0] === 'webdriver' && parts.length > 2) || (parts[0] === 'infrastructure' && parts[1] === 'webdriver' && parts.length > 3);
}

export function discoverWdspec(wpt, dirs) {
  const tests = [];
  const seen = new Set();
  for (const d of dirs) {
    for (const f of walkPy(path.join(wpt, d))) {
      const rel = path.relative(wpt, f).split(path.sep).join('/');
      if (seen.has(rel) || !isWdspecPath(rel)) continue;
      seen.add(rel);
      const head = fs.readFileSync(f, 'utf8').slice(0, 2048);
      const long = /^#\s*META:\s*timeout=long\b/m.test(head);
      tests.push({ dir: areaOf(rel), url: rel, long });
    }
  }
  tests.sort((a, b) => (a.url < b.url ? -1 : 1));
  return { tests, excluded: {} };
}

const unescapeXml = (s) => s.replace(/&(amp|lt|gt|quot|apos);/g, (_, e) => ({ amp: '&', lt: '<', gt: '>', quot: '"', apos: "'" }[e]));
const attr = (attrs, k) => {
  const m = attrs.match(new RegExp(`\\b${k}="([^"]*)"`));
  return m ? unescapeXml(m[1]) : '';
};

/** Parses pytest --junitxml output into bench/wpt subtests. */
export function parseJunitXml(xml) {
  const subtests = [];
  const re = /<testcase\b([^>]*?)(?:\/>|>([\s\S]*?)<\/testcase>)/g;
  for (const m of xml.matchAll(re)) {
    const attrs = m[1], body = m[2] ?? '';
    const name = attr(attrs, 'name') || 'test';
    const fail = body.match(/<(failure|error)\b([^>]*)>([\s\S]*?)<\/\1>/) ?? body.match(/<(failure|error)\b([^>]*)\/>/);
    const skip = body.match(/<skipped\b([^>]*)/);
    if (fail) {
      const msg = unescapeXml(attr(fail[2], 'message') || fail[3] || fail[1]).trim().slice(0, 200);
      subtests.push({ name, status: 'Fail', msg });
    } else if (skip) {
      const msg = unescapeXml(attr(skip[1], 'message')).trim().slice(0, 200);
      subtests.push({ name, status: 'Not Run', msg });
    } else {
      subtests.push({ name, status: 'Pass', msg: '' });
    }
  }
  return subtests;
}

function freePort() {
  return new Promise((resolve, reject) => {
    const s = net.createServer();
    s.once('error', reject);
    s.listen(0, '127.0.0.1', () => { const p = s.address().port; s.close(() => resolve(p)); });
  });
}

async function startPyroCdp(bin, wptserve) {
  const port = await freePort();
  const child = spawn(bin, ['serve', '--host', '127.0.0.1', '--port', String(port), '--log-level', 'error', '--cdp-max-connections', '64'], {
    stdio: 'ignore',
    detached: true,
    env: {
      ...process.env,
      LIGHTPANDA_DISABLE_TELEMETRY: 'true',
      PYRO_PARENT_PID: String(process.pid),
      PYRO_TEST_APIS: '1',
      ...(wptserve ? { PYRO_HOST_RESOLVER_RULES: 'MAP * 127.0.0.1' } : {}),
    },
  });
  for (let i = 0; i < 1000; i++) {
    try {
      const r = await fetch(`http://127.0.0.1:${port}/json/version`);
      if (r.ok) return { child, endpoint: `http://127.0.0.1:${port}`, pid: child.pid };
    } catch {}
    await new Promise((r) => setTimeout(r, 10));
  }
  try { process.kill(-child.pid, 'SIGKILL'); } catch {}
  throw new Error('pyro serve did not start for wdspec');
}

function buildWptserveConfig(wptserve) {
  const p = wptserve?.ports ?? { http: 8000, http2: 8001, https: 8443, https2: 8444, ws: 8888, wss: 8889, h2: 9000 };
  return {
    browser_host: 'web-platform.test',
    ports: { http: [p.http, p.http2], https: [p.https, p.https2], ws: [p.ws], wss: [p.wss], h2: [p.h2] },
    domains: {
      '': {
        '': 'web-platform.test',
        www: 'www.web-platform.test',
        www1: 'www1.web-platform.test',
        www2: 'www2.web-platform.test',
        'xn--n8j6ds53lwwkrqhv28a': 'xn--n8j6ds53lwwkrqhv28a.web-platform.test',
        'xn--lve-6lad': 'xn--lve-6lad.web-platform.test',
      },
      alt: { '': 'not-web-platform.test', www: 'www.not-web-platform.test' },
    },
  };
}

/** Runs pytest-based WPT suites (wdspec, aamtest) through wdspec-bridge.mjs and returns per-file results. */
export async function runPytestSuite({ wpt, bin, tests, jobs = 4, timeout = 15000, longTimeout = 45000, wptserve = null, proxy = null, label = 'wdspec' }) {
  const py = pythonFor(wpt);
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), `pyro-${label}-`));
  const browser = await startPyroCdp(bin, wptserve);
  const bridge = await startWdspecBridge({ endpoint: browser.endpoint, browserPid: browser.pid, proxy });
  const cfgPath = path.join(tmpDir, 'wdspec-config.json');
  fs.writeFileSync(cfgPath, JSON.stringify({
    host: '127.0.0.1',
    port: bridge.port,
    capabilities: { acceptInsecureCerts: true },
    timeout_multiplier: 1,
    target_platform: process.platform === 'darwin' ? 'mac' : process.platform === 'win32' ? 'windows' : 'linux',
    webdriver: { binary: bin, args: [] },
    wptserve: buildWptserveConfig(wptserve),
  }));

  const pythonPath = [
    path.join(wpt, 'tools', 'webdriver'),
    path.join(wpt, 'tools', 'wptrunner'),
    path.join(wpt, 'tools', 'third_party'),
    path.join(wpt, 'webdriver'),
    wpt,
    process.env.PYTHONPATH,
  ].filter(Boolean).join(path.delimiter);

  const results = [];
  let next = 0, done = 0;
  const t0 = Date.now();

  async function worker(wid) {
    while (next < tests.length) {
      const t = tests[next++];
      const limit = t.long ? longTimeout : timeout;
      const xmlPath = path.join(tmpDir, `junit-${wid}-${next}.xml`);
      const fileStart = Date.now();
      let status = 'complete', error, subtests = [];
      try {
        await execFileAsync(py, [
          '-m', 'pytest',
          '-q', '--tb=short', '-o', 'asyncio_mode=auto',
          `--junitxml=${xmlPath}`,
          path.join(wpt, t.url),
        ], {
          cwd: wpt,
          timeout: limit,
          maxBuffer: 8 << 20,
          env: { ...process.env, WDSPEC_CONFIG_FILE: cfgPath, PYTHONPATH: pythonPath, PYTHONDONTWRITEBYTECODE: '1' },
        }).catch((e) => {
          // pytest exits 1 on test failures and 5 when all tests are skipped; JUnit XML still holds the results.
          if (e.killed || e.signal === 'SIGTERM') { status = 'timeout'; error = `timed out after ${limit} ms`; }
          else if (!fs.existsSync(xmlPath)) throw e;
        });
        if (fs.existsSync(xmlPath)) subtests = parseJunitXml(fs.readFileSync(xmlPath, 'utf8'));
      } catch (e) {
        status = 'error';
        error = String(e.stderr || e.message || e).split('\n')[0].slice(0, 200);
      }
      results.push({ dir: t.dir, url: t.url, status, ms: Date.now() - fileStart, ...(error ? { error } : {}), subtests });
      if (++done % 50 === 0) console.error(`${label}: ${done}/${tests.length} (${((Date.now() - t0) / 1000).toFixed(0)} s)`);
    }
  }

  try {
    await Promise.all(Array.from({ length: Math.min(jobs, Math.max(1, tests.length)) }, (_, i) => worker(i)));
    return { results, browserCpuS: 0, restarts: 0, watchdogKills: 0 };
  } finally {
    await bridge.close().catch(() => {});
    try { process.kill(-browser.pid, 'SIGKILL'); } catch {}
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
}
