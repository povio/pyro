import { spawn } from 'node:child_process';
import { writeFile } from 'node:fs/promises';
import http from 'node:http';
import net from 'node:net';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium as pwChromium } from 'playwright-core';
import { chromium as pyroChromium } from '../../packages/pyro/src/wright/index.ts';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const argVal = (flag) => {
  const i = process.argv.indexOf(flag);
  return i >= 0 ? process.argv[i + 1] : null;
};
const PYRO_BIN = path.resolve(argVal('--pyro') ?? process.env.PYRO_BIN ?? path.resolve(__dirname, '../../target/release/pyro'));
const CHROME_SERVE = path.resolve(argVal('--chrome') ?? process.env.CHROME_SERVE ?? path.resolve(__dirname, '../playwright-suite/chrome-serve'));
const LIGHTPANDA_BIN = argVal('--lightpanda') ?? process.env.LIGHTPANDA_BIN ?? 'lightpanda';
const OUT_PATH = argVal('--out') ? path.resolve(argVal('--out')) : null;

const ROWS = Array.from(
  { length: 2000 },
  (_, i) =>
    `<tr class="row" data-k="${i % 7}"><td data-testid="cell-${i}">Item ${i}</td><td><button type="button" data-testid="btn-${i}">Pay ${i}</button></td></tr>`,
).join('');
const INPUTS = Array.from(
  { length: 500 },
  (_, i) =>
    `<label for="f-${i}">Field ${i}</label><input id="f-${i}" placeholder="Placeholder ${i}" title="Tip ${i}" type="text" />`,
).join('');
const CARDS = Array.from(
  { length: 200 },
  (_, i) => `<div class="card" data-testid="card-${i}"><span>Card ${i}</span><button type="button">Open ${i}</button></div>`,
).join('');

const HTML = `<!doctype html>
<html>
<head><title>Locators 3-Way</title></head>
<body>
  <form onsubmit="event.preventDefault(); document.getElementById('status').textContent='Saved ' + document.getElementById('f-0').value;">
    ${INPUTS}
    <button id="submit-btn" type="submit" onclick="document.getElementById('clicks').textContent = String(Number(document.getElementById('clicks').textContent) + 1)">Save Form</button>
  </form>
  <div id="status" role="status">idle</div>
  <div id="clicks">0</div>
  <div id="mut-root"></div>
  <div class="cards">${CARDS}</div>
  <table><tbody>${ROWS}</tbody></table>
</body>
</html>`;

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

async function startServe(bin, extra = []) {
  const port = await getFreePort();
  const proc = spawn(bin, ['serve', '--host', '127.0.0.1', '--port', String(port), ...extra], {
    stdio: ['ignore', 'ignore', 'ignore'],
    detached: true,
  });
  const deadline = Date.now() + 15000;
  while (Date.now() < deadline) {
    try {
      const r = await fetch(`http://127.0.0.1:${port}/json/version`);
      if (r.ok) break;
    } catch {}
    await new Promise((r) => setTimeout(r, 20));
  }
  return {
    port,
    close: () => {
      try { process.kill(-proc.pid, 'SIGKILL'); } catch {}
    },
  };
}

const SCENARIOS = [
  ['locator.getByRole.2k', (page) => page.getByRole('button', { name: 'Pay 1999' }).textContent()],
  ['locator.getByLabel.500', (page) => page.getByLabel('Field 499', { exact: true }).getAttribute('id')],
  ['locator.getByTestId', (page) => page.getByTestId('btn-1500').textContent()],
  ['locator.getByPlaceholder_title', (page) => page.getByPlaceholder('Placeholder 250').getAttribute('title')],
  ['locator.text_filter_or', (page) => page.locator('.card').filter({ hasText: 'Card 150' }).getByRole('button').textContent()],
  ['locator.xpath', (page) => page.locator('xpath=//*[@data-testid="btn-800"]').textContent()],
  ['locator.combinators', (page) => page.locator('tr.row').nth(3).locator('button').textContent()],
  ['locator.click', (page) => page.locator('#submit-btn').click()],
  ['locator.fill_reads', async (page) => { await page.locator('#f-0').fill('Ada'); return page.locator('#f-0').inputValue(); }],
  ['locator.aria_snapshot', (page) => page.locator('#status').ariaSnapshot()],
  ['dom.querySelectorAll.2k', (page) => page.evaluate(() => document.querySelectorAll('tr.row[data-k="3"] button').length)],
  [
    'dom.mutate.1k',
    (page) =>
      page.evaluate(() => {
        const root = document.getElementById('mut-root');
        const box = document.createElement('div');
        for (let i = 0; i < 1000; i++) {
          const p = document.createElement('p');
          p.className = 'm';
          p.textContent = 'n' + i;
          box.appendChild(p);
        }
        root.appendChild(box);
        const n = box.childNodes.length;
        box.remove();
        return n;
      }),
  ],
  [
    'dom.mutate.2k',
    (page) =>
      page.evaluate(() => {
        const root = document.getElementById('mut-root');
        const box = document.createElement('div');
        for (let i = 0; i < 2000; i++) {
          const p = document.createElement('p');
          p.className = 'm';
          p.textContent = 'n' + i;
          box.appendChild(p);
        }
        root.appendChild(box);
        const n = box.childNodes.length;
        box.remove();
        return n;
      }),
  ],
];

async function runEngine(name, connectFn) {
  const { browser, cleanup } = await connectFn();
  const out = {};
  try {
    const ctx = await browser.newContext();
    const page = await ctx.newPage();
    await page.goto(url);

    for (const [id, fn] of SCENARIOS) {
      try {
        await fn(page); // warmup + verify support
        const times = [];
        for (let i = 0; i < 10; i++) {
          const t0 = performance.now();
          await fn(page);
          times.push(performance.now() - t0);
        }
        out[id] = median(times);
      } catch (e) {
        out[id] = null;
      }
    }
    await ctx.close().catch(() => {});
  } finally {
    await browser.close().catch(() => {});
    if (cleanup) cleanup();
  }
  return out;
}

try {
  const pyroOut = await runEngine('pyro', async () => {
    process.env.PYRO_BIN = PYRO_BIN;
    const browser = await pyroChromium.launch({ executablePath: PYRO_BIN });
    return { browser };
  });

  const chromeSrv = await startServe(CHROME_SERVE);
  const chromeOut = await runEngine('chrome', async () => {
    const browser = await pwChromium.connectOverCDP(`http://127.0.0.1:${chromeSrv.port}`);
    return { browser, cleanup: chromeSrv.close };
  });

  const lpSrv = await startServe(LIGHTPANDA_BIN, ['--log-level', 'error']);
  const lpOut = await runEngine('lightpanda', async () => {
    const browser = await pwChromium.connectOverCDP(`http://127.0.0.1:${lpSrv.port}`);
    return { browser, cleanup: lpSrv.close };
  });

  const rows = SCENARIOS.map(([id]) => ({
    scenario: id,
    pyroMs: pyroOut[id],
    chromeMs: chromeOut[id],
    lightpandaMs: lpOut[id],
  }));
  console.table(rows);
  if (OUT_PATH) await writeFile(OUT_PATH, JSON.stringify({ reps: 10, warmup: 1, rows }, null, 2));
} finally {
  server.close();
}
