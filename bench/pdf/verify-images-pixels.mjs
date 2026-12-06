// Pixel verification: rasterizes generated PDFs from Chrome (ground truth),
// pdf-lib, pdfkit, and Pyro (default / 300 dpi / 150 dpi) using macOS
// PDFKit/CoreGraphics and compares every page with pixelmatch + MAE.
//
// Usage:
//   bun bench/pdf/verify-images-pixels.mjs [--bin /abs/pyro] [--chrome /abs/chrome] [--dpi 150]

import { execFileSync, spawn } from 'node:child_process';
import { mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import http from 'node:http';
import net from 'node:net';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import jpeg from 'jpeg-js';
import { PDFDocument, clip, endPath, popGraphicsState, pushGraphicsState, rectangle } from 'pdf-lib';
import PDFKitDocument from 'pdfkit';
import pixelmatch from 'pixelmatch';
import { PNG } from 'pngjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const args = Object.fromEntries(
  process.argv.slice(2).reduce((acc, a, i, all) => (a.startsWith('--') ? [...acc, [a.slice(2), all[i + 1]]] : acc), []),
);

const PYRO_BIN = path.resolve(args.bin ?? path.resolve(__dirname, '../../target/release/pyro'));
const CHROME_BIN = args.chrome ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const RASTER_DPI = Number(args.dpi ?? 150);
const WORK_DIR = '/tmp/pyro-pdf-pixel-verify';

const PAGE_W_PX = 816;
const PAGE_H_PX = 1056;
const PX_TO_PT = 0.75;

const SWIFT_PDF2PNG = `
import Foundation
import PDFKit
import CoreGraphics
import ImageIO
import UniformTypeIdentifiers

guard CommandLine.arguments.count == 4,
      let dpi = Double(CommandLine.arguments[3]) else {
    fputs("usage: pdf2png <in.pdf> <out_prefix> <dpi>\\n", stderr)
    exit(1)
}
let pdfUrl = URL(fileURLWithPath: CommandLine.arguments[1])
let outPrefix = CommandLine.arguments[2]
guard let doc = PDFDocument(url: pdfUrl) else {
    fputs("failed to open PDF: \\(pdfUrl.path)\\n", stderr)
    exit(2)
}
let scale = dpi / 72.0
let cs = CGColorSpace(name: CGColorSpace.sRGB)!
for idx in 0..<doc.pageCount {
    guard let page = doc.page(at: idx) else { continue }
    let box = page.bounds(for: .mediaBox)
    let w = max(1, Int((box.width * scale).rounded()))
    let h = max(1, Int((box.height * scale).rounded()))
    guard let ctx = CGContext(
        data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
        space: cs, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
    ) else { exit(3) }
    ctx.setFillColor(red: 1, green: 1, blue: 1, alpha: 1)
    ctx.fill(CGRect(x: 0, y: 0, width: w, height: h))
    ctx.scaleBy(x: scale, y: scale)
    ctx.translateBy(x: -box.origin.x, y: -box.origin.y)
    page.draw(with: .mediaBox, to: ctx)
    guard let cg = ctx.makeImage() else { exit(4) }
    let outUrl = URL(fileURLWithPath: "\\(outPrefix)-p\\(idx + 1).png")
    guard let dest = CGImageDestinationCreateWithURL(outUrl as CFURL, UTType.png.identifier as CFString, 1, nil) else { exit(5) }
    CGImageDestinationAddImage(dest, cg, nil)
    if !CGImageDestinationFinalize(dest) { exit(6) }
}
print(doc.pageCount)
`;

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

  const toHtml = (pages) => {
    const pageDivs = pages
      .map(
        (items) =>
          `<div class="pz-page" style="position:relative;width:${PAGE_W_PX}px;height:${PAGE_H_PX}px;overflow:hidden;page-break-after:always">` +
          items
            .map(
              (it) =>
                `<img src="/${it.name}" style="position:absolute;left:${it.x}px;top:${it.y}px;width:${it.w}px;height:${it.h}px;object-fit:${it.cover ? 'cover' : 'contain'};display:block">`,
            )
            .join('') +
          `</div>`,
      )
      .join('');
    return `<!doctype html><html><body style="margin:0">${pageDivs}</body></html>`;
  };

  return [
    { name: 'photo-grid-20', expectedDct: 20, assets: gridAssets, pages: [gridItems], html: toHtml([gridItems]) },
    { name: 'oversized-hero-5', expectedDct: 5, assets: heroAssets, pages: [heroItems], html: toHtml([heroItems]) },
    { name: 'png-opaque-10', expectedDct: 0, assets: pngOpaqueAssets, pages: [pngOpaqueItems], html: toHtml([pngOpaqueItems]) },
    { name: 'png-alpha-10', expectedDct: 0, assets: pngAlphaAssets, pages: [pngAlphaItems], html: toHtml([pngAlphaItems]) },
    { name: 'mixed-jpeg-png', expectedDct: 10, assets: mixedAssets, pages: mixedPages, html: toHtml(mixedPages) },
    { name: 'repeated-jpeg-50', expectedDct: 1, assets: repAssets, pages: [repItems], html: toHtml([repItems]) },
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

async function navigateAndLoadImages(cdp, sessionId, url) {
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

async function comparePngs(pathA, pathB) {
  const a = PNG.sync.read(await readFile(pathA));
  const b = PNG.sync.read(await readFile(pathB));
  if (a.width !== b.width || a.height !== b.height) {
    throw new Error(`dimension mismatch: ${a.width}x${a.height} vs ${b.width}x${b.height}`);
  }
  const diffPixels = pixelmatch(a.data, b.data, null, a.width, a.height, { threshold: 0.1 });
  let absSum = 0;
  for (let i = 0; i < a.data.length; i += 4) {
    absSum += Math.abs(a.data[i] - b.data[i]) + Math.abs(a.data[i + 1] - b.data[i + 1]) + Math.abs(a.data[i + 2] - b.data[i + 2]);
  }
  const totalPixels = a.width * a.height;
  return {
    diffPct: (diffPixels / totalPixels) * 100,
    mae: absSum / (totalPixels * 3),
  };
}

async function main() {
  await rm(WORK_DIR, { recursive: true, force: true });
  await mkdir(WORK_DIR, { recursive: true });
  const chromeProfile = path.join(WORK_DIR, 'chrome-profile');
  await mkdir(chromeProfile, { recursive: true });

  const swiftSrc = path.join(WORK_DIR, 'pdf2png.swift');
  const pdf2pngBin = path.join(WORK_DIR, 'pdf2png');
  await writeFile(swiftSrc, SWIFT_PDF2PNG);
  execFileSync('swiftc', ['-O', swiftSrc, '-o', pdf2pngBin], { stdio: 'inherit' });

  const workloads = buildWorkloads();
  let activeWorkload = workloads[0];

  const server = http.createServer((req, res) => {
    const reqPath = (req.url ?? '/').split('?')[0];
    if (reqPath === '/index.html') {
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(activeWorkload.html);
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
  const rows = [];
  let failures = 0;

  try {
    const [pyroVer, chromeVer] = await Promise.all([waitForCdp(pyroPort, 'pyro'), waitForCdp(chromePort, 'chrome')]);
    pyroCdp = new CdpClient(pyroVer.webSocketDebuggerUrl);
    chromeCdp = new CdpClient(chromeVer.webSocketDebuggerUrl);

    for (const w of workloads) {
      activeWorkload = w;
      const url = `http://127.0.0.1:${httpPort}/index.html`;

      const { targetId: pyroTid } = await pyroCdp.send('Target.createTarget', { url: 'about:blank' });
      const { sessionId: pyroSid } = await pyroCdp.send('Target.attachToTarget', { targetId: pyroTid, flatten: true });
      await pyroCdp.send('Page.enable', {}, pyroSid);
      await navigateAndLoadImages(pyroCdp, pyroSid, url);

      const { targetId: chromeTid } = await chromeCdp.send('Target.createTarget', { url: 'about:blank' });
      const { sessionId: chromeSid } = await chromeCdp.send('Target.attachToTarget', { targetId: chromeTid, flatten: true });
      await chromeCdp.send('Page.enable', {}, chromeSid);
      await navigateAndLoadImages(chromeCdp, chromeSid, url);

      const printPdf = async (cdp, sid, dpi) => {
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
        if (dpi !== null) params.imageDpi = dpi;
        const res = await cdp.send('Page.printToPDF', params, sid);
        return Buffer.from(res.data, 'base64');
      };

      const pdfs = {
        chrome: await printPdf(chromeCdp, chromeSid, null),
        'pdf-lib': await runPdfLib(w),
        pdfkit: await runPdfKit(w),
        'pyro-default': await printPdf(pyroCdp, pyroSid, null),
        'pyro-300dpi': await printPdf(pyroCdp, pyroSid, 300),
        'pyro-150dpi': await printPdf(pyroCdp, pyroSid, 150),
      };

      await pyroCdp.send('Target.closeTarget', { targetId: pyroTid });
      await chromeCdp.send('Target.closeTarget', { targetId: chromeTid });

      for (const [name, buf] of Object.entries(pdfs)) {
        const dct = countOccurrences(buf, '/DCTDecode');
        if (name !== 'pdfkit' && name !== 'chrome' && dct !== w.expectedDct) {
          failures++;
          console.error(`FAIL ${w.name} ${name}: expected ${w.expectedDct} /DCTDecode, got ${dct}`);
        }
        const pdfPath = path.join(WORK_DIR, `${w.name}-${name}.pdf`);
        const prefix = path.join(WORK_DIR, `${w.name}-${name}`);
        await writeFile(pdfPath, buf);
        const pages = Number(execFileSync(pdf2pngBin, [pdfPath, prefix, String(RASTER_DPI)], { encoding: 'utf8' }).trim());
        if (pages !== w.pages.length) {
          failures++;
          console.error(`FAIL ${w.name} ${name}: expected ${w.pages.length} pages, got ${pages}`);
        }
      }

      const pairs = [
        ['pyro-default', 'chrome', w.name !== 'repeated-jpeg-50'],
        ['pyro-default', 'pdf-lib', true],
        ['pdf-lib', 'chrome', false],
        ['pdfkit', 'chrome', false],
        ['pyro-300dpi', 'chrome', false],
        ['pyro-150dpi', 'chrome', false],
      ];

      for (const [a, b, strict] of pairs) {
        let maxDiff = 0;
        let maxMae = 0;
        for (let p = 1; p <= w.pages.length; p++) {
          const res = await comparePngs(
            path.join(WORK_DIR, `${w.name}-${a}-p${p}.png`),
            path.join(WORK_DIR, `${w.name}-${b}-p${p}.png`),
          );
          maxDiff = Math.max(maxDiff, res.diffPct);
          maxMae = Math.max(maxMae, res.mae);
        }
        const ok = !strict || (maxDiff <= 1.0 && maxMae <= 1.0);
        if (!ok) failures++;
        rows.push({
          workload: w.name,
          pair: `${a} vs ${b}`,
          diffPct: maxDiff.toFixed(4),
          mae: maxMae.toFixed(4),
          status: ok ? 'PASS' : 'FAIL',
        });
      }
    }

    console.log(`\nPDF Pixel Verification (PDFKit/CoreGraphics @ ${RASTER_DPI} DPI, Chrome ground truth)\n`);
    console.log('| Workload | Comparison | Max Diff (%) | Max MAE (0-255) | Status |');
    console.log('|---|---|---:|---:|:---:|');
    for (const r of rows) {
      console.log(`| ${r.workload} | ${r.pair} | ${r.diffPct}% | ${r.mae} | ${r.status} |`);
    }
    if (failures > 0) {
      process.exitCode = 1;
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
