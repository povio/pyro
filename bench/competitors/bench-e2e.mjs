import { spawn } from 'node:child_process';
import { writeFile } from 'node:fs/promises';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium as pwChromium } from 'playwright-core';
import { chromium as rwChromium } from 'rustwright';
import { chromium as pyroChromium } from '../../packages/pyro/src/wright/index.ts';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PYRO_BIN = path.resolve(__dirname, '../../target/release/pyro');
const CHROME_BIN = `${process.env.HOME}/Library/Caches/ms-playwright/chromium_headless_shell-1217/chrome-headless-shell-mac-arm64/chrome-headless-shell`;
const OUT_PATH = process.argv.includes('--out')
  ? path.resolve(process.argv[process.argv.indexOf('--out') + 1])
  : null;

const REPS = 5;
const WARMUP = 1;

const ROWS_HTML = Array.from({ length: 200 }, (_, i) => `<tr class="item"><td>Row ${i}</td></tr>`).join('');
const HTML = `<!doctype html>
<html>
<head><title>E2E Bench</title></head>
<body>
  <form onsubmit="event.preventDefault(); document.getElementById('out').textContent='Saved: ' + document.getElementById('inp').value;">
    <label for="inp">Name</label>
    <input id="inp" type="text" />
    <button id="save" type="submit">Save</button>
  </form>
  <div id="out" role="status">idle</div>
  <table><tbody>${ROWS_HTML}</tbody></table>
</body>
</html>`;

function stats(arr) {
  const s = [...arr].sort((a, b) => a - b);
  const med = s.length % 2 ? s[(s.length - 1) >> 1] : (s[s.length / 2 - 1] + s[s.length / 2]) / 2;
  const p95 = s[Math.min(s.length - 1, Math.ceil(s.length * 0.95) - 1)];
  return { medianMs: Number(med.toFixed(2)), p95Ms: Number(p95.toFixed(2)) };
}

const server = http.createServer((req, res) => {
  res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
  res.end(HTML);
});
await new Promise((r) => server.listen(0, '127.0.0.1', r));
const { port } = server.address();
const url = `http://127.0.0.1:${port}/`;

async function benchBrowser(name, browserFactory) {
  const { browser, cleanup } = await browserFactory();
  const times = [];
  try {
    for (let i = 0; i < WARMUP + REPS; i++) {
      const t0 = performance.now();
      const ctx = await browser.newContext();
      const page = await ctx.newPage();
      await page.goto(url);
      let status;
      let count;
      if (typeof page.locator === 'function') {
        await page.locator('#inp').fill('Ada');
        await page.locator('#save').click();
        status = await page.locator('#out').textContent();
        count = await page.locator('tr.item').count();
      } else {
        await page.fill('#inp', 'Ada');
        await page.click('#save');
        status = await page.textContent('#out');
        count = await page.evaluate(() => document.querySelectorAll('tr.item').length);
      }
      if (status !== 'Saved: Ada' || count !== 200) {
        throw new Error(`${name} assertion failed: status=${status} count=${count}`);
      }
      await ctx.close();
      const dt = performance.now() - t0;
      if (i >= WARMUP) times.push(dt);
    }
  } finally {
    await browser.close().catch(() => {});
    if (cleanup) await cleanup();
  }
  return { driver: name, ...stats(times) };
}

try {
  const results = [];

  results.push(
    await benchBrowser('@povio/pyro/wright (Pyro)', async () => {
      const browser = await pyroChromium.launch({ executablePath: PYRO_BIN });
      return { browser };
    }),
  );

  results.push(
    await benchBrowser('playwright-core (Chrome)', async () => {
      const browser = await pwChromium.launch({ executablePath: CHROME_BIN, headless: true });
      return { browser };
    }),
  );

  results.push(
    await benchBrowser('rustwright (Chrome)', async () => {
      const browser = await rwChromium.launch({ executablePath: CHROME_BIN, headless: true });
      return { browser };
    }),
  );

  console.table(results);
  if (OUT_PATH) {
    await writeFile(OUT_PATH, JSON.stringify({ reps: REPS, warmup: WARMUP, results }, null, 2));
  }
} finally {
  server.close();
}
