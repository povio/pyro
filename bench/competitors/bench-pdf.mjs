import { spawn } from 'node:child_process';
import { readFileSync, existsSync } from 'node:fs';
import { writeFile } from 'node:fs/promises';
import net from 'node:net';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import React from 'react';
import { Document as RDocument, Font as RFont, Page as RPage, Text as RText, View as RView, StyleSheet, renderToBuffer } from '@react-pdf/renderer';
import fontkit from 'fontkit';
import { jsPDF } from 'jspdf';
import { PDFDocument, rgb } from 'pdf-lib';
import PDFKitDocument from 'pdfkit';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PYRO_BIN = process.argv.includes('--pyro-bin')
  ? path.resolve(process.argv[process.argv.indexOf('--pyro-bin') + 1])
  : existsSync(path.resolve(__dirname, '../../target/release/pyro'))
    ? path.resolve(__dirname, '../../target/release/pyro')
    : path.resolve(__dirname, '../../target/test-fast/pyro');
const CHROME_SERVE = path.resolve(__dirname, '../playwright-suite/chrome-serve');
const FONT_PATH = path.resolve(__dirname, '../screenshot/fixtures/fonts/Lato-Regular.ttf');
const FONT_BYTES = readFileSync(FONT_PATH);
const FONT_B64 = FONT_BYTES.toString('base64');
const OUT_PATH = process.argv.includes('--out')
  ? path.resolve(process.argv[process.argv.indexOf('--out') + 1])
  : null;

const REPS = 5;
const WARMUP = 1;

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
  @font-face { font-family: 'Lato'; src: url(data:font/ttf;base64,${FONT_B64}) format('truetype'); font-weight: 400; font-style: normal; }
  body { font-family: 'Lato', sans-serif; font-size: 11px; color: #111827; margin: 0; }
  .head { display: flex; justify-content: space-between; align-items: flex-start; border-bottom: 2px solid #dc1f26; padding-bottom: 10px; margin-bottom: 14px; }
  h1 { margin: 0; font-size: 20px; }
  .meta { text-align: right; color: #4b5563; }
  table { width: 100%; border-collapse: collapse; margin-top: 8px; }
  th, td { border-bottom: 1px solid #e5e7eb; padding: 5px 6px; text-align: left; }
  th { background: #f9fafb; font-weight: 600; }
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
        (r) => `<tr><td>${r.sku}</td><td>${r.desc}</td><td class="r">${r.qty}</td><td class="r">$${r.unit.toFixed(2)}</td><td class="r">$${(r.qty * r.unit).toFixed(2)}</td></tr>`,
      ).join('')}
    </tbody>
  </table>
  <div class="total">Total Due: $${TOTAL.toFixed(2)}</div>
</body>
</html>`;

function stats(arr) {
  const s = [...arr].sort((a, b) => a - b);
  const med = s.length % 2 ? s[(s.length - 1) >> 1] : (s[s.length / 2 - 1] + s[s.length / 2]) / 2;
  const p95 = s[Math.min(s.length - 1, Math.ceil(s.length * 0.95) - 1)];
  return { medianMs: Number(med.toFixed(2)), p95Ms: Number(p95.toFixed(2)) };
}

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

async function startBrowserServer(bin) {
  const port = await getFreePort();
  const proc = spawn(bin, ['serve', '--host', '127.0.0.1', '--port', String(port)], {
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let wsUrl = null;
  const deadline = Date.now() + 15000;
  while (Date.now() < deadline) {
    try {
      const r = await fetch(`http://127.0.0.1:${port}/json/version`);
      if (r.ok) {
        const j = await r.json();
        if (j.webSocketDebuggerUrl) {
          wsUrl = j.webSocketDebuggerUrl;
          break;
        }
      }
    } catch {}
    await new Promise((r) => setTimeout(r, 25));
  }
  if (!wsUrl) throw new Error(`Failed to start ${bin}`);
  return {
    wsUrl,
    close: () => {
      proc.kill('SIGTERM');
    },
  };
}

class CdpClient {
  constructor(ws) {
    this.ws = ws;
    this.id = 0;
    this.pending = new Map();
    this.events = new Map();
    ws.onmessage = (ev) => {
      const msg = JSON.parse(ev.data);
      if (msg.id && this.pending.has(msg.id)) {
        const { resolve, reject } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        msg.error ? reject(new Error(msg.error.message)) : resolve(msg.result);
      } else if (msg.method && this.events.has(msg.method)) {
        for (const fn of this.events.get(msg.method)) fn(msg);
      }
    };
  }
  static async connect(url) {
    const ws = new WebSocket(url);
    await new Promise((res, rej) => {
      ws.onopen = res;
      ws.onerror = rej;
    });
    return new CdpClient(ws);
  }
  send(method, params = {}, sessionId) {
    const id = ++this.id;
    const payload = { id, method, params };
    if (sessionId) payload.sessionId = sessionId;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify(payload));
    });
  }
  once(method, sessionId) {
    return new Promise((resolve) => {
      const list = this.events.get(method) ?? [];
      const fn = (msg) => {
        if (!sessionId || msg.sessionId === sessionId) {
          this.events.set(method, (this.events.get(method) ?? []).filter((x) => x !== fn));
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

async function benchCdpBrowser(label, bin) {
  const srv = await startBrowserServer(bin);
  const cdp = await CdpClient.connect(srv.wsUrl);
  const { targetId } = await cdp.send('Target.createTarget', { url: 'about:blank' });
  const { sessionId } = await cdp.send('Target.attachToTarget', { targetId, flatten: true });
  await cdp.send('Page.enable', {}, sessionId);
  const { frameTree } = await cdp.send('Page.getFrameTree', {}, sessionId);
  await cdp.send('Page.setDocumentContent', { frameId: frameTree.frame.id, html: INVOICE_HTML }, sessionId);

  const times = [];
  let sizeBytes = 0;
  try {
    for (let i = 0; i < WARMUP + REPS; i++) {
      const t0 = performance.now();
      const { data } = await cdp.send('Page.printToPDF', { printBackground: true, preferCSSPageSize: true }, sessionId);
      const dt = performance.now() - t0;
      const buf = Buffer.from(data, 'base64');
      if (!buf.subarray(0, 5).equals(Buffer.from('%PDF-'))) throw new Error(`${label} invalid PDF`);
      sizeBytes = buf.length;
      if (i >= WARMUP) times.push(dt);
    }
  } finally {
    await cdp.send('Target.closeTarget', { targetId }).catch(() => {});
    cdp.close();
    srv.close();
  }
  return { engine: label, ...stats(times), sizeKb: Number((sizeBytes / 1024).toFixed(1)), htmlCss: true };
}

function runPdfKit() {
  return new Promise((resolve) => {
    const doc = new PDFKitDocument({ size: 'A4', margin: 45 });
    const chunks = [];
    doc.on('data', (c) => chunks.push(c));
    doc.on('end', () => resolve(Buffer.concat(chunks)));
    doc.font(FONT_BYTES);
    doc.fontSize(16).text('INVOICE #INV-2026-1042');
    doc.fontSize(9).text('Povio Logistics GmbH · Vienna, AT | Date: 2026-12-07');
    doc.moveDown();
    for (const r of ITEMS) {
      doc.text(`${r.sku}  ${r.desc}  x${r.qty}  $${r.unit.toFixed(2)}  $${(r.qty * r.unit).toFixed(2)}`);
    }
    doc.moveDown().fontSize(12).text(`Total Due: $${TOTAL.toFixed(2)}`, { align: 'right' });
    doc.end();
  });
}

RFont.register({ family: 'Lato', src: FONT_PATH });

const rStyles = StyleSheet.create({
  page: { padding: 45, fontSize: 9, fontFamily: 'Lato' },
  h1: { fontSize: 16, marginBottom: 4 },
  sub: { color: '#4b5563', marginBottom: 12 },
  row: { flexDirection: 'row', justifyContent: 'space-between', borderBottomWidth: 0.5, borderBottomColor: '#e5e7eb', paddingVertical: 3 },
  total: { marginTop: 12, textAlign: 'right', fontSize: 12 },
});

function runReactPdf() {
  const el = React.createElement(
    RDocument,
    null,
    React.createElement(
      RPage,
      { size: 'A4', style: rStyles.page },
      React.createElement(RText, { style: rStyles.h1 }, 'INVOICE #INV-2026-1042'),
      React.createElement(RText, { style: rStyles.sub }, 'Povio Logistics GmbH · Vienna, AT | Date: 2026-12-07'),
      ...ITEMS.map((r) =>
        React.createElement(
          RView,
          { key: r.sku, style: rStyles.row },
          React.createElement(RText, null, `${r.sku}  ${r.desc}`),
          React.createElement(RText, null, `${r.qty} × $${r.unit.toFixed(2)} = $${(r.qty * r.unit).toFixed(2)}`),
        ),
      ),
      React.createElement(RText, { style: rStyles.total }, `Total Due: $${TOTAL.toFixed(2)}`),
    ),
  );
  return renderToBuffer(el);
}

function runJsPdf() {
  const doc = new jsPDF({ unit: 'pt', format: 'a4' });
  doc.addFileToVFS('Lato-Regular.ttf', FONT_B64);
  doc.addFont('Lato-Regular.ttf', 'Lato', 'normal');
  doc.setFont('Lato', 'normal');
  doc.setFontSize(16);
  doc.text('INVOICE #INV-2026-1042', 45, 50);
  doc.setFontSize(9);
  doc.text('Povio Logistics GmbH · Vienna, AT | Date: 2026-12-07', 45, 66);
  let y = 90;
  for (const r of ITEMS) {
    doc.text(`${r.sku}  ${r.desc}  x${r.qty}  $${r.unit.toFixed(2)}  $${(r.qty * r.unit).toFixed(2)}`, 45, y);
    y += 16;
  }
  doc.setFontSize(12);
  doc.text(`Total Due: $${TOTAL.toFixed(2)}`, 420, y + 14);
  return Buffer.from(doc.output('arraybuffer'));
}

async function runPdfLib() {
  const doc = await PDFDocument.create();
  doc.registerFontkit(fontkit);
  const page = doc.addPage([595.28, 841.89]);
  const font = await doc.embedFont(FONT_BYTES, { subset: true });
  page.drawText('INVOICE #INV-2026-1042', { x: 45, y: 790, size: 16, font, color: rgb(0.07, 0.09, 0.15) });
  page.drawText('Povio Logistics GmbH · Vienna, AT | Date: 2026-12-07', { x: 45, y: 772, size: 9, font });
  let y = 746;
  for (const r of ITEMS) {
    page.drawText(`${r.sku}  ${r.desc}  x${r.qty}  $${r.unit.toFixed(2)}  $${(r.qty * r.unit).toFixed(2)}`, { x: 45, y, size: 9, font });
    y -= 16;
  }
  page.drawText(`Total Due: $${TOTAL.toFixed(2)}`, { x: 420, y: y - 14, size: 12, font });
  return Buffer.from(await doc.save());
}

async function benchJsLib(engine, fn, htmlCss = false) {
  const times = [];
  let sizeBytes = 0;
  for (let i = 0; i < WARMUP + REPS; i++) {
    const t0 = performance.now();
    const buf = await fn();
    const dt = performance.now() - t0;
    if (!buf.subarray(0, 5).equals(Buffer.from('%PDF-'))) throw new Error(`${engine} invalid PDF`);
    sizeBytes = buf.length;
    if (i >= WARMUP) times.push(dt);
  }
  return { engine, ...stats(times), sizeKb: Number((sizeBytes / 1024).toFixed(1)), htmlCss };
}

const results = [];
results.push(await benchCdpBrowser('pyro', PYRO_BIN));
results.push(await benchCdpBrowser('chrome', CHROME_SERVE));
results.push(await benchJsLib('pdfkit', runPdfKit));
results.push(await benchJsLib('react-pdf', runReactPdf));
results.push(await benchJsLib('jspdf', runJsPdf));
results.push(await benchJsLib('pdf-lib', runPdfLib));

console.table(results);
if (OUT_PATH) {
  await writeFile(OUT_PATH, JSON.stringify({ reps: REPS, warmup: WARMUP, results }, null, 2));
}
