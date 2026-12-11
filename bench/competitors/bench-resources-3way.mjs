import { execFileSync, spawn } from 'node:child_process';
import { writeFile } from 'node:fs/promises';
import http from 'node:http';
import net from 'node:net';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright-core';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PYRO_BIN = path.resolve(__dirname, '../../target/release/pyro');
const CHROME_SERVE = path.resolve(__dirname, '../playwright-suite/chrome-serve');
const LIGHTPANDA_BIN = process.env.LIGHTPANDA_BIN || 'lightpanda';
const SAMPLER_BIN = path.resolve(__dirname, '../rss-sampler/target/release/rss-sampler');
const OUT_PATH = process.argv.includes('--out')
  ? path.resolve(process.argv[process.argv.indexOf('--out') + 1])
  : null;

const HTML = `<!doctype html><html><head><title>HTTP Bench</title></head><body><h1>OK</h1><script>window.__sum = Array.from({length: 100}, (_, i) => i).reduce((a,b) => a+b, 0);</script></body></html>`;

const server = http.createServer((req, res) => {
  res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
  res.end(HTML);
});
await new Promise((r) => server.listen(0, '127.0.0.1', r));
const { port: httpPort } = server.address();
const url = `http://127.0.0.1:${httpPort}/`;

function getFreePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.listen(0, '127.0.0.1', () => {
      const { port } = srv.address();
      srv.close(() => resolve(port));
    });
    srv.on('error', reject);
  });
}

function median(arr) {
  const s = [...arr].sort((a, b) => a - b);
  return Number((s.length % 2 ? s[(s.length - 1) >> 1] : (s[s.length / 2 - 1] + s[s.length / 2]) / 2).toFixed(2));
}

async function runSample(name, bin, extraArgs = []) {
  const port = await getFreePort();
  const proc = spawn(bin, ['serve', '--host', '127.0.0.1', '--port', String(port), ...extraArgs], {
    stdio: ['ignore', 'ignore', 'ignore'],
    detached: true,
  });
  const samplerOut = `/tmp/rss-sampler-${name}-${port}.json`;
  let samplerProc = null;
  try {
    const deadline = Date.now() + 15000;
    while (Date.now() < deadline) {
      try {
        const r = await fetch(`http://127.0.0.1:${port}/json/version`);
        if (r.ok) break;
      } catch {}
      await new Promise((r) => setTimeout(r, 20));
    }

    samplerProc = spawn(SAMPLER_BIN, [String(proc.pid), samplerOut, '20'], {
      stdio: 'ignore',
    });

    const browser = await chromium.connectOverCDP(`http://127.0.0.1:${port}`);
    const ctx = await browser.newContext();
    const page = await ctx.newPage();
    await page.goto(url);

    const tNav0 = performance.now();
    for (let i = 0; i < 50; i++) {
      await page.goto(url);
    }
    const nav50Ms = performance.now() - tNav0;
    await ctx.close();

    const tCtx0 = performance.now();
    for (let i = 0; i < 20; i++) {
      const c = await browser.newContext();
      const p = await c.newPage();
      await p.goto(url);
      await c.close();
    }
    const ctx20Ms = performance.now() - tCtx0;

    await browser.close().catch(() => {});
    if (samplerProc.exitCode === null) {
      samplerProc.kill('SIGTERM');
      await new Promise((r) => samplerProc.once('exit', r));
    }

    const lines = execFileSync('cat', [samplerOut], { encoding: 'utf8' })
      .trim()
      .split('\n')
      .filter(Boolean)
      .map((l) => l.trim().split(/\s+/).map(Number));
    const maxResidentKib = Math.max(0, ...lines.map((x) => x[1] || 0));
    const last = lines[lines.length - 1] ?? [0, 0, 0, 0, 0, 0];
    const first = lines[0] ?? [0, 0, 0, 0, 0, 0];
    const peakRssMb = Number((maxResidentKib / 1024).toFixed(1));
    const totalCpuMs = Number((((last[3] - first[3]) + (last[4] - first[4])) / 1e6).toFixed(2));
    return { nav50Ms, ctx20Ms, peakRssMb, totalCpuMs };
  } finally {
    try { process.kill(-proc.pid, 'SIGKILL'); } catch {}
    try { execFileSync('rm', ['-f', samplerOut]); } catch {}
  }
}

try {
  const engines = [
    ['pyro', PYRO_BIN, []],
    ['chrome', CHROME_SERVE, []],
    ['lightpanda', LIGHTPANDA_BIN, ['--log-level', 'error']],
  ];
  const acc = Object.fromEntries(engines.map(([n]) => [n, { nav50: [], ctx20: [], rss: [], cpu: [] }]));

  for (let r = 0; r < 3; r++) {
    const order = r % 2 === 0 ? engines : [...engines].reverse();
    for (const [name, bin, args] of order) {
      const res = await runSample(name, bin, args);
      acc[name].nav50.push(res.nav50Ms);
      acc[name].ctx20.push(res.ctx20Ms);
      acc[name].rss.push(res.peakRssMb);
      acc[name].cpu.push(res.totalCpuMs);
    }
  }

  const results = engines.map(([name]) => ({
    engine: name,
    nav50WallMs: median(acc[name].nav50),
    ctx20WallMs: median(acc[name].ctx20),
    totalCpuMs: median(acc[name].cpu),
    peakRssMb: median(acc[name].rss),
  }));
  console.table(results);
  if (OUT_PATH) await writeFile(OUT_PATH, JSON.stringify({ rounds: 3, results }, null, 2));
} finally {
  server.close();
}
