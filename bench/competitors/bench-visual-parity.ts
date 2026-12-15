// Captures 1:1 visual parity screenshots & rendered PDFs for Pyro vs Chrome,
// computes SSIM, pixel-match %, MAD, and diff heatmaps, and writes PNGs + manifest.json
// to website/docs/public/benchmark-visuals/ (or --out <dir>).
//
// Usage:
//   bun bench/competitors/bench-visual-parity.ts [--bin /path/to/pyro] [--out <dir>]
import { spawn, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, unlinkSync, writeFileSync } from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { decodePng, diffHeatmap, encodePng, luminance, meanAbsoluteDifference, ssim } from '../fidelity/image';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, '../..');
const args = process.argv.slice(2);
const opt = (flag: string, fallback: string) => {
  const i = args.indexOf(flag);
  return i >= 0 && args[i + 1] ? args[i + 1] : fallback;
};

const DEFAULT_PYRO_CANDIDATES = [
  path.join(ROOT, 'target/release/pyro'),
  path.join(ROOT, 'target/wptiter/pyro'),
  path.join(ROOT, 'target/test-fast/pyro'),
  path.join(ROOT, 'target/debug/pyro'),
];
const PYRO_BIN = path.resolve(opt('--bin', DEFAULT_PYRO_CANDIDATES.find(existsSync) ?? DEFAULT_PYRO_CANDIDATES[0]));
const CHROME_SERVE = path.resolve(__dirname, '../playwright-suite/chrome-serve');
const OUT_DIR = path.resolve(opt('--out', path.join(ROOT, 'website/docs/public/benchmark-visuals')));
const FIXTURES_DIR = path.join(ROOT, 'bench/screenshot/fixtures');
const LATO_TTF = readFileSync(path.join(FIXTURES_DIR, 'fonts/Lato-Regular.ttf'));
const LATO_STYLE =
  '<style>@font-face { font-family: Lato; src: url(/fonts/Lato-Regular.ttf) format("truetype"); }</style>';

const REPS = 3;
const WARMUP = 1;

// Exact 25-row HTML invoice from bench/competitors/bench-pdf.mjs
const ITEMS = Array.from({ length: 25 }, (_, i) => ({
  sku: `SKU-${1001 + i}`,
  desc: `Container Freight Segment ${i + 1} (EU-US Port Handling)`,
  qty: (i % 5) + 1,
  unit: 120 + i * 7.5,
}));
const TOTAL = ITEMS.reduce((s, r) => s + r.qty * r.unit, 0);

const INVOICE_HTML = `<!doctype html>
<html>
<head>
<meta charset="utf-8" />
<style>
  @page { size: A4; margin: 16mm; }
  body { font-family: Helvetica, Arial, sans-serif; font-size: 11px; line-height: 15px; color: #111827; margin: 0; }
  .head { display: flex; justify-content: space-between; align-items: flex-start; border-bottom: 2px solid #dc1f26; padding-bottom: 10px; margin-bottom: 14px; }
  h1 { margin: 0; font-size: 20px; line-height: 24px; }
  .meta { text-align: right; color: #4b5563; }
  table { width: 100%; border-collapse: collapse; margin-top: 8px; }
  th, td { border-bottom: 1px solid #e5e7eb; padding: 5px 6px; text-align: left; }
  th { background: #f9fafb; font-weight: 700; }
  .r { text-align: right; }
  .total { margin-top: 12px; text-align: right; font-size: 14px; font-weight: 700; }
</style>
</head>
<body>
  <div class="head">
    <div><h1>INVOICE #INV-2026-1042</h1><div>Povio Logistics GmbH · Vienna, AT</div></div>
    <div class="meta"><div>Date: 2026-12-07</div><div>Due: 2027-01-06</div></div>
  </div>
  <table>
    <thead><tr><th>SKU</th><th>Description</th><th class="r">Qty</th><th class="r">Unit</th><th class="r">Amount</th></tr></thead>
    <tbody>
      ${ITEMS.map(
        (r) =>
          `<tr><td>${r.sku}</td><td>${r.desc}</td><td class="r">${r.qty}</td><td class="r">$${r.unit.toFixed(2)}</td><td class="r">$${(r.qty * r.unit).toFixed(2)}</td></tr>`,
      ).join('')}
    </tbody>
  </table>
  <div class="total">Total Due: $${TOTAL.toFixed(2)}</div>
</body>
</html>`;

const REPORT_HTML = `<!doctype html>
<html>
<head>
<meta charset="utf-8" />
<style>
  @page { size: A4; margin: 14mm; }
  * { box-sizing: border-box; }
  body { font-family: Helvetica, Arial, sans-serif; font-size: 11px; color: #111827; margin: 0; line-height: 16px; }
  .banner { background: #0f172a; color: #ffffff; padding: 18px 20px; border-radius: 10px; display: flex; justify-content: space-between; align-items: center; margin-bottom: 16px; }
  .banner h1 { margin: 0; font-size: 19px; line-height: 24px; font-weight: 700; }
  .banner .sub { margin-top: 4px; color: #cbd5e1; font-size: 11px; }
  .pill { background: #dc2626; color: #ffffff; padding: 5px 10px; border-radius: 999px; font-size: 10px; line-height: 12px; font-weight: 700; }
  .kpis { display: grid; grid-template-columns: repeat(4, 1fr); gap: 10px; margin-bottom: 16px; }
  .kpi { border: 1px solid #e2e8f0; border-radius: 8px; padding: 10px 12px; background: #f8fafc; }
  .kpi .lbl { font-size: 9.5px; line-height: 13px; color: #64748b; text-transform: uppercase; letter-spacing: 0.4px; }
  .kpi .val { font-size: 18px; line-height: 22px; font-weight: 700; color: #0f172a; margin: 3px 0 2px; }
  .kpi .delta { font-size: 10px; line-height: 14px; color: #15803d; font-weight: 700; }
  h2 { font-size: 13px; line-height: 18px; margin: 14px 0 8px; color: #0f172a; border-bottom: 1px solid #e2e8f0; padding-bottom: 4px; }
  .bars { display: flex; flex-direction: column; gap: 8px; margin-bottom: 14px; }
  .bar-row { display: flex; align-items: center; gap: 10px; }
  .bar-name { width: 130px; font-weight: 700; color: #334155; }
  .bar-track { flex: 1; height: 12px; background: #e2e8f0; border-radius: 6px; overflow: hidden; }
  .bar-fill { height: 100%; border-radius: 6px; }
  .bar-val { width: 64px; text-align: right; color: #475569; font-weight: 700; }
  table { width: 100%; border-collapse: collapse; margin-top: 6px; }
  th, td { border-bottom: 1px solid #e2e8f0; padding: 6px 8px; text-align: left; }
  th { background: #f1f5f9; color: #334155; font-size: 10px; text-transform: uppercase; }
  .r { text-align: right; }
  .badge { display: inline-block; padding: 2px 7px; border-radius: 999px; font-size: 9.5px; line-height: 13px; font-weight: 700; }
  .ok { background: #dcfce7; color: #166534; }
  .info { background: #dbeafe; color: #1e40af; }
  .callout { margin-top: 14px; padding: 10px 14px; border-left: 4px solid #dc2626; background: #fef2f2; border-radius: 0 6px 6px 0; color: #7f1d1d; }
</style>
</head>
<body>
  <div class="banner">
    <div>
      <h1>Q4 Operations &amp; Fleet Throughput Report</h1>
      <div class="sub">Automated HTML + CSS → PDF report · Generated via CDP Page.printToPDF</div>
    </div>
    <div class="pill">VERIFIED 1:1</div>
  </div>
  <div class="kpis">
    <div class="kpi"><div class="lbl">Shipments</div><div class="val">14,820</div><div class="delta">+18.4% QoQ</div></div>
    <div class="kpi"><div class="lbl">On-Time SLA</div><div class="val">99.4%</div><div class="delta">+0.6 pts</div></div>
    <div class="kpi"><div class="lbl">Avg Transit</div><div class="val">3.2 days</div><div class="delta">-0.4 days</div></div>
    <div class="kpi"><div class="lbl">PDF Output</div><div class="val">27.4 KB</div><div class="delta">2.7x smaller</div></div>
  </div>
  <h2>Regional Hub Utilization</h2>
  <div class="bars">
    <div class="bar-row"><div class="bar-name">Rotterdam (RTM)</div><div class="bar-track"><div class="bar-fill" style="width:92%;background:#dc2626"></div></div><div class="bar-val">92%</div></div>
    <div class="bar-row"><div class="bar-name">Hamburg (HAM)</div><div class="bar-track"><div class="bar-fill" style="width:84%;background:#2563eb"></div></div><div class="bar-val">84%</div></div>
    <div class="bar-row"><div class="bar-name">Antwerp (ANR)</div><div class="bar-track"><div class="bar-fill" style="width:76%;background:#0d9488"></div></div><div class="bar-val">76%</div></div>
    <div class="bar-row"><div class="bar-name">Trieste (TRS)</div><div class="bar-track"><div class="bar-fill" style="width:68%;background:#7c3aed"></div></div><div class="bar-val">68%</div></div>
  </div>
  <h2>Active Corridors</h2>
  <table>
    <thead><tr><th>Corridor</th><th>Carrier</th><th class="r">Containers</th><th class="r">Revenue</th><th>Status</th></tr></thead>
    <tbody>
      <tr><td>RTM → NYC</td><td>North Atlantic Line</td><td class="r">3,410</td><td class="r">$4,120,000</td><td><span class="badge ok">On Schedule</span></td></tr>
      <tr><td>HAM → SHA</td><td>Eurasia Maritime</td><td class="r">2,890</td><td class="r">$3,745,500</td><td><span class="badge ok">On Schedule</span></td></tr>
      <tr><td>ANR → SIN</td><td>Euro-Pacific Cargo</td><td class="r">2,140</td><td class="r">$2,680,200</td><td><span class="badge info">In Transit</span></td></tr>
      <tr><td>TRS → DXB</td><td>MedExpress Freight</td><td class="r">1,620</td><td class="r">$1,940,000</td><td><span class="badge ok">On Schedule</span></td></tr>
      <tr><td>RTM → LAX</td><td>TransOcean Direct</td><td class="r">1,480</td><td class="r">$2,115,800</td><td><span class="badge info">In Transit</span></td></tr>
    </tbody>
  </table>
  <div class="callout">
    <strong>Summary:</strong> All five primary maritime corridors met Q4 SLA targets with zero customs holds. CSS Grid, Flexbox, rounded borders, tinted badges, and embedded fonts render identically in Pyro and Chrome.
  </div>
</body>
</html>`;

const PAGINATE_HTML = `<!doctype html>
<html>
<head>
<meta charset="utf-8" />
<style>
  @page { size: A4; margin: 14mm; }
  body { font-family: Helvetica, Arial, sans-serif; font-size: 11px; line-height: 16px; color: #1e293b; margin: 0; }
  h1 { margin: 0 0 10px; font-size: 18px; line-height: 22px; color: #0f172a; }
  .card { break-inside: avoid; border: 1px solid #cbd5e1; border-radius: 8px; padding: 10px 14px; margin-bottom: 10px; background: #ffffff; }
  .card-head { display: flex; justify-content: space-between; align-items: center; margin-bottom: 4px; }
  .card-title { font-weight: 700; font-size: 12px; line-height: 16px; color: #0f172a; }
  .tag { font-size: 9.5px; line-height: 13px; padding: 2px 7px; border-radius: 4px; background: #eff6ff; color: #1d4ed8; font-weight: 700; }
  .card-body { color: #475569; line-height: 16px; }
</style>
</head>
<body>
  <h1>Paginated Release Audit (break-inside: avoid)</h1>
  ${Array.from(
    { length: 24 },
    (_, i) => `<div class="card">
      <div class="card-head">
        <span class="card-title">Check #${String(i + 1).padStart(2, '0')} · Layout &amp; Pagination Integrity</span>
        <span class="tag">PASS</span>
      </div>
      <div class="card-body">Verifies that multi-page break-inside: avoid containers flow cleanly across A4 page boundaries with identical spacing, typography, and page counts between Pyro and Chrome.</div>
    </div>`,
  ).join('\n')}
</body>
</html>`;

function median(xs: number[]): number {
  const s = [...xs].sort((a, b) => a - b);
  return s[Math.floor(s.length / 2)];
}

function getFreePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.listen(0, '127.0.0.1', () => {
      const addr = srv.address();
      const port = typeof addr === 'object' && addr ? addr.port : 0;
      srv.close(() => resolve(port));
    });
    srv.on('error', reject);
  });
}

async function startBrowserServer(bin: string) {
  const port = await getFreePort();
  const proc = spawn(bin, ['serve', '--host', '127.0.0.1', '--port', String(port)], {
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let wsUrl = '';
  const deadline = Date.now() + 20000;
  while (Date.now() < deadline) {
    try {
      const r = await fetch(`http://127.0.0.1:${port}/json/version`);
      if (r.ok) {
        const j = (await r.json()) as { webSocketDebuggerUrl?: string };
        if (j.webSocketDebuggerUrl) {
          wsUrl = j.webSocketDebuggerUrl;
          break;
        }
      }
    } catch {}
    await new Promise((r) => setTimeout(r, 25));
  }
  if (!wsUrl) {
    proc.kill('SIGKILL');
    throw new Error(`Failed to start ${bin}`);
  }
  return {
    wsUrl,
    close: () => {
      proc.kill('SIGTERM');
    },
  };
}

class CdpClient {
  ws: WebSocket;
  id = 0;
  pending = new Map<number, { resolve: (v: any) => void; reject: (e: Error) => void }>();
  events = new Map<string, Array<(msg: any) => void>>();

  constructor(ws: WebSocket) {
    this.ws = ws;
    ws.onmessage = (ev) => {
      const msg = JSON.parse(String(ev.data));
      if (msg.id && this.pending.has(msg.id)) {
        const { resolve, reject } = this.pending.get(msg.id)!;
        this.pending.delete(msg.id);
        msg.error ? reject(new Error(msg.error.message)) : resolve(msg.result);
      } else if (msg.method && this.events.has(msg.method)) {
        for (const fn of this.events.get(msg.method)!) fn(msg);
      }
    };
  }

  static async connect(url: string) {
    const ws = new WebSocket(url);
    await new Promise<void>((res, rej) => {
      ws.onopen = () => res();
      ws.onerror = () => rej(new Error(`WS connect failed: ${url}`));
    });
    return new CdpClient(ws);
  }

  send(method: string, params: Record<string, unknown> = {}, sessionId?: string): Promise<any> {
    const id = ++this.id;
    const payload: Record<string, unknown> = { id, method, params };
    if (sessionId) payload.sessionId = sessionId;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify(payload));
    });
  }

  once(method: string, sessionId?: string): Promise<any> {
    return new Promise((resolve) => {
      const list = this.events.get(method) ?? [];
      const fn = (msg: any) => {
        if (!sessionId || msg.sessionId === sessionId) {
          this.events.set(
            method,
            (this.events.get(method) ?? []).filter((x) => x !== fn),
          );
          resolve(msg.params);
        }
      };
      list.push(fn);
      this.events.set(method, list);
    });
  }

  close() {
    this.ws.close();
  }
}

// Rasterize page 1 of a PDF to PNG and return { png: Uint8Array, pageCount: number }.
// Uses pdftoppm if available, otherwise macOS native Swift + PDFKit/CoreGraphics.
let swiftRasterBin: string | null = null;

function ensureSwiftRasterizer(): string {
  if (swiftRasterBin && existsSync(swiftRasterBin)) return swiftRasterBin;
  const tmpDir = path.join(os.tmpdir(), 'pyro-pdf-raster');
  mkdirSync(tmpDir, { recursive: true });
  const srcPath = path.join(tmpDir, 'raster.swift');
  const binPath = path.join(tmpDir, 'raster');
  const swiftSrc = `
import Foundation
import PDFKit
import AppKit

let args = CommandLine.arguments
guard args.count >= 4 else {
    fputs("Usage: raster <in.pdf> <out.png> <dpi>\\n", stderr)
    exit(2)
}
let pdfURL = URL(fileURLWithPath: args[1])
let outURL = URL(fileURLWithPath: args[2])
let dpi = Double(args[3]) ?? 144.0

guard let doc = PDFDocument(url: pdfURL), doc.pageCount > 0, let page = doc.page(at: 0) else {
    fputs("Failed to open PDF\\n", stderr)
    exit(1)
}
let bounds = page.bounds(for: .mediaBox)
let scale = CGFloat(dpi / 72.0)
let pxW = Int(round(bounds.width * scale))
let pxH = Int(round(bounds.height * scale))

guard let rep = NSBitmapImageRep(
    bitmapDataPlanes: nil,
    pixelsWide: pxW,
    pixelsHigh: pxH,
    bitsPerSample: 8,
    samplesPerPixel: 4,
    hasAlpha: true,
    isPlanar: false,
    colorSpaceName: .deviceRGB,
    bytesPerRow: 0,
    bitsPerPixel: 0
) else {
    fputs("Failed to allocate bitmap\\n", stderr)
    exit(1)
}
rep.size = NSSize(width: pxW, height: pxH)
guard let ctx = NSGraphicsContext(bitmapImageRep: rep) else {
    fputs("Failed to create graphics context\\n", stderr)
    exit(1)
}
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = ctx
let cg = ctx.cgContext
cg.setFillColor(CGColor(red: 1, green: 1, blue: 1, alpha: 1))
cg.fill(CGRect(x: 0, y: 0, width: pxW, height: pxH))
cg.scaleBy(x: scale, y: scale)
cg.translateBy(x: -bounds.origin.x, y: -bounds.origin.y)
page.draw(with: .mediaBox, to: cg)
NSGraphicsContext.restoreGraphicsState()

guard let png = rep.representation(using: .png, properties: [:]) else {
    fputs("Failed to encode PNG\\n", stderr)
    exit(1)
}
try png.write(to: outURL)
print(doc.pageCount)
`;
  writeFileSync(srcPath, swiftSrc);
  const res = spawnSync('swiftc', ['-O', srcPath, '-o', binPath], { encoding: 'utf8' });
  if (res.status !== 0) {
    throw new Error(`swiftc failed: ${res.stderr}`);
  }
  swiftRasterBin = binPath;
  return binPath;
}

function rasterizePdf(pdfBytes: Uint8Array, dpi = 144): { png: Uint8Array; pageCount: number } {
  const tmpDir = path.join(os.tmpdir(), 'pyro-pdf-raster');
  mkdirSync(tmpDir, { recursive: true });
  const id = `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  const pdfPath = path.join(tmpDir, `${id}.pdf`);
  const pngPath = path.join(tmpDir, `${id}.png`);
  writeFileSync(pdfPath, pdfBytes);
  try {
    const bin = ensureSwiftRasterizer();
    const res = spawnSync(bin, [pdfPath, pngPath, String(dpi)], { encoding: 'utf8' });
    if (res.status !== 0) {
      throw new Error(`PDF rasterizer failed: ${res.stderr}`);
    }
    const pageCount = Number(res.stdout.trim()) || 1;
    const png = new Uint8Array(readFileSync(pngPath));
    return { png, pageCount };
  } finally {
    if (existsSync(pdfPath)) unlinkSync(pdfPath);
    if (existsSync(pngPath)) unlinkSync(pngPath);
  }
}

type PageCase = {
  id: string;
  kind: 'page';
  title: string;
  description: string;
  path: string;
  width: number;
  height: number;
};

type PdfCase = {
  id: string;
  kind: 'pdf';
  title: string;
  description: string;
  path: string;
  marginIn: number;
};

const PAGE_CASES: PageCase[] = [
  {
    id: 'page-login',
    kind: 'page',
    title: 'Login Card (Flexbox, Gradient & Shadow)',
    description: 'Centered card with linear-gradient backdrop, border-radius, box-shadow, form inputs, and Lato webfont.',
    path: '/page/login',
    width: 1280,
    height: 720,
  },
  {
    id: 'page-dashboard',
    kind: 'page',
    title: 'SaaS Dashboard (4-Column Grid & 300-Row Table)',
    description: 'Flex header, 4-column metric grid, status pills, and 300-row data table at 1280×720.',
    path: '/page/dashboard',
    width: 1280,
    height: 720,
  },
  {
    id: 'page-article',
    kind: 'page',
    title: 'Editorial Article (Long-Form Typography)',
    description: 'Multi-section article with headings, paragraphs, inline styles, and Lato webfont shaping.',
    path: '/page/article',
    width: 1280,
    height: 720,
  },
];

const PDF_CASES: PdfCase[] = [
  {
    id: 'pdf-invoice',
    kind: 'pdf',
    title: '25-Row HTML Invoice (A4 · Page.printToPDF)',
    description: 'The exact 25-row HTML/CSS invoice from bench-pdf.mjs — flex header, collapsed table borders, right-aligned totals.',
    path: '/pdf/invoice',
    marginIn: 0.5,
  },
  {
    id: 'pdf-report',
    kind: 'pdf',
    title: 'Executive Fleet Report (CSS Grid, Bars & Badges)',
    description: 'Modern A4 report with dark header banner, 4-column CSS Grid KPIs, progress bars, table, and callout box.',
    path: '/pdf/report',
    marginIn: 0.5,
  },
  {
    id: 'pdf-paginate',
    kind: 'pdf',
    title: 'Multi-Page Audit (break-inside: avoid Pagination)',
    description: '24 avoid-break cards paginated across multiple A4 pages — comparing page count, margins, and card rendering.',
    path: '/pdf/paginate',
    marginIn: 0.5,
  },
];

const server = Bun.serve({
  port: 0,
  fetch(req) {
    const pathname = new URL(req.url).pathname;
    if (pathname === '/fonts/Lato-Regular.ttf') {
      return new Response(LATO_TTF, {
        headers: { 'content-type': 'font/ttf', 'cache-control': 'max-age=3600' },
      });
    }
    if (pathname.startsWith('/page/')) {
      const name = pathname.slice('/page/'.length);
      let html = readFileSync(path.join(FIXTURES_DIR, `${name}.html`), 'utf8');
      if (name === 'dashboard') {
        // Use Helvetica (real Regular + Bold faces) so Chrome does not synthesize bold over Lato-Regular-only.
        html = html.replace('font-family: Lato, sans-serif;', 'font-family: Helvetica, Arial, sans-serif; line-height: 1.4;');
      } else {
        html = html.replace('<head>', `<head>${LATO_STYLE}`);
      }
      return new Response(html, { headers: { 'content-type': 'text/html; charset=utf-8' } });
    }
    if (pathname === '/pdf/invoice') {
      return new Response(INVOICE_HTML, { headers: { 'content-type': 'text/html; charset=utf-8' } });
    }
    if (pathname === '/pdf/report') {
      return new Response(REPORT_HTML, { headers: { 'content-type': 'text/html; charset=utf-8' } });
    }
    if (pathname === '/pdf/paginate') {
      return new Response(PAGINATE_HTML, { headers: { 'content-type': 'text/html; charset=utf-8' } });
    }
    return new Response('Not found', { status: 404 });
  },
});

async function capturePageWithEngine(bin: string, c: PageCase) {
  const srv = await startBrowserServer(bin);
  const cdp = await CdpClient.connect(srv.wsUrl);
  try {
    const { targetId } = await cdp.send('Target.createTarget', { url: 'about:blank' });
    const { sessionId } = await cdp.send('Target.attachToTarget', { targetId, flatten: true });
    await cdp.send('Page.enable', {}, sessionId);
    await cdp.send(
      'Emulation.setDeviceMetricsOverride',
      { width: c.width, height: c.height, deviceScaleFactor: 1, mobile: false },
      sessionId,
    );
    const loadP = cdp.once('Page.loadEventFired', sessionId);
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${server.port}${c.path}` }, sessionId);
    await loadP;
    await cdp.send(
      'Runtime.evaluate',
      { expression: 'document.fonts && document.fonts.ready ? document.fonts.ready.then(() => true) : true', awaitPromise: true },
      sessionId,
    );

    const times: number[] = [];
    let pngBuf = new Uint8Array();
    for (let i = 0; i < WARMUP + REPS; i++) {
      const t0 = performance.now();
      const { data } = await cdp.send('Page.captureScreenshot', { format: 'png' }, sessionId);
      const dt = performance.now() - t0;
      pngBuf = new Uint8Array(Buffer.from(data, 'base64'));
      if (i >= WARMUP) times.push(dt);
    }
    await cdp.send('Target.closeTarget', { targetId }).catch(() => {});
    return { png: pngBuf, medianMs: Number(median(times).toFixed(2)), sizeKb: Number((pngBuf.length / 1024).toFixed(1)) };
  } finally {
    cdp.close();
    srv.close();
  }
}

async function capturePdfWithEngine(bin: string, c: PdfCase) {
  const srv = await startBrowserServer(bin);
  const cdp = await CdpClient.connect(srv.wsUrl);
  try {
    const { targetId } = await cdp.send('Target.createTarget', { url: 'about:blank' });
    const { sessionId } = await cdp.send('Target.attachToTarget', { targetId, flatten: true });
    await cdp.send('Page.enable', {}, sessionId);
    const loadP = cdp.once('Page.loadEventFired', sessionId);
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${server.port}${c.path}` }, sessionId);
    await loadP;
    await cdp.send(
      'Runtime.evaluate',
      { expression: 'document.fonts && document.fonts.ready ? document.fonts.ready.then(() => true) : true', awaitPromise: true },
      sessionId,
    );

    const times: number[] = [];
    let pdfBuf = new Uint8Array();
    for (let i = 0; i < WARMUP + REPS; i++) {
      const t0 = performance.now();
      const { data } = await cdp.send(
        'Page.printToPDF',
        { printBackground: true, preferCSSPageSize: true },
        sessionId,
      );
      const dt = performance.now() - t0;
      pdfBuf = new Uint8Array(Buffer.from(data, 'base64'));
      if (i >= WARMUP) times.push(dt);
    }
    await cdp.send('Target.closeTarget', { targetId }).catch(() => {});
    const { png, pageCount } = rasterizePdf(pdfBuf, 144);
    return {
      pdf: pdfBuf,
      png,
      pageCount,
      medianMs: Number(median(times).toFixed(2)),
      sizeKb: Number((pdfBuf.length / 1024).toFixed(1)),
    };
  } finally {
    cdp.close();
    srv.close();
  }
}

function compareImages(chromePng: Uint8Array, pyroPng: Uint8Array) {
  const chromeImg = decodePng(chromePng);
  const pyroImg = decodePng(pyroPng);
  if (chromeImg.width !== pyroImg.width || chromeImg.height !== pyroImg.height) {
    throw new Error(
      `Dimension mismatch: Chrome ${chromeImg.width}x${chromeImg.height} vs Pyro ${pyroImg.width}x${pyroImg.height}`,
    );
  }
  const ssimRes = ssim(luminance(chromeImg), luminance(pyroImg), chromeImg.width, chromeImg.height);
  const { mad, changedShare } = meanAbsoluteDifference(chromeImg, pyroImg);
  const diffImg = diffHeatmap(chromeImg, pyroImg);
  const diffPng = encodePng(diffImg, 6);
  return {
    width: chromeImg.width,
    height: chromeImg.height,
    ssim: Number(ssimRes.mean.toFixed(4)),
    pixelMatchPct: Number(((1 - changedShare) * 100).toFixed(2)),
    mad: Number(mad.toFixed(2)),
    diffPng,
  };
}

mkdirSync(OUT_DIR, { recursive: true });
console.log(`Pyro binary: ${PYRO_BIN}`);
console.log(`Chrome shim: ${CHROME_SERVE}`);
console.log(`Output dir:  ${OUT_DIR}\n`);

const results: any[] = [];

try {
  for (const c of PAGE_CASES) {
    console.log(`[page] ${c.id}...`);
    const pyro = await capturePageWithEngine(PYRO_BIN, c);
    const chrome = await capturePageWithEngine(CHROME_SERVE, c);
    const cmp = compareImages(chrome.png, pyro.png);

    writeFileSync(path.join(OUT_DIR, `${c.id}-pyro.png`), pyro.png);
    writeFileSync(path.join(OUT_DIR, `${c.id}-chrome.png`), chrome.png);
    writeFileSync(path.join(OUT_DIR, `${c.id}-diff.png`), cmp.diffPng);

    const entry = {
      id: c.id,
      kind: 'page',
      title: c.title,
      description: c.description,
      width: cmp.width,
      height: cmp.height,
      ssim: cmp.ssim,
      pixelMatchPct: cmp.pixelMatchPct,
      mad: cmp.mad,
      pyroMs: pyro.medianMs,
      chromeMs: chrome.medianMs,
      pyroSizeKb: pyro.sizeKb,
      chromeSizeKb: chrome.sizeKb,
      pyroImg: `/benchmark-visuals/${c.id}-pyro.png`,
      chromeImg: `/benchmark-visuals/${c.id}-chrome.png`,
      diffImg: `/benchmark-visuals/${c.id}-diff.png`,
    };
    results.push(entry);
    console.log(
      `  -> SSIM ${entry.ssim} | Match ${entry.pixelMatchPct}% | MAD ${entry.mad} | Pyro ${entry.pyroMs} ms vs Chrome ${entry.chromeMs} ms`,
    );
  }

  for (const c of PDF_CASES) {
    console.log(`[pdf] ${c.id}...`);
    const pyro = await capturePdfWithEngine(PYRO_BIN, c);
    const chrome = await capturePdfWithEngine(CHROME_SERVE, c);
    const cmp = compareImages(chrome.png, pyro.png);

    writeFileSync(path.join(OUT_DIR, `${c.id}-pyro.png`), pyro.png);
    writeFileSync(path.join(OUT_DIR, `${c.id}-chrome.png`), chrome.png);
    writeFileSync(path.join(OUT_DIR, `${c.id}-diff.png`), cmp.diffPng);

    const entry = {
      id: c.id,
      kind: 'pdf',
      title: c.title,
      description: c.description,
      width: cmp.width,
      height: cmp.height,
      dpi: 144,
      ssim: cmp.ssim,
      pixelMatchPct: cmp.pixelMatchPct,
      mad: cmp.mad,
      pyroMs: pyro.medianMs,
      chromeMs: chrome.medianMs,
      pyroSizeKb: pyro.sizeKb,
      chromeSizeKb: chrome.sizeKb,
      pyroPages: pyro.pageCount,
      chromePages: chrome.pageCount,
      pyroImg: `/benchmark-visuals/${c.id}-pyro.png`,
      chromeImg: `/benchmark-visuals/${c.id}-chrome.png`,
      diffImg: `/benchmark-visuals/${c.id}-diff.png`,
    };
    results.push(entry);
    console.log(
      `  -> SSIM ${entry.ssim} | Match ${entry.pixelMatchPct}% | Pages ${entry.pyroPages}/${entry.chromePages} | Pyro ${entry.pyroMs} ms (${entry.pyroSizeKb} KB) vs Chrome ${entry.chromeMs} ms (${entry.chromeSizeKb} KB)`,
    );
  }

  const manifest = {
    generatedAt: new Date().toISOString().slice(0, 10),
    pyroBin: path.relative(ROOT, PYRO_BIN),
    cases: results,
  };
  writeFileSync(path.join(OUT_DIR, 'manifest.json'), JSON.stringify(manifest, null, 2) + '\n');
  console.log(`\nWrote ${results.length} visual parity pairs to ${OUT_DIR}`);
} finally {
  server.stop(true);
}
