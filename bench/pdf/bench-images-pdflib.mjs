// Benchmark: PDF image embedding — Pyro (default / 300 dpi / 150 dpi) vs Chrome vs pdf-lib vs pdfkit.
//
// Measures Cold PDF (uncached/fresh print), Warm PDF (repeat print), full CDP
// `Page.printToPDF`, output PDF size, and /DCTDecode XObject count across six
// image-heavy workloads:
//   1. photo-grid-20:     20 distinct 1600x1200 JPEGs in object-fit: cover cards
//   2. oversized-hero-5:  5 distinct 3000x2000 JPEGs in 180x120px thumbnails
//   3. png-opaque-10:     10 distinct 1200x900 opaque RGB PNGs
//   4. png-alpha-10:      10 distinct 600x600 transparent RGBA PNGs
//   5. mixed-jpeg-png:    10 JPEGs (1200x900) + 10 transparent PNGs (600x600)
//   6. repeated-jpeg-50:  1 JPEG (1600x1200) drawn 50 times (XObject deduplication)
//
// Usage:
//   bun bench/pdf/bench-images-pdflib.mjs [--bin /abs/pyro] [--chrome /abs/chrome] [--reps 5] [--warmup 1] [--out out.json]

import { spawn } from 'node:child_process';
import { mkdir, rm, writeFile } from 'node:fs/promises';
import http from 'node:http';
import net from 'node:net';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import jpeg from 'jpeg-js';
import { PDFDocument, clip, endPath, popGraphicsState, pushGraphicsState, rectangle } from 'pdf-lib';
import PDFKitDocument from 'pdfkit';
import { PNG } from 'pngjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const args = Object.fromEntries(
  process.argv.slice(2).reduce((acc, a, i, all) => (a.startsWith('--') ? [...acc, [a.slice(2), all[i + 1]]] : acc), []),
);

const PYRO_BIN = path.resolve(args.bin ?? path.resolve(__dirname, '../../target/release/pyro'));
const CHROME_BIN = args.chrome ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const REPS = Math.max(1, Number(args.reps ?? 5));
const WARMUP = Math.max(0, Number(args.warmup ?? 1));
const OUT_PATH = args.out ? path.resolve(args.out) : null;

// Letter page at 96 CSS px/in (816x1056 CSS px = 612x792 pt).
const PAGE_W_PX = 816;
const PAGE_H_PX = 1056;
const PX_TO_PT = 0.75;

function makeJpeg(width, height, seed) {
  const data = Buffer.allocUnsafe(width * height * 4);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const idx = (y * width + x) * 4;
      data[idx] = (x * 3 + seed * 37) & 0xff;
      data[idx + 1] = (y * 5 + seed * 73) & 0xff;
      data[idx + 2] = ((x ^ y) * 2 + seed * 19) & 0xff;
      data[idx + 3] = 255;
    }
  }
  return Buffer.from(jpeg.encode({ data, width, height }, 85).data);
}

function makeOpaquePng(width, height, seed) {
  const png = new PNG({ width, height, colorType: 2 });
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const idx = (y * width + x) * 4;
      png.data[idx] = (x * 3 + seed * 31) & 0xff;
      png.data[idx + 1] = (y * 5 + seed * 59) & 0xff;
      png.data[idx + 2] = ((x ^ y) * 2 + seed * 17) & 0xff;
      png.data[idx + 3] = 255;
    }
  }
  return PNG.sync.write(png, { colorType: 2 });
}

function makeTransparentPng(width, height, seed) {
  const png = new PNG({ width, height });
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const idx = (y * width + x) * 4;
      png.data[idx] = (x * 2 + seed * 41) & 0xff;
      png.data[idx + 1] = (y * 2 + seed * 29) & 0xff;
      png.data[idx + 2] = 180;
      png.data[idx + 3] = ((x + y) & 1) === 0 ? 180 : 96;
    }
  }
  return PNG.sync.write(png);
}

function countOccurrences(buf, needle) {
  const needleBuf = Buffer.from(needle);
  let count = 0;
  let pos = 0;
  while ((pos = buf.indexOf(needleBuf, pos)) !== -1) {
    count++;
    pos += needleBuf.length;
  }
  return count;
}

function stats(values) {
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  const median = sorted.length % 2 === 0 ? (sorted[mid - 1] + sorted[mid]) / 2 : sorted[mid];
  const p95 = sorted[Math.min(sorted.length - 1, Math.ceil(sorted.length * 0.95) - 1)];
  return { median, p95, min: sorted[0], max: sorted[sorted.length - 1] };
}

function buildWorkloads() {
  const gridAssets = new Map();
  const gridItems = [];
  for (let i = 0; i < 20; i++) {
    const name = `grid-${i}.jpg`;
    gridAssets.set(name, { bytes: makeJpeg(1600, 1200, i + 1), type: 'image/jpeg', kind: 'jpg', width: 1600, height: 1200 });
    gridItems.push({ name, x: (i % 4) * 180 + 40, y: Math.floor(i / 4) * 140 + 40, w: 160, h: 120, cover: true });
  }

  const heroAssets = new Map();
  const heroItems = [];
  for (let i = 0; i < 5; i++) {
    const name = `hero-${i}.jpg`;
    heroAssets.set(name, { bytes: makeJpeg(3000, 2000, i + 50), type: 'image/jpeg', kind: 'jpg', width: 3000, height: 2000 });
    heroItems.push({ name, x: 40, y: 40 + i * 150, w: 180, h: 120, cover: true });
  }

  const pngOpaqueAssets = new Map();
  const pngOpaqueItems = [];
  for (let i = 0; i < 10; i++) {
    const name = `opng-${i}.png`;
    pngOpaqueAssets.set(name, { bytes: makeOpaquePng(1200, 900, i + 10), type: 'image/png', kind: 'png', width: 1200, height: 900 });
    pngOpaqueItems.push({ name, x: (i % 3) * 240 + 30, y: Math.floor(i / 3) * 180 + 30, w: 180, h: 135, cover: true });
  }

  const pngAlphaAssets = new Map();
  const pngAlphaItems = [];
  for (let i = 0; i < 10; i++) {
    const name = `apng-${i}.png`;
    pngAlphaAssets.set(name, { bytes: makeTransparentPng(600, 600, i + 30), type: 'image/png', kind: 'png', width: 600, height: 600 });
    pngAlphaItems.push({ name, x: (i % 3) * 240 + 30, y: Math.floor(i / 3) * 180 + 30, w: 150, h: 150, cover: false });
  }

  const mixedAssets = new Map();
  const mixedPages = [[], []];
  for (let i = 0; i < 10; i++) {
    const jpgName = `mix-${i}.jpg`;
    mixedAssets.set(jpgName, { bytes: makeJpeg(1200, 900, i + 100), type: 'image/jpeg', kind: 'jpg', width: 1200, height: 900 });
    mixedPages[0].push({ name: jpgName, x: (i % 3) * 240 + 30, y: Math.floor(i / 3) * 190 + 30, w: 200, h: 150, cover: true });

    const pngName = `mix-${i}.png`;
    mixedAssets.set(pngName, { bytes: makeTransparentPng(600, 600, i + 200), type: 'image/png', kind: 'png', width: 600, height: 600 });
    mixedPages[1].push({ name: pngName, x: (i % 3) * 240 + 30, y: Math.floor(i / 3) * 190 + 30, w: 150, h: 150, cover: false });
  }

  const repAssets = new Map([
    ['rep.jpg', { bytes: makeJpeg(1600, 1200, 77), type: 'image/jpeg', kind: 'jpg', width: 1600, height: 1200 }],
  ]);
  const repItems = [];
  for (let i = 0; i < 50; i++) {
    repItems.push({ name: 'rep.jpg', x: (i % 5) * 150 + 20, y: Math.floor(i / 5) * 100 + 20, w: 130, h: 85, cover: true });
  }

  const toHtml = (pages, tag = '') => {
    const suffix = tag ? `?v=${tag}` : '';
    const pageDivs = pages
      .map(
        (items) =>
          `<div class="pz-page" style="position:relative;width:${PAGE_W_PX}px;height:${PAGE_H_PX}px;overflow:hidden;page-break-after:always">` +
          items
            .map(
              (it) =>
                `<img src="/${it.name}${suffix}" style="position:absolute;left:${it.x}px;top:${it.y}px;width:${it.w}px;height:${it.h}px;object-fit:${it.cover ? 'cover' : 'contain'};display:block">`,
            )
            .join('') +
          `</div>`,
      )
      .join('');
    return `<!doctype html><html><body style="margin:0">${pageDivs}</body></html>`;
  };

  return [
    { name: 'photo-grid-20', assets: gridAssets, pages: [gridItems], toHtml },
    { name: 'oversized-hero-5', assets: heroAssets, pages: [heroItems], toHtml },
    { name: 'png-opaque-10', assets: pngOpaqueAssets, pages: [pngOpaqueItems], toHtml },
    { name: 'png-alpha-10', assets: pngAlphaAssets, pages: [pngAlphaItems], toHtml },
    { name: 'mixed-jpeg-png', assets: mixedAssets, pages: mixedPages, toHtml },
    { name: 'repeated-jpeg-50', assets: repAssets, pages: [repItems], toHtml },
  ];
}

async function runPdfLib(workload) {
  const doc = await PDFDocument.create();
  const embedded = new Map();
  for (const [name, asset] of workload.assets) {
    embedded.set(name, asset.kind === 'jpg' ? await doc.embedJpg(asset.bytes) : await doc.embedPng(asset.bytes));
  }
  const pageW = PAGE_W_PX * PX_TO_PT;
  const pageH = PAGE_H_PX * PX_TO_PT;
  for (const items of workload.pages) {
    const page = doc.addPage([pageW, pageH]);
    for (const it of items) {
      const img = embedded.get(it.name);
      const boxW = it.w * PX_TO_PT;
      const boxH = it.h * PX_TO_PT;
      const boxX = it.x * PX_TO_PT;
      const boxY = pageH - it.y * PX_TO_PT - boxH;
      const scale = it.cover ? Math.max(boxW / img.width, boxH / img.height) : Math.min(boxW / img.width, boxH / img.height);
      const drawW = img.width * scale;
      const drawH = img.height * scale;
      const drawX = boxX + (boxW - drawW) / 2;
      const drawY = boxY + (boxH - drawH) / 2;

      page.pushOperators(pushGraphicsState(), rectangle(boxX, boxY, boxW, boxH), clip(), endPath());
      page.drawImage(img, { x: drawX, y: drawY, width: drawW, height: drawH });
      page.pushOperators(popGraphicsState());
    }
  }
  return Buffer.from(await doc.save());
}

function runPdfKit(workload) {
  return new Promise((resolve, reject) => {
    const doc = new PDFKitDocument({ autoFirstPage: false, compress: true });
    const chunks = [];
    doc.on('data', (c) => chunks.push(c));
    doc.on('end', () => resolve(Buffer.concat(chunks)));
    doc.on('error', reject);

    const pageW = PAGE_W_PX * PX_TO_PT;
    const pageH = PAGE_H_PX * PX_TO_PT;
    for (const items of workload.pages) {
      doc.addPage({ size: [pageW, pageH], margin: 0 });
      for (const it of items) {
        const asset = workload.assets.get(it.name);
        const boxW = it.w * PX_TO_PT;
        const boxH = it.h * PX_TO_PT;
        const boxX = it.x * PX_TO_PT;
        const boxY = it.y * PX_TO_PT;
        const scale = it.cover ? Math.max(boxW / asset.width, boxH / asset.height) : Math.min(boxW / asset.width, boxH / asset.height);
        const drawW = asset.width * scale;
        const drawH = asset.height * scale;
        const drawX = boxX + (boxW - drawW) / 2;
        const drawY = boxY + (boxH - drawH) / 2;

        doc.save();
        doc.rect(boxX, boxY, boxW, boxH).clip();
        doc.image(asset.bytes, drawX, drawY, { width: drawW, height: drawH });
        doc.restore();
      }
    }
    doc.end();
  });
}

async function freePort() {
  return new Promise((resolve, reject) => {
    const s = net.createServer();
    s.listen(0, '127.0.0.1', () => {
      const { port } = s.address();
      s.close(() => resolve(port));
    });
    s.on('error', reject);
  });
}

async function waitForCdp(port, name) {
  const url = `http://127.0.0.1:${port}/json/version`;
  for (let i = 0; i < 200; i++) {
    try {
      const res = await fetch(url);
      if (res.ok) return await res.json();
    } catch {}
    await new Promise((r) => setTimeout(r, 25));
  }
  throw new Error(`${name} did not become ready`);
}

class CdpClient {
  constructor(wsUrl) {
    this.ws = new WebSocket(wsUrl);
    this.nextId = 1;
    this.pending = new Map();
    this.events = new Map();
    this.ready = new Promise((resolve, reject) => {
      this.ws.addEventListener('open', resolve, { once: true });
      this.ws.addEventListener('error', reject, { once: true });
    });
    this.ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data));
      if (msg.id) {
        const p = this.pending.get(msg.id);
        if (p) {
          this.pending.delete(msg.id);
          if (msg.error) p.reject(new Error(msg.error.message ?? JSON.stringify(msg.error)));
          else p.resolve(msg.result);
        }
      } else if (msg.method) {
        const waiters = this.events.get(msg.method);
        if (waiters && waiters.length) {
          this.events.set(msg.method, []);
          for (const w of waiters) w(msg.params);
        }
      }
    });
  }
  async send(method, params = {}, sessionId) {
    await this.ready;
    const id = this.nextId++;
    const payload = sessionId ? { id, method, params, sessionId } : { id, method, params };
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify(payload));
    });
  }
  waitFor(method) {
    return new Promise((resolve) => {
      const list = this.events.get(method) ?? [];
      list.push(resolve);
      this.events.set(method, list);
    });
  }
  close() {
    this.ws.close();
  }
}

async function navigateFresh(cdp, sessionId, url) {
  const blankLoaded = cdp.waitFor('Page.loadEventFired');
  await cdp.send('Page.navigate', { url: 'about:blank' }, sessionId);
  await blankLoaded;

  const loaded = cdp.waitFor('Page.loadEventFired');
  await cdp.send('Page.navigate', { url }, sessionId);
  await loaded;
  await cdp.send(
    'Runtime.evaluate',
    {
      expression: `Promise.all(Array.from(document.images).map(img => img.complete ? Promise.resolve() : new Promise(r => { img.onload = r; img.onerror = r; })))`,
      awaitPromise: true,
    },
    sessionId,
  );
}

async function printOnce(cdp, sessionId, imageDpi) {
  const params = {
    paperWidth: 8.5,
    paperHeight: 11,
    marginTop: 0,
    marginBottom: 0,
    marginLeft: 0,
    marginRight: 0,
    printBackground: true,
    preferCSSPageSize: true,
  };
  if (imageDpi !== null) params.imageDpi = imageDpi;

  const t0 = performance.now();
  const res = await cdp.send('Page.printToPDF', params, sessionId);
  const cdpMs = performance.now() - t0;
  const ms = res.pyro?.ms ?? {};
  const engineMs = ms.paint !== undefined ? (ms.paint ?? 0) + (ms.pdf ?? 0) : cdpMs;
  return { pdf: Buffer.from(res.data, 'base64'), engineMs, cdpMs };
}

async function main() {
  const chromeProfile = `/tmp/pyro-bench-chrome-${process.pid}`;
  await mkdir(chromeProfile, { recursive: true });

  const workloads = buildWorkloads();
  let activeWorkload = workloads[0];

  const server = http.createServer((req, res) => {
    const [reqPath, query = ''] = (req.url ?? '/').split('?');
    if (reqPath === '/index.html') {
      const tag = new URLSearchParams(query).get('tag') ?? '';
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(activeWorkload.toHtml(activeWorkload.pages, tag));
      return;
    }
    const asset = activeWorkload.assets.get(reqPath.slice(1));
    if (asset) {
      res.writeHead(200, { 'Content-Type': asset.type });
      res.end(asset.bytes);
      return;
    }
    res.writeHead(404);
    res.end('not found');
  });

  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const httpPort = server.address().port;
  const pyroPort = await freePort();
  const chromePort = await freePort();

  const pyro = spawn(
    PYRO_BIN,
    ['serve', '--host', '127.0.0.1', '--port', String(pyroPort), '--log-level', 'error'],
    { stdio: ['ignore', 'ignore', 'inherit'] },
  );
  const chrome = spawn(
    CHROME_BIN,
    [
      '--headless=new',
      `--remote-debugging-port=${chromePort}`,
      `--user-data-dir=${chromeProfile}`,
      '--no-first-run',
      '--no-default-browser-check',
      '--disable-gpu',
      '--no-sandbox',
      'about:blank',
    ],
    { stdio: ['ignore', 'ignore', 'ignore'] },
  );

  let pyroCdp;
  let chromeCdp;
  try {
    const [pyroVer, chromeVer] = await Promise.all([waitForCdp(pyroPort, 'pyro'), waitForCdp(chromePort, 'chrome')]);
    pyroCdp = new CdpClient(pyroVer.webSocketDebuggerUrl);
    chromeCdp = new CdpClient(chromeVer.webSocketDebuggerUrl);

    const { targetId: pyroTid } = await pyroCdp.send('Target.createTarget', { url: 'about:blank' });
    const { sessionId: pyroSid } = await pyroCdp.send('Target.attachToTarget', { targetId: pyroTid, flatten: true });
    await pyroCdp.send('Page.enable', {}, pyroSid);

    const { targetId: chromeTid } = await chromeCdp.send('Target.createTarget', { url: 'about:blank' });
    const { sessionId: chromeSid } = await chromeCdp.send('Target.attachToTarget', { targetId: chromeTid, flatten: true });
    await chromeCdp.send('Page.enable', {}, chromeSid);

    const pyroVariants = [
      { label: 'pyro (default)', dpi: null },
      { label: 'pyro (300 dpi)', dpi: 300 },
      { label: 'pyro (150 dpi)', dpi: 150 },
    ];

    const results = [];
    for (const w of workloads) {
      activeWorkload = w;

      const pdflibTimes = [];
      const pdfkitTimes = [];
      const chromeColdTimes = [];
      const chromeWarmTimes = [];
      let pdflibPdf = null;
      let pdfkitPdf = null;
      let chromePdf = null;
      const pyroData = Object.fromEntries(
        pyroVariants.map((v) => [v.label, { coldTimes: [], warmTimes: [], cdpTimes: [], size: 0, dct: 0 }]),
      );

      for (let r = 0; r < WARMUP + REPS; r++) {
        const t0 = performance.now();
        const libPdf = await runPdfLib(w);
        const libMs = performance.now() - t0;

        const t1 = performance.now();
        const kitPdf = await runPdfKit(w);
        const kitMs = performance.now() - t1;

        const chromeTag = `${w.name}-chrome-r${r}`;
        await navigateFresh(chromeCdp, chromeSid, `http://127.0.0.1:${httpPort}/index.html?tag=${encodeURIComponent(chromeTag)}`);
        const chromeCold = await printOnce(chromeCdp, chromeSid, null);
        const chromeWarm = await printOnce(chromeCdp, chromeSid, null);

        if (r >= WARMUP) {
          pdflibTimes.push(libMs);
          pdfkitTimes.push(kitMs);
          chromeColdTimes.push(chromeCold.cdpMs);
          chromeWarmTimes.push(chromeWarm.cdpMs);
          pdflibPdf = libPdf;
          pdfkitPdf = kitPdf;
          chromePdf = chromeCold.pdf;
        }

        for (const v of pyroVariants) {
          const tag = `${w.name}-${v.dpi ?? 'full'}-r${r}`;
          await navigateFresh(pyroCdp, pyroSid, `http://127.0.0.1:${httpPort}/index.html?tag=${encodeURIComponent(tag)}`);
          const cold = await printOnce(pyroCdp, pyroSid, v.dpi);
          const warm = await printOnce(pyroCdp, pyroSid, v.dpi);
          if (r >= WARMUP) {
            pyroData[v.label].coldTimes.push(cold.engineMs);
            pyroData[v.label].warmTimes.push(warm.engineMs);
            pyroData[v.label].cdpTimes.push(warm.cdpMs);
            pyroData[v.label].size = cold.pdf.length;
            pyroData[v.label].dct = countOccurrences(cold.pdf, '/DCTDecode');
          }
        }
      }

      const pdflibStats = stats(pdflibTimes);
      const pdfkitStats = stats(pdfkitTimes);
      const chromeColdStats = stats(chromeColdTimes);
      const chromeWarmStats = stats(chromeWarmTimes);
      const pdflibSize = pdflibPdf.length;

      const pushRow = (engine, coldMs, warmMs, cdpMs, sizeBytes, dctCount) => {
        results.push({
          workload: w.name,
          engine,
          coldMs: Number(coldMs.toFixed(2)),
          warmMs: Number(warmMs.toFixed(2)),
          cdpMs: Number(cdpMs.toFixed(2)),
          sizeKb: Number((sizeBytes / 1024).toFixed(1)),
          dctCount,
          vsChrome: Number((chromeColdStats.median / coldMs).toFixed(2)),
          vsPdfLib: Number((pdflibStats.median / coldMs).toFixed(2)),
          vsPdfKit: Number((pdfkitStats.median / coldMs).toFixed(2)),
          sizeVsPdfLib: Number((sizeBytes / pdflibSize).toFixed(2)),
        });
      };

      pushRow('chrome', chromeColdStats.median, chromeWarmStats.median, chromeWarmStats.median, chromePdf.length, countOccurrences(chromePdf, '/DCTDecode'));
      pushRow('pdf-lib', pdflibStats.median, pdflibStats.median, pdflibStats.median, pdflibSize, countOccurrences(pdflibPdf, '/DCTDecode'));
      pushRow('pdfkit', pdfkitStats.median, pdfkitStats.median, pdfkitStats.median, pdfkitPdf.length, countOccurrences(pdfkitPdf, '/DCTDecode'));
      for (const v of pyroVariants) {
        const d = pyroData[v.label];
        pushRow(v.label, stats(d.coldTimes).median, stats(d.warmTimes).median, stats(d.cdpTimes).median, d.size, d.dct);
      }
    }

    console.log(`\nPDF Image Benchmark (reps=${REPS}, warmup=${WARMUP}, pyro=${PYRO_BIN})\n`);
    console.log('| Workload | Engine | Cold PDF (ms) | Warm PDF (ms) | CDP Print (ms) | Size (KB) | /DCTDecode | vs chrome | vs pdf-lib | vs pdfkit | Size vs pdf-lib |');
    console.log('|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|');
    for (const row of results) {
      console.log(
        `| ${row.workload} | ${row.engine} | ${row.coldMs.toFixed(2)} | ${row.warmMs.toFixed(2)} | ${row.cdpMs.toFixed(2)} | ${row.sizeKb.toFixed(1)} | ${row.dctCount} | ${row.vsChrome.toFixed(2)}x | ${row.vsPdfLib.toFixed(2)}x | ${row.vsPdfKit.toFixed(2)}x | ${row.sizeVsPdfLib.toFixed(2)}x |`,
      );
    }

    if (OUT_PATH) {
      await writeFile(OUT_PATH, JSON.stringify({ reps: REPS, warmup: WARMUP, results }, null, 2));
    }
  } finally {
    if (pyroCdp) pyroCdp.close();
    if (chromeCdp) chromeCdp.close();
    pyro.kill('SIGTERM');
    chrome.kill('SIGTERM');
    server.close();
    await rm(chromeProfile, { recursive: true, force: true }).catch(() => {});
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
