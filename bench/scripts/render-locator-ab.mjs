#!/usr/bin/env bun
// Comprehensive A/B benchmark & side-effect verification suite for Pyro's
// Rendering, Screenshot/PDF, DOM, CDP, and Playwright/Wright Locator optimizations.
//
// Usage:
//   # Capture baseline numbers + reference PNGs:
//   bun bench/scripts/render-locator-ab.mjs \
//     --bin base=target/release/pyro \
//     --save-baseline bench/results/render-locator-baseline
//
//   # Interleaved A/B comparison against a candidate binary + pixel/behavior verification:
//   bun bench/scripts/render-locator-ab.mjs \
//     --bin base=/abs/main/pyro \
//     --bin cand=/abs/candidate/pyro \
//     --verify-baseline bench/results/render-locator-baseline \
//     --out /tmp/render-locator-ab.json
//
// Options:
//   --bin [label=]/path/to/pyro   Binary to benchmark (repeat for interleaved A/B)
//   --rounds N                    Interleaved rounds per scenario (default: 3; --quick: 1)
//   --scale X                     Iteration count multiplier (default: 1; --quick: 0.25)
//   --quick                       Fast smoke mode (--rounds 1 --scale 0.25)
//   --filter REGEX                Only run scenarios matching REGEX
//   --list                        Print scenario names and exit
//   --save-baseline DIR           Save baseline.json, baseline.md, and refs/*.png
//   --verify-baseline DIR         Verify screenshots & behavioral outputs against saved refs
//   --out FILE                    Write JSON results (and sibling .md summary)
//   --max-diff-ratio X            Max allowed pixel diff ratio for visual verification (default: 0)
//
// Exit status: 0 if all scenarios & verifications pass, 1 on any failure/drift, 2 on usage error.

import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import { fileURLToPath } from 'node:url';
import { summarize, median, mannWhitney } from './cdp-perf-stats.mjs';
import { Pyro, evaluate } from '../../packages/pyro/src/index.ts';
import { chromium } from '../../packages/pyro/src/wright/browser.ts';
import { expect } from '../../packages/pyro/src/wright/expect.ts';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, '../..');
const FIXTURES_DIR = path.join(ROOT, 'bench/screenshot/fixtures');

// ---------- CLI args ----------
const argv = process.argv.slice(2);
const flag = (k) => argv.includes(k);
const opt = (k, d) => {
  const i = argv.indexOf(k);
  return i >= 0 ? argv[i + 1] : d;
};
const many = (k) => argv.flatMap((a, i) => (a === k ? [argv[i + 1]] : []));

const QUICK = flag('--quick');
const ROUNDS = Math.max(1, Number(opt('--rounds', QUICK ? 1 : 3)));
const SCALE = Number(opt('--scale', QUICK ? 0.25 : 1));
const FILTER = opt('--filter') ? new RegExp(opt('--filter')) : null;
const SAVE_BASELINE = opt('--save-baseline') ? path.resolve(opt('--save-baseline')) : null;
const VERIFY_BASELINE = opt('--verify-baseline') ? path.resolve(opt('--verify-baseline')) : null;
const OUT = opt('--out') ? path.resolve(opt('--out')) : null;
const MAX_DIFF_RATIO = Number(opt('--max-diff-ratio', '0'));

const BINS = many('--bin').map((spec, i) => {
  const eq = spec.indexOf('=');
  const label = eq > 0 ? spec.slice(0, eq) : i === 0 ? 'base' : `cand${i}`;
  return { label, path: path.resolve(eq > 0 ? spec.slice(eq + 1) : spec) };
});

function assert(cond, msg) {
  if (!cond) throw new Error(`assertion failed: ${msg}`);
}
const sha256Buf = (buf) => crypto.createHash('sha256').update(buf).digest('hex');
const sha256File = (p) => sha256Buf(fs.readFileSync(p));
const itersFor = (base, min = 3) => Math.max(min, Math.round(base * SCALE));

// ---------- Zero-dependency PNG decoder & pixel comparator ----------
function decodePng(buf) {
  const sig = [137, 80, 78, 71, 13, 10, 26, 10];
  for (let i = 0; i < 8; i++) assert(buf[i] === sig[i], 'invalid PNG signature');
  let pos = 8;
  let width = 0;
  let height = 0;
  let bitDepth = 0;
  let colorType = 0;
  const idatChunks = [];
  while (pos < buf.length) {
    const len = buf.readUInt32BE(pos);
    const type = buf.subarray(pos + 4, pos + 8).toString('ascii');
    const data = buf.subarray(pos + 8, pos + 8 + len);
    pos += 12 + len;
    if (type === 'IHDR') {
      width = data.readUInt32BE(0);
      height = data.readUInt32BE(4);
      bitDepth = data[8];
      colorType = data[9];
    } else if (type === 'IDAT') {
      idatChunks.push(data);
    } else if (type === 'IEND') {
      break;
    }
  }
  assert(bitDepth === 8 && (colorType === 2 || colorType === 6), `unsupported PNG format depth=${bitDepth} colorType=${colorType}`);
  const bpp = colorType === 6 ? 4 : 3;
  const stride = width * bpp;
  const raw = zlib.inflateSync(Buffer.concat(idatChunks));
  const out = new Uint8Array(width * height * 4);
  const prev = new Uint8Array(stride);
  const cur = new Uint8Array(stride);

  const paeth = (a, b, c) => {
    const p = a + b - c;
    const pa = Math.abs(p - a);
    const pb = Math.abs(p - b);
    const pc = Math.abs(p - c);
    return pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
  };

  for (let y = 0; y < height; y++) {
    const rowStart = y * (stride + 1);
    const filter = raw[rowStart];
    for (let x = 0; x < stride; x++) {
      const f = raw[rowStart + 1 + x];
      const a = x >= bpp ? cur[x - bpp] : 0;
      const b = prev[x];
      const c = x >= bpp ? prev[x - bpp] : 0;
      let v = f;
      if (filter === 1) v = (f + a) & 0xff;
      else if (filter === 2) v = (f + b) & 0xff;
      else if (filter === 3) v = (f + ((a + b) >> 1)) & 0xff;
      else if (filter === 4) v = (f + paeth(a, b, c)) & 0xff;
      cur[x] = v;
    }
    const rowOut = y * width * 4;
    if (bpp === 4) {
      out.set(cur, rowOut);
    } else {
      for (let px = 0; px < width; px++) {
        out[rowOut + px * 4] = cur[px * 3];
        out[rowOut + px * 4 + 1] = cur[px * 3 + 1];
        out[rowOut + px * 4 + 2] = cur[px * 3 + 2];
        out[rowOut + px * 4 + 3] = 255;
      }
    }
    prev.set(cur);
  }
  return { width, height, rgba: out };
}

function comparePng(refBuf, candBuf) {
  const refHash = sha256Buf(refBuf);
  const candHash = sha256Buf(candBuf);
  if (refHash === candHash) {
    const { width, height } = decodePng(candBuf);
    return { exactBytes: true, width, height, totalPixels: width * height, diffPixels: 0, maxChannelDiff: 0, diffRatio: 0, refHash, candHash };
  }
  const a = decodePng(refBuf);
  const b = decodePng(candBuf);
  if (a.width !== b.width || a.height !== b.height) {
    return {
      exactBytes: false,
      dimensionMismatch: `${a.width}x${a.height} vs ${b.width}x${b.height}`,
      width: b.width,
      height: b.height,
      totalPixels: a.width * a.height,
      diffPixels: a.width * a.height,
      maxChannelDiff: 255,
      diffRatio: 1,
      refHash,
      candHash,
    };
  }
  const totalPixels = a.width * a.height;
  let diffPixels = 0;
  let maxChannelDiff = 0;
  for (let i = 0; i < a.rgba.length; i += 4) {
    const d = Math.max(
      Math.abs(a.rgba[i] - b.rgba[i]),
      Math.abs(a.rgba[i + 1] - b.rgba[i + 1]),
      Math.abs(a.rgba[i + 2] - b.rgba[i + 2]),
      Math.abs(a.rgba[i + 3] - b.rgba[i + 3]),
    );
    if (d > 0) {
      diffPixels++;
      if (d > maxChannelDiff) maxChannelDiff = d;
    }
  }
  return {
    exactBytes: false,
    width: a.width,
    height: a.height,
    totalPixels,
    diffPixels,
    maxChannelDiff,
    diffRatio: totalPixels > 0 ? diffPixels / totalPixels : 0,
    refHash,
    candHash,
  };
}

// ---------- Deterministic local HTTP fixture server ----------
const latoFont = fs.readFileSync(path.join(FIXTURES_DIR, 'fonts/Lato-Regular.ttf'));
const fontFace = '<style>@font-face { font-family: Lato; src: url(/fonts/Lato-Regular.ttf) format("truetype"); }</style>';
const dashboardHtml = fs.readFileSync(path.join(FIXTURES_DIR, 'dashboard.html'), 'utf8').replace('<head>', `<head>${fontFace}`);

function buildBigTableHtml() {
  const rows = [];
  for (let i = 0; i < 2000; i++) {
    rows.push(`<tr><td>row ${i}</td><td><button data-idx="${i}">btn ${i}</button></td></tr>`);
  }
  // Hidden subtrees to verify hidden_for_aria / display:none pruning parity
  const hidden = [];
  for (let i = 0; i < 50; i++) {
    hidden.push(`<div style="display:none"><button>hidden-css-${i}</button></div>`);
    hidden.push(`<div aria-hidden="true"><button>hidden-aria-${i}</button></div>`);
  }
  return `<!doctype html><html><head><meta charset="utf-8"><title>Big Table 2k</title></head><body><table id="t"><tbody>${rows.join('')}</tbody></table>${hidden.join('')}</body></html>`;
}

function buildLargeFormHtml() {
  const fields = [];
  for (let i = 0; i < 600; i++) {
    fields.push(`<div class="field"><label for="f-${i}">Field ${i}</label><input id="f-${i}" name="f-${i}" value="val-${i}"></div>`);
  }
  for (let i = 0; i < 50; i++) {
    fields.push(`<div class="field"><label>Wrapped ${i}<input id="w-${i}" value="wval-${i}"></label></div>`);
  }
  return `<!doctype html><html><head><meta charset="utf-8"><title>Large Form</title></head><body><form id="big-form">${fields.join('')}</form></body></html>`;
}

function buildCardsHtml() {
  const cards = [];
  for (let i = 0; i < 1000; i++) {
    const status = i % 2 === 0 ? 'archived' : 'active';
    cards.push(
      `<article class="card" data-testid="card-${i}"><h3>Item ${i}</h3><span class="badge">${status}</span><p>Product ${i} description</p><button>Select ${i}</button></article>`,
    );
  }
  return `<!doctype html><html><head><meta charset="utf-8"><title>Cards</title></head><body><main>${cards.join('')}</main></body></html>`;
}

function buildInteractiveHtml() {
  return `<!doctype html><html><head><meta charset="utf-8"><title>Interactive</title><style>
    body { font-family: Lato, sans-serif; margin: 20px; }
    .btn { padding: 10px 20px; background: #2563eb; color: #fff; border: none; border-radius: 4px; cursor: pointer; }
    .pill { display: flex; color: rgb(16, 185, 129); padding: 4px 8px; }
    .grid { display: grid; grid-template-columns: repeat(5, 140px); gap: 8px; margin-bottom: 16px; }
  </style>${fontFace}</head><body>
    <div class="grid">
      ${Array.from({ length: 25 }, (_, i) => `<button class="btn" id="b-${i}">Grid ${i}</button>`).join('')}
    </div>
    <button class="btn" id="target-btn">Target Click</button>
    <div id="click-count">0</div>
    <div id="click-coords">0,0</div>
    <form id="mini">
      <label for="inp">Username</label>
      <input id="inp" type="text" value="" />
      <label for="chk">Accept</label>
      <input id="chk" type="checkbox" checked />
    </form>
    <div id="status-panel" class="pill primary" data-state="ready" data-status="ok-200">Order #4821 confirmed</div>
    <script>
      let clicks = 0;
      const btn = document.getElementById('target-btn');
      btn.addEventListener('click', (e) => {
        clicks++;
        document.getElementById('click-count').textContent = String(clicks);
        document.getElementById('click-coords').textContent = Math.round(e.clientX) + ',' + Math.round(e.clientY);
      });
    </script>
  </body></html>`;
}

function buildDomPage(n) {
  const rows = [];
  for (let i = 0; i < n; i++) {
    rows.push(`<div class="item" id="i${i}" data-k="${i % 7}"><span>row ${i}</span> <a href="#r${i}">link</a></div>`);
  }
  return `<!doctype html><html><head><meta charset="utf-8"><title>dom ${n}</title></head><body><main id="list">${rows.join('\n')}</main></body></html>`;
}

function buildTallPageHtml() {
  const cards = [];
  const palette = ['#eff6ff', '#fef2f2', '#ecfdf5', '#fffbeb', '#f5f3ff'];
  const accents = ['#2563eb', '#dc2626', '#059669', '#d97706', '#7c3aed'];
  for (let i = 0; i < 200; i++) {
    const bg = palette[i % palette.length];
    const ac = accents[i % accents.length];
    cards.push(
      `<div class="tall-card" id="card-${i}" style="background:${bg};border-left:6px solid ${ac}"><strong>Card #${i}</strong> <span>Offset Y=${i * 50}px — deterministic rendering check</span></div>`,
    );
  }
  return `<!doctype html><html><head><meta charset="utf-8"><title>Tall 10000px</title>${fontFace}<style>
    * { box-sizing: border-box; margin: 0; padding: 0; }
    body { font-family: Lato, sans-serif; width: 1280px; background: #ffffff; color: #111827; }
    .tall-card { height: 50px; padding: 14px 20px; border-bottom: 1px solid #e5e7eb; font-size: 14px; line-height: 20px; }
  </style></head><body>${cards.join('')}</body></html>`;
}

function buildRichSpansHtml() {
  const paras = [];
  for (let i = 0; i < 200; i++) {
    paras.push(
      `<p class="rich" id="rp-${i}">Paragraph <span class="b">#${i}</span> has <span class="hl">highlighted</span>, <span class="it">italicized</span>, <span class="err">accented</span>, <span class="code">inline_code_${i % 13}</span>, <span class="u">underlined</span>, <span class="muted">secondary</span> and <span class="tag">v${i % 5}.0</span> inline styled spans for Parley span-edge caching.</p>`,
    );
  }
  return `<!doctype html><html><head><meta charset="utf-8"><title>Rich Spans</title>${fontFace}<style>
    body { font-family: Lato, sans-serif; font-size: 14px; line-height: 1.5; margin: 16px; color: #1f2937; background: #fff; }
    p.rich { margin: 0 0 8px 0; }
    .b { font-weight: 700; color: #111827; }
    .hl { background: #fef08a; padding: 0 3px; border-radius: 2px; }
    .it { font-style: italic; color: #4b5563; }
    .err { color: #b91c1c; font-weight: 600; }
    .code { font-family: monospace; background: #f3f4f6; padding: 0 4px; border-radius: 3px; font-size: 13px; }
    .u { text-decoration: underline; color: #1d4ed8; }
    .muted { color: #6b7280; }
    .tag { background: #dbeafe; color: #1e40af; padding: 1px 5px; border-radius: 4px; font-size: 12px; }
    p.rich.toggled { border-left: 3px solid #2563eb; padding-left: 6px; }
  </style></head><body>${paras.join('')}</body></html>`;
}

function buildMultipagePdfHtml() {
  const pages = [];
  for (let p = 1; p <= 12; p++) {
    const rows = [];
    for (let r = 1; r <= 18; r++) {
      rows.push(
        `<tr><td>${p}.${r}</td><td>Metric <span class="em">Alpha-${r}</span></td><td>${(p * 100 + r * 3.14).toFixed(2)}</td><td><span class="ok">PASS</span></td></tr>`,
      );
    }
    pages.push(
      `<section class="sheet"><h1>Performance Report — Section ${p} / 12</h1><p>Summary of layout, paint, and PDF pagination metrics for section <strong>${p}</strong>.</p><table><thead><tr><th>ID</th><th>Description</th><th>Value</th><th>Status</th></tr></thead><tbody>${rows.join('')}</tbody></table></section>`,
    );
  }
  return `<!doctype html><html><head><meta charset="utf-8"><title>12-Page Report</title>${fontFace}<style>
    body { font-family: Lato, sans-serif; font-size: 12px; color: #111827; margin: 0; }
    .sheet { page-break-after: always; padding: 24px; }
    .sheet:last-child { page-break-after: auto; }
    h1 { font-size: 18px; margin: 0 0 10px 0; border-bottom: 2px solid #2563eb; padding-bottom: 4px; }
    table { width: 100%; border-collapse: collapse; margin-top: 10px; }
    th, td { border: 1px solid #d1d5db; padding: 5px 8px; text-align: left; }
    th { background: #f3f4f6; }
    .em { font-weight: 700; color: #1d4ed8; }
    .ok { background: #dcfce7; color: #166534; padding: 1px 6px; border-radius: 3px; font-weight: 700; }
  </style></head><body>${pages.join('')}</body></html>`;
}

// ~40 KB functionDeclaration mimicking stock Playwright's injected script bundle
function build40KbFunctionDeclaration() {
  const helpers = [];
  for (let i = 0; i < 240; i++) {
    helpers.push(
      `function __pwHelper_${i}(el, depth) { if (!el || depth > 8) return 0; var s = el.nodeType === 1 ? el.tagName.length : 1; return s + (el.childNodes ? el.childNodes.length : 0) + ${i}; }`,
    );
  }
  const src = `function(selector) {\n${helpers.join('\n')}\nreturn this.querySelectorAll(selector).length + (__pwHelper_0(this.body, 0) * 0);\n}`;
  assert(src.length >= 38_000, `40KB declaration too short: ${src.length}`);
  return src;
}
const PW_40KB_FN = build40KbFunctionDeclaration();

function buildLocatorMatrixHtml() {
  const rows = [];
  for (let i = 0; i < 400; i++) {
    let extra = '';
    if (i % 40 === 0) {
      extra = `<button data-testid="pay-${i}">Pay ${i}</button>`;
    } else if (i % 50 === 0) {
      extra = `<button disabled class="disabled">Disabled ${i}</button>`;
    }
    const link = i % 4 === 0 ? `<a href="#r${i}">Link ${i}</a>` : '';
    rows.push(
      `<tr class="row" data-row="${i}"><td class="cell item">R${i}</td><td class="cell empty-cell"></td><td class="cell">${extra}${link}</td></tr>`,
    );
  }
  const controls = [];
  for (let i = 0; i < 200; i++) {
    const isCb = i % 5 === 0;
    const checked = isCb && i % 10 === 0 ? ' checked' : '';
    const disabled = i % 4 === 0 ? ' disabled' : '';
    controls.push(
      `<label for="f-${i}">FieldLabel ${i}</label><input id="f-${i}" type="${isCb ? 'checkbox' : 'text'}" placeholder="Field ${i}" aria-label="AriaField ${i}"${checked}${disabled} value="v${i}" />`,
    );
  }
  const media = [];
  for (let i = 0; i < 100; i++) {
    media.push(`<img alt="Banner ${i}" src="data:image/gif;base64,R0lGODlhAQABAAAAACw=" /><span title="Tip ${i}">Tip ${i}</span>`);
  }
  const cards = [];
  for (let i = 0; i < 50; i++) {
    cards.push(
      `<div class="mcard"><span class="badge">${i % 2 === 0 ? 'ok' : 'skip'}</span><span class="muted">M${i}</span></div>`,
    );
  }
  return `<!doctype html><html><head><meta charset="utf-8"><title>Locator Matrix</title></head><body>
    <table id="matrix-table"><tbody>${rows.join('')}</tbody></table>
    <form id="matrix-form">${controls.join('')}</form>
    <div id="matrix-media">${media.join('')}</div>
    <div id="matrix-cards">${cards.join('')}</div>
  </body></html>`;
}

const PAGES = {
  '/simple': '<!doctype html><html><head><meta charset="utf-8"><title>Simple</title></head><body><h1>Simple</h1><p>One paragraph.</p></body></html>',
  '/big-table': buildBigTableHtml(),
  '/large-form': buildLargeFormHtml(),
  '/cards': buildCardsHtml(),
  '/interactive': buildInteractiveHtml(),
  '/dom-200': buildDomPage(200),
  '/dom-2000': buildDomPage(2000),
  '/dashboard': dashboardHtml,
  '/tall': buildTallPageHtml(),
  '/rich-spans': buildRichSpansHtml(),
  '/multipage-pdf': buildMultipagePdfHtml(),
  '/locator-matrix': buildLocatorMatrixHtml(),
};

function startServer() {
  return Bun.serve({
    port: 0,
    fetch(req) {
      const p = new URL(req.url).pathname;
      if (p === '/fonts/Lato-Regular.ttf') {
        return new Response(latoFont, { headers: { 'content-type': 'font/ttf', 'cache-control': 'max-age=3600' } });
      }
      const html = PAGES[p];
      if (html !== undefined) {
        return new Response(html, { headers: { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' } });
      }
      return new Response('not found', { status: 404 });
    },
  });
}

// ---------- Scenario definitions ----------
// Each scenario returns { samplesMs: number[], stages?: Record<string, number[]>, refs?: Record<string, Buffer>, checks: Record<string, unknown> }

const SCENARIOS = [
  // ---- Group A: Locators & Playwright ----
  {
    name: 'locator.getByRole.2k',
    group: 'locators',
    what: 'getByRole(button, {name}) on 2,000-row table + hidden subtree pruning check',
    async run(binPath, baseUrl) {
      const browser = await chromium.launch({ bin: binPath });
      try {
        const ctx = await browser.newContext({ viewport: { width: 1280, height: 720 } });
        const page = await ctx.newPage();
        await page.goto(`${baseUrl}/big-table`);
        const target = page.getByRole('button', { name: 'btn 1999' });
        const hiddenCss = page.getByRole('button', { name: 'hidden-css-0' });
        const hiddenAria = page.getByRole('button', { name: 'hidden-aria-0' });
        assert((await target.count()) === 1, 'btn 1999 count');
        assert((await hiddenCss.count()) === 0, 'display:none button must be hidden from getByRole');
        assert((await hiddenAria.count()) === 0, 'aria-hidden button must be hidden from getByRole');

        const warmup = 2;
        const n = itersFor(12, 3);
        const samples = [];
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          const txt = await target.textContent();
          const dt = performance.now() - t0;
          assert(txt === 'btn 1999', `unexpected text: ${txt}`);
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { matched: 'btn 1999', hiddenCss: 0, hiddenAria: 0 } };
      } finally {
        await browser.close();
      }
    },
  },
  {
    name: 'locator.getByLabel.500',
    group: 'locators',
    what: 'getByLabel on 650-input form (for= and wrapped labels)',
    async run(binPath, baseUrl) {
      const browser = await chromium.launch({ bin: binPath });
      try {
        const ctx = await browser.newContext({ viewport: { width: 1280, height: 720 } });
        const page = await ctx.newPage();
        await page.goto(`${baseUrl}/large-form`);
        assert((await page.getByLabel('Wrapped 49').inputValue()) === 'wval-49', 'wrapped label parity');
        const loc = page.getByLabel('Field 599');
        const warmup = 2;
        const n = itersFor(16, 3);
        const samples = [];
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          const v = await loc.inputValue();
          const dt = performance.now() - t0;
          assert(v === 'val-599', `unexpected inputValue: ${v}`);
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { field599: 'val-599', wrapped49: 'wval-49' } };
      } finally {
        await browser.close();
      }
    },
  },
  {
    name: 'locator.text_testid_filter_or',
    group: 'locators',
    what: 'getByTestId + getByText + locator.filter({has, hasText}) + .or() on 1,000 cards',
    async run(binPath, baseUrl) {
      const browser = await chromium.launch({ bin: binPath });
      try {
        const ctx = await browser.newContext({ viewport: { width: 1280, height: 720 } });
        const page = await ctx.newPage();
        await page.goto(`${baseUrl}/cards`);
        const warmup = 2;
        const n = itersFor(12, 3);
        const samples = [];
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          const byId = await page.getByTestId('card-995').textContent();
          const byText = await page.getByText('Product 995 description').count();
          const filtered = await page
            .locator('.card')
            .filter({ hasText: 'Product 995', has: page.locator('.badge', { hasText: 'active' }) })
            .count();
          const orLoc = page.getByTestId('card-990').or(page.getByTestId('card-10'));
          const orCount = await orLoc.count();
          const orFirst = await orLoc.first().getAttribute('data-testid');
          const dt = performance.now() - t0;
          assert(byId && byId.includes('Item 995'), 'getByTestId');
          assert(byText === 1, `getByText count=${byText}`);
          assert(filtered === 1, `filtered count=${filtered}`);
          assert(orCount === 2, `or count=${orCount}`);
          assert(orFirst === 'card-10', `or tree order: expected card-10, got ${orFirst}`);
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { byText: 1, filtered: 1, orCount: 2, orFirst: 'card-10' } };
      } finally {
        await browser.close();
      }
    },
  },
  {
    name: 'locator.click_and_hittest',
    group: 'locators',
    what: 'locator.click() latency + hit-test coordinate correctness',
    async run(binPath, baseUrl) {
      const browser = await chromium.launch({ bin: binPath });
      try {
        const ctx = await browser.newContext({ viewport: { width: 1280, height: 720 } });
        const page = await ctx.newPage();
        await page.goto(`${baseUrl}/interactive`);
        const btn = page.getByRole('button', { name: 'Target Click' });
        const box = await btn.boundingBox();
        assert(box && box.width > 10 && box.height > 10, 'button boundingBox');

        const warmup = 2;
        const n = itersFor(16, 4);
        const samples = [];
        let expectedClicks = 0;
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          await btn.click();
          const dt = performance.now() - t0;
          expectedClicks++;
          if (i >= 0) samples.push(dt);
        }
        const countStr = await page.locator('#click-count').textContent();
        const coordsStr = await page.locator('#click-coords').textContent();
        assert(Number(countStr) === expectedClicks, `clicks=${countStr}, expected=${expectedClicks}`);
        const [cx, cy] = coordsStr.split(',').map(Number);
        assert(cx >= box.x - 1 && cx <= box.x + box.width + 1 && cy >= box.y - 1 && cy <= box.y + box.height + 1, `click coords (${cx},${cy}) outside box ${JSON.stringify(box)}`);
        return { samplesMs: samples, checks: { expectedClicks, actualClicks: Number(countStr), inBox: true } };
      } finally {
        await browser.close();
      }
    },
  },
  {
    name: 'locator.fill_reads',
    group: 'locators',
    what: 'locator.fill() + textContent() + getAttribute() + isVisible() + isChecked()',
    async run(binPath, baseUrl) {
      const browser = await chromium.launch({ bin: binPath });
      try {
        const ctx = await browser.newContext({ viewport: { width: 1280, height: 720 } });
        const page = await ctx.newPage();
        await page.goto(`${baseUrl}/interactive`);
        const inp = page.getByLabel('Username');
        const chk = page.getByLabel('Accept');
        const panel = page.locator('#status-panel');
        const warmup = 2;
        const n = itersFor(20, 4);
        const samples = [];
        for (let i = -warmup; i < n; i++) {
          const val = `user_${i + warmup}`;
          const t0 = performance.now();
          await inp.fill(val);
          const gotVal = await inp.inputValue();
          const txt = await panel.textContent();
          const attr = await panel.getAttribute('data-state');
          const vis = await panel.isVisible();
          const checked = await chk.isChecked();
          const dt = performance.now() - t0;
          assert(gotVal === val, `fill value ${gotVal}`);
          assert(txt === 'Order #4821 confirmed', `textContent ${txt}`);
          assert(attr === 'ready', `attr ${attr}`);
          assert(vis === true, 'isVisible');
          assert(checked === true, 'isChecked');
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { text: 'Order #4821 confirmed', attr: 'ready', vis: true, checked: true } };
      } finally {
        await browser.close();
      }
    },
  },
  {
    name: 'locator.expect_matchers',
    group: 'locators',
    what: 'expect() matchers: plain text, regex text/contain, regex attr, CSS, class',
    async run(binPath, baseUrl) {
      const browser = await chromium.launch({ bin: binPath });
      try {
        const ctx = await browser.newContext({ viewport: { width: 1280, height: 720 } });
        const page = await ctx.newPage();
        await page.goto(`${baseUrl}/interactive`);
        const panel = page.locator('#status-panel');
        const warmup = 2;
        const n = itersFor(16, 4);
        const samples = [];
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          await expect(panel).toHaveText('Order #4821 confirmed');
          await expect(panel).toHaveText(/Order #\d+ confirmed/);
          await expect(panel).toContainText(/#\d+/);
          await expect(panel).toHaveAttribute('data-status', /^ok-\d+$/);
          await expect(panel).toHaveCSS('display', 'flex');
          await expect(panel).toHaveClass(/primary/);
          const dt = performance.now() - t0;
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { allMatchersPassed: true } };
      } finally {
        await browser.close();
      }
    },
  },
  {
    name: 'cdp.callFunctionOn.40kb',
    group: 'cdp',
    what: 'Repeated Runtime.callFunctionOn with 40KB functionDeclaration (stock Playwright pattern)',
    async run(binPath, baseUrl) {
      const lp = await Pyro.launch({ bin: binPath });
      try {
        await using page = await lp.page({ url: `${baseUrl}/dom-200` });
        await page.run([evaluate('document.title', 'title')]);
        const docEval = await page.send('Runtime.evaluate', { expression: 'document', returnByValue: false });
        const objectId = docEval.result.objectId;
        assert(objectId, 'document objectId');
        const warmup = 5;
        const n = itersFor(80, 10);
        const samples = [];
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          const r = await page.send('Runtime.callFunctionOn', {
            objectId,
            functionDeclaration: PW_40KB_FN,
            arguments: [{ value: '.item' }],
            returnByValue: true,
          });
          const dt = performance.now() - t0;
          assert(!r.exceptionDetails && r.result.value === 200, `callFunctionOn failed: ${JSON.stringify(r)}`);
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { declBytes: PW_40KB_FN.length, result: 200 } };
      } finally {
        lp.close();
      }
    },
  },
  {
    name: 'dom.mutate.1k',
    group: 'dom',
    what: 'Create, append 1,000 <p> elements with class+text, then remove container',
    async run(binPath, baseUrl) {
      const lp = await Pyro.launch({ bin: binPath });
      try {
        await using page = await lp.page({ url: `${baseUrl}/simple` });
        await page.run([evaluate('document.title', 'title')]);
        const expr = `(() => { const box = document.createElement('div'); document.body.appendChild(box);
          for (let i = 0; i < 1000; i++) { const e = document.createElement('p'); e.className = 'x' + (i % 10); e.textContent = 'p' + i; box.appendChild(e); }
          const n = box.childNodes.length; box.remove(); return n; })()`;
        const warmup = 3;
        const n = itersFor(40, 8);
        const samples = [];
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          const r = await page.send('Runtime.evaluate', { expression: expr, returnByValue: true });
          const dt = performance.now() - t0;
          assert(r.result.value === 1000, `mutate count ${r.result.value}`);
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { count: 1000 } };
      } finally {
        lp.close();
      }
    },
  },
  {
    name: 'dom.querySelectorAll.2k',
    group: 'dom',
    what: 'document.querySelectorAll(".item[data-k=\\"3\\"] span").length over 2,000 rows',
    async run(binPath, baseUrl) {
      const lp = await Pyro.launch({ bin: binPath });
      try {
        await using page = await lp.page({ url: `${baseUrl}/dom-2000` });
        await page.run([evaluate('document.title', 'title')]);
        const expr = `document.querySelectorAll('.item[data-k="3"] span').length`;
        const warmup = 5;
        const n = itersFor(120, 15);
        const samples = [];
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          const r = await page.send('Runtime.evaluate', { expression: expr, returnByValue: true });
          const dt = performance.now() - t0;
          assert(r.result.value === 286, `query count ${r.result.value}`);
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { count: 286 } };
      } finally {
        lp.close();
      }
    },
  },

  // ---- Group B: Rendering, Screenshots & PDF ----
  {
    name: 'render.fullpage.png',
    group: 'render',
    what: 'Full-page layout + paint + PNG screenshot (dashboard.html, 1280x720)',
    async run(binPath, baseUrl) {
      const lp = await Pyro.launch({ bin: binPath });
      try {
        const n = itersFor(8, 3);
        const samples = [];
        const stages = {};
        let refPng = null;
        // Measure fresh-page initial full-page layout + paint + PNG each iteration
        for (let i = -1; i < n; i++) {
          await using page = await lp.page({ url: `${baseUrl}/dashboard` });
          await page.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 720, deviceScaleFactor: 1, mobile: false });
          const nav = await page.run([evaluate('document.querySelectorAll("*").length', 'nodes')]);
          assert(nav.values.nodes > 100, `dashboard not loaded: nodes=${nav.values.nodes}`);
          const t0 = performance.now();
          const r = await page.send('Page.captureScreenshot', { format: 'png', captureBeyondViewport: true });
          const dt = performance.now() - t0;
          const buf = Buffer.from(r.data, 'base64');
          assert(buf.subarray(1, 4).toString('ascii') === 'PNG' && buf.length > 5000, 'valid full-page PNG');
          if (i === 0) refPng = buf;
          if (i >= 0) {
            samples.push(dt);
            if (r.pyro?.ms) {
              for (const [k, v] of Object.entries(r.pyro.ms)) {
                if (typeof v === 'number') (stages[k] ??= []).push(v);
              }
            }
          }
        }
        return { samplesMs: samples, stages, refs: { 'full-page.png': refPng }, checks: { bytes: refPng.length } };
      } finally {
        lp.close();
      }
    },
  },
  {
    name: 'render.fullpage.jpeg',
    group: 'render',
    what: 'Repeated viewport JPEG screenshot (quality=85, tests unpremultiply + turbojpeg reuse)',
    async run(binPath, baseUrl) {
      const lp = await Pyro.launch({ bin: binPath });
      try {
        await using page = await lp.page({ url: `${baseUrl}/dashboard` });
        await page.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 720, deviceScaleFactor: 1, mobile: false });
        const nav = await page.run([evaluate('document.querySelectorAll("*").length', 'nodes')]);
        assert(nav.values.nodes > 100, `dashboard not loaded: nodes=${nav.values.nodes}`);
        const warmup = 2;
        const n = itersFor(16, 4);
        const samples = [];
        const stages = {};
        let lastLen = 0;
        for (let i = -warmup; i < n; i++) {
          // Mutate 1 text node each iteration so JPEG encode actually runs (not cached)
          await page.send('Runtime.evaluate', {
            expression: `(() => { const el = document.querySelector('h1, td, p'); if (el) el.setAttribute('data-k', '${i}'); })()`,
          });
          const t0 = performance.now();
          const r = await page.send('Page.captureScreenshot', { format: 'jpeg', quality: 85 });
          const dt = performance.now() - t0;
          const buf = Buffer.from(r.data, 'base64');
          assert(buf[0] === 0xff && buf[1] === 0xd8 && buf[2] === 0xff && buf.length > 2000, 'valid JPEG');
          lastLen = buf.length;
          if (i >= 0) {
            samples.push(dt);
            if (r.pyro?.ms) {
              for (const [k, v] of Object.entries(r.pyro.ms)) {
                if (typeof v === 'number') (stages[k] ??= []).push(v);
              }
            }
          }
        }
        return { samplesMs: samples, stages, checks: { jpegBytes: lastLen } };
      } finally {
        lp.close();
      }
    },
  },
  {
    name: 'render.clip.deep_y',
    group: 'render',
    what: 'Area::Clip PNG screenshot at deep Y offset (y=8000px on 10,000px page)',
    async run(binPath, baseUrl) {
      const lp = await Pyro.launch({ bin: binPath });
      try {
        await using page = await lp.page({ url: `${baseUrl}/tall` });
        await page.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 720, deviceScaleFactor: 1, mobile: false });
        const nav = await page.run([evaluate('document.querySelectorAll(".tall-card").length', 'cards')]);
        assert(nav.values.cards === 200, `tall page cards=${nav.values.cards}`);
        const clip = { x: 20, y: 8000, width: 600, height: 300, scale: 1 };
        const warmup = 2;
        const n = itersFor(16, 4);
        const samples = [];
        const stages = {};
        let refPng = null;
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          const r = await page.send('Page.captureScreenshot', { format: 'png', clip });
          const dt = performance.now() - t0;
          const buf = Buffer.from(r.data, 'base64');
          assert(buf.subarray(1, 4).toString('ascii') === 'PNG' && buf.length > 500, 'valid clip PNG');
          if (i === 0) refPng = buf;
          if (i >= 0) {
            samples.push(dt);
            if (r.pyro?.ms) {
              for (const [k, v] of Object.entries(r.pyro.ms)) {
                if (typeof v === 'number') (stages[k] ??= []).push(v);
              }
            }
          }
        }
        const dim = decodePng(refPng);
        assert(dim.width === 600 && dim.height === 300, `clip dims ${dim.width}x${dim.height}`);
        return { samplesMs: samples, stages, refs: { 'clip-deep-y.png': refPng }, checks: { width: dim.width, height: dim.height } };
      } finally {
        lp.close();
      }
    },
  },
  {
    name: 'render.element.deep_y',
    group: 'render',
    what: 'Area::Element PNG screenshot of #card-162 at y=8100px',
    async run(binPath, baseUrl) {
      const browser = await chromium.launch({ bin: binPath });
      try {
        const ctx = await browser.newContext({ viewport: { width: 1280, height: 720 } });
        const page = await ctx.newPage();
        await page.goto(`${baseUrl}/tall`);
        const el = page.locator('#card-162');
        const warmup = 2;
        const n = itersFor(12, 4);
        const samples = [];
        let refPng = null;
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          const buf = await el.screenshot();
          const dt = performance.now() - t0;
          assert(buf.subarray(1, 4).toString('ascii') === 'PNG' && buf.length > 500, 'valid element PNG');
          if (i === 0) refPng = buf;
          if (i >= 0) samples.push(dt);
        }
        const dim = decodePng(refPng);
        assert(dim.height === 50 && dim.width >= 1000, `element dims ${dim.width}x${dim.height}`);
        return { samplesMs: samples, refs: { 'element-deep-y.png': refPng }, checks: { width: dim.width, height: dim.height } };
      } finally {
        await browser.close();
      }
    },
  },
  {
    name: 'render.repeat.tiny_mutation',
    group: 'render',
    what: 'Repeated PNG screenshot after 1-text-node DOM mutation (repeat.ts style)',
    async run(binPath, baseUrl) {
      const lp = await Pyro.launch({ bin: binPath });
      try {
        await using page = await lp.page({ url: `${baseUrl}/dashboard` });
        await page.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 720, deviceScaleFactor: 1, mobile: false });
        const ok = await page.run([
          evaluate(
            `(() => {
            const cell = [...document.querySelectorAll('tbody td, td, li, p, span')].find(e => e.firstChild && e.firstChild.nodeType === 3 && e.firstChild.data.trim());
            window.__bench = { cell: cell.firstChild, text: cell.firstChild.data, n: 0 };
            return !!cell;
          })()`,
            'ok',
          ),
        ]);
        assert(ok.values.ok === true, 'setup tiny mutation cell');
        // Warmup
        for (let i = 0; i < 3; i++) {
          await page.send('Runtime.evaluate', { expression: `__bench.cell.data = __bench.text + ' w' + ${i};` });
          await page.send('Page.captureScreenshot', { format: 'png' });
        }
        const n = itersFor(20, 5);
        const samples = [];
        const stages = {};
        let refPng = null;
        for (let i = 0; i < n; i++) {
          await page.send('Runtime.evaluate', { expression: `__bench.cell.data = __bench.text + ' #' + ${i + 1};` });
          const t0 = performance.now();
          const r = await page.send('Page.captureScreenshot', { format: 'png' });
          const dt = performance.now() - t0;
          const buf = Buffer.from(r.data, 'base64');
          assert(buf.subarray(1, 4).toString('ascii') === 'PNG', 'valid PNG');
          if (i === 0) refPng = buf; // deterministic state "#1"
          samples.push(dt);
          if (r.pyro?.ms) {
            for (const [k, v] of Object.entries(r.pyro.ms)) {
              if (typeof v === 'number') (stages[k] ??= []).push(v);
            }
          }
        }
        return { samplesMs: samples, stages, refs: { 'repeat-mutated.png': refPng }, checks: { bytes: refPng.length } };
      } finally {
        lp.close();
      }
    },
  },
  {
    name: 'render.rich_spans.relayout',
    group: 'render',
    what: '200 styled-<span> rich-text paragraphs re-layout + screenshot (Parley span-edge cache)',
    async run(binPath, baseUrl) {
      const lp = await Pyro.launch({ bin: binPath });
      try {
        await using page = await lp.page({ url: `${baseUrl}/rich-spans` });
        await page.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 720, deviceScaleFactor: 1, mobile: false });
        const nav = await page.run([evaluate('document.querySelectorAll("p.rich").length', 'paras')]);
        assert(nav.values.paras === 200, `rich-spans paras=${nav.values.paras}`);
        // Initial capture
        await page.send('Page.captureScreenshot', { format: 'png' });
        const warmup = 2;
        const n = itersFor(12, 4);
        const samples = [];
        const stages = {};
        let refPng = null;
        for (let i = -warmup; i < n; i++) {
          // Toggle class on 1 paragraph and resize body width slightly to force relayout across paragraphs
          const toggle = i % 2 === 0;
          await page.send('Runtime.evaluate', {
            expression: `document.getElementById('rp-0').classList.toggle('toggled', ${toggle}); document.body.style.width = '${toggle ? 1240 : 1248}px';`,
          });
          const t0 = performance.now();
          const r = await page.send('Page.captureScreenshot', { format: 'png' });
          const dt = performance.now() - t0;
          const buf = Buffer.from(r.data, 'base64');
          assert(buf.subarray(1, 4).toString('ascii') === 'PNG', 'valid rich-spans PNG');
          if (i === 0) refPng = buf; // deterministic state: toggle=true, width=1240px
          if (i >= 0) {
            samples.push(dt);
            if (r.pyro?.ms) {
              for (const [k, v] of Object.entries(r.pyro.ms)) {
                if (typeof v === 'number') (stages[k] ??= []).push(v);
              }
            }
          }
        }
        return { samplesMs: samples, stages, refs: { 'rich-spans.png': refPng }, checks: { bytes: refPng.length } };
      } finally {
        lp.close();
      }
    },
  },
  {
    name: 'render.pdf.multipage',
    group: 'render',
    what: '12-page structured PDF generation via Page.printToPDF',
    async run(binPath, baseUrl) {
      const lp = await Pyro.launch({ bin: binPath });
      try {
        await using page = await lp.page({ url: `${baseUrl}/multipage-pdf` });
        await page.send('Emulation.setDeviceMetricsOverride', { width: 794, height: 1123, deviceScaleFactor: 1, mobile: false });
        const nav = await page.run([evaluate('document.querySelectorAll(".sheet").length', 'sheets')]);
        assert(nav.values.sheets === 12, `pdf sheets=${nav.values.sheets}`);
        const warmup = 1;
        const n = itersFor(8, 3);
        const samples = [];
        let pageCount = 0;
        let pdfBytes = 0;
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          const r = await page.send('Page.printToPDF', {
            printBackground: true,
            paperWidth: 8.27,
            paperHeight: 11.69,
            marginTop: 0.4,
            marginBottom: 0.4,
            marginLeft: 0.4,
            marginRight: 0.4,
          });
          const dt = performance.now() - t0;
          const buf = Buffer.from(r.data, 'base64');
          assert(buf.subarray(0, 4).toString('ascii') === '%PDF', 'valid PDF header');
          if (i === 0) {
            const pdfText = buf.toString('latin1');
            pageCount = (pdfText.match(/\/Type\s*\/Page\b/g) || []).length;
            pdfBytes = buf.length;
            assert(pageCount >= 12, `expected >= 12 PDF pages, got ${pageCount}`);
          }
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { pageCount, pdfBytes } };
      } finally {
        lp.close();
      }
    },
  },
  // ---- Group D: Expanded CSS & Locator Matrix ----
  {
    name: 'css.pseudo_and_combinators',
    group: 'dom',
    what: 'CSS pseudo-classes, sibling/child combinators, attr prefix, closest & matches on /locator-matrix',
    async run(binPath, baseUrl) {
      const lp = await Pyro.launch({ bin: binPath });
      try {
        await using page = await lp.page({ url: `${baseUrl}/locator-matrix` });
        await page.run([evaluate('document.title', 'title')]);
        const expr = `(() => {
          const a = document.querySelectorAll('tr:nth-child(2n) td').length;
          const b = document.querySelectorAll('input:not([disabled])').length;
          const c = document.querySelectorAll('input:checked').length;
          const d = document.querySelectorAll('tr:first-child').length;
          const e = document.querySelectorAll('tr + tr').length;
          const f = document.querySelectorAll(':is(button, a)').length;
          const g = document.querySelectorAll('tr > td.cell').length;
          const h = document.querySelectorAll('[data-testid^="pay-"]').length;
          const td = document.querySelector('td.cell');
          const cl = td && td.closest('table') ? 1 : 0;
          const mt = td && td.matches('td.cell') ? 1 : 0;
          return [a, b, c, d, e, f, g, h, cl, mt];
        })()`;
        const warmup = 3;
        const n = itersFor(40, 6);
        const samples = [];
        let counts = null;
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          const r = await page.send('Runtime.evaluate', { expression: expr, returnByValue: true });
          const dt = performance.now() - t0;
          counts = r.result.value;
          assert(
            Array.isArray(counts) &&
              counts[0] === 600 &&
              counts[1] === 150 &&
              counts[2] === 20 &&
              counts[3] === 1 &&
              counts[4] === 399 &&
              counts[5] === 116 &&
              counts[6] === 1200 &&
              counts[7] === 10 &&
              counts[8] === 1 &&
              counts[9] === 1,
            `unexpected css.pseudo_and_combinators counts: ${JSON.stringify(counts)}`,
          );
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { counts } };
      } finally {
        lp.close();
      }
    },
  },
  {
    name: 'css.strict_limit2',
    group: 'locators',
    what: 'Strict single/nth CSS locators on /dom-2000 (.first(), .nth(5), #id, compound)',
    async run(binPath, baseUrl) {
      const browser = await chromium.launch({ bin: binPath });
      try {
        const ctx = await browser.newContext({ viewport: { width: 1280, height: 720 } });
        const page = await ctx.newPage();
        await page.goto(`${baseUrl}/dom-2000`);
        const l1 = page.locator('.item').first();
        const l2 = page.locator('.item').nth(5);
        const l3 = page.locator('#i1999');
        const l4 = page.locator('.item[data-k="3"] span').first();
        const warmup = 2;
        const n = itersFor(24, 4);
        const samples = [];
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          const a = await l1.getAttribute('id');
          const b = await l2.getAttribute('id');
          const c = await l3.getAttribute('data-k');
          const d = await l4.textContent();
          const dt = performance.now() - t0;
          assert(a === 'i0' && b === 'i5' && c === '4' && d === 'row 3', `css.strict_limit2: ${a} ${b} ${c} ${d}`);
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { a: 'i0', b: 'i5', c: '4', d: 'row 3' } };
      } finally {
        await browser.close();
      }
    },
  },
  {
    name: 'locator.placeholder_alt_title',
    group: 'locators',
    what: 'getByPlaceholder + getByAltText + getByTitle on /locator-matrix',
    async run(binPath, baseUrl) {
      const browser = await chromium.launch({ bin: binPath });
      try {
        const ctx = await browser.newContext({ viewport: { width: 1280, height: 720 } });
        const page = await ctx.newPage();
        await page.goto(`${baseUrl}/locator-matrix`);
        const l1 = page.getByPlaceholder('Field 199');
        const l2 = page.getByAltText('Banner 99');
        const l3 = page.getByTitle('Tip 99');
        const warmup = 2;
        const n = itersFor(20, 4);
        const samples = [];
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          const v1 = await l1.inputValue();
          const v2 = await l2.getAttribute('alt');
          const v3 = await l3.textContent();
          const dt = performance.now() - t0;
          assert(v1 === 'v199' && v2 === 'Banner 99' && v3 === 'Tip 99', `got ${v1} / ${v2} / ${v3}`);
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { v1: 'v199', v2: 'Banner 99', v3: 'Tip 99' } };
      } finally {
        await browser.close();
      }
    },
  },
  {
    name: 'locator.xpath',
    group: 'locators',
    what: 'Repeated XPath locators (//button, //*[@data-testid], //tr[td=...]) on /locator-matrix',
    async run(binPath, baseUrl) {
      const browser = await chromium.launch({ bin: binPath });
      try {
        const ctx = await browser.newContext({ viewport: { width: 1280, height: 720 } });
        const page = await ctx.newPage();
        await page.goto(`${baseUrl}/locator-matrix`);
        const l1 = page.locator('xpath=//button');
        const l2 = page.locator('xpath=//*[@data-testid="pay-160"]');
        const l3 = page.locator('xpath=//tr[td="R200"]');
        const warmup = 2;
        const n = itersFor(16, 4);
        const samples = [];
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          const c1 = await l1.count();
          const t2 = await l2.textContent();
          const r3 = await l3.getAttribute('data-row');
          const dt = performance.now() - t0;
          assert(c1 === 16 && t2 === 'Pay 160' && r3 === '200', `xpath got ${c1} / ${t2} / ${r3}`);
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { c1: 16, t2: 'Pay 160', r3: '200' } };
      } finally {
        await browser.close();
      }
    },
  },
  {
    name: 'locator.text_variants',
    group: 'locators',
    what: 'getByText exact, regex, and legacy text="..." on /cards',
    async run(binPath, baseUrl) {
      const browser = await chromium.launch({ bin: binPath });
      try {
        const ctx = await browser.newContext({ viewport: { width: 1280, height: 720 } });
        const page = await ctx.newPage();
        await page.goto(`${baseUrl}/cards`);
        const l1 = page.getByText('Product 995 description', { exact: true });
        const l2 = page.getByText(/Product 99[05] description/);
        const l3 = page.locator('text="Item 995"');
        const warmup = 2;
        const n = itersFor(16, 4);
        const samples = [];
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          const c1 = await l1.count();
          const c2 = await l2.count();
          const c3 = await l3.count();
          const dt = performance.now() - t0;
          assert(c1 === 1 && c2 === 2 && c3 === 1, `text_variants got ${c1} ${c2} ${c3}`);
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { c1: 1, c2: 2, c3: 1 } };
      } finally {
        await browser.close();
      }
    },
  },
  {
    name: 'locator.role_states_and_testid_regex',
    group: 'locators',
    what: 'getByRole with checked/disabled states + getByTestId regex on /locator-matrix',
    async run(binPath, baseUrl) {
      const browser = await chromium.launch({ bin: binPath });
      try {
        const ctx = await browser.newContext({ viewport: { width: 1280, height: 720 } });
        const page = await ctx.newPage();
        await page.goto(`${baseUrl}/locator-matrix`);
        const l1 = page.getByRole('checkbox', { checked: true });
        const l2 = page.getByRole('button', { disabled: true });
        const l3 = page.getByTestId(/^pay-1\d0$/);
        const warmup = 2;
        const n = itersFor(16, 4);
        const samples = [];
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          const c1 = await l1.count();
          const c2 = await l2.count();
          const c3 = await l3.count();
          const dt = performance.now() - t0;
          assert(c1 === 20 && c2 === 6 && c3 === 2, `role_states_testid_regex got ${c1} ${c2} ${c3}`);
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { c1: 20, c2: 6, c3: 2 } };
      } finally {
        await browser.close();
      }
    },
  },
  {
    name: 'locator.combinators',
    group: 'locators',
    what: '.and(), chained within, filter({ hasNot, hasNotText }), .nth(3) on /locator-matrix',
    async run(binPath, baseUrl) {
      const browser = await chromium.launch({ bin: binPath });
      try {
        const ctx = await browser.newContext({ viewport: { width: 1280, height: 720 } });
        const page = await ctx.newPage();
        await page.goto(`${baseUrl}/locator-matrix`);
        const lAnd = page.locator('button').and(page.locator('[data-testid^="pay-"]'));
        const lWithin = page.locator('table').locator('tr').locator('button');
        const lFilter = page
          .locator('.mcard')
          .filter({ hasNot: page.locator('.disabled'), hasNotText: 'skip' });
        const warmup = 2;
        const n = itersFor(16, 4);
        const samples = [];
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          const cAnd = await lAnd.count();
          const nth3 = await lWithin.nth(3).textContent();
          const cFilt = await lFilter.count();
          const dt = performance.now() - t0;
          assert(cAnd === 10 && nth3 === 'Pay 80' && cFilt === 25, `combinators got ${cAnd} / ${nth3} / ${cFilt}`);
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { cAnd: 10, nth3: 'Pay 80', cFilt: 25 } };
      } finally {
        await browser.close();
      }
    },
  },
  {
    name: 'locator.aria_snapshot',
    group: 'locators',
    what: 'page.locator("body").ariaSnapshot() on /interactive',
    async run(binPath, baseUrl) {
      const browser = await chromium.launch({ bin: binPath });
      try {
        const ctx = await browser.newContext({ viewport: { width: 1280, height: 720 } });
        const page = await ctx.newPage();
        await page.goto(`${baseUrl}/interactive`);
        const body = page.locator('body');
        const warmup = 2;
        const n = itersFor(16, 4);
        const samples = [];
        let snapLen = 0;
        for (let i = -warmup; i < n; i++) {
          const t0 = performance.now();
          const snap = await body.ariaSnapshot();
          const dt = performance.now() - t0;
          assert(typeof snap === 'string' && snap.includes('Target Click'), 'ariaSnapshot missing Target Click');
          snapLen = snap.length;
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { snapLen } };
      } finally {
        await browser.close();
      }
    },
  },
  {
    name: 'locator.post_mutation',
    group: 'locators',
    what: 'Mutate DOM then query getByRole, getByLabel, and tr:last-child on /locator-matrix',
    async run(binPath, baseUrl) {
      const browser = await chromium.launch({ bin: binPath });
      try {
        const ctx = await browser.newContext({ viewport: { width: 1280, height: 720 } });
        const page = await ctx.newPage();
        await page.goto(`${baseUrl}/locator-matrix`);
        const warmup = 2;
        const n = itersFor(12, 3);
        const samples = [];
        for (let i = -warmup; i < n; i++) {
          const idx = i + warmup;
          const t0 = performance.now();
          await page.evaluate((k) => {
            const tb = document.querySelector('#matrix-table tbody');
            const tr = document.createElement('tr');
            tr.className = 'row';
            tr.setAttribute('data-row', String(1000 + k));
            tr.innerHTML = `<td class="cell item">Dyn ${k}</td><td class="cell"><button>DynBtn ${k}</button></td>`;
            tb.appendChild(tr);
            const inp = document.getElementById('f-0');
            inp.setAttribute('aria-label', 'DynLabel ' + k);
          }, idx);
          const btnText = await page.getByRole('button', { name: `DynBtn ${idx}` }).textContent();
          const lblVal = await page.getByLabel(`DynLabel ${idx}`).inputValue();
          const lastRow = await page.locator('tr:last-child').getAttribute('data-row');
          const dt = performance.now() - t0;
          assert(
            btnText === `DynBtn ${idx}` && lblVal === 'v0' && lastRow === String(1000 + idx),
            `post_mutation got ${btnText} / ${lblVal} / ${lastRow}`,
          );
          if (i >= 0) samples.push(dt);
        }
        return { samplesMs: samples, checks: { mutated: true } };
      } finally {
        await browser.close();
      }
    },
  },
];

// ---------- --list ----------
if (flag('--list')) {
  for (const s of SCENARIOS) console.log(`${s.name.padEnd(32)} [${s.group}] ${s.what}`);
  process.exit(0);
}

if (BINS.length === 0) {
  console.error('error: pass at least one --bin [label=]/path/to/pyro');
  process.exit(2);
}
for (const b of BINS) {
  if (!fs.existsSync(b.path)) {
    console.error(`error: binary not found: ${b.path}`);
    process.exit(2);
  }
}

const activeScenarios = FILTER ? SCENARIOS.filter((s) => FILTER.test(s.name)) : SCENARIOS;
if (activeScenarios.length === 0) {
  console.error(`error: --filter matched 0 scenarios`);
  process.exit(2);
}

// ---------- Run benchmark ----------
const server = startServer();
const baseUrl = `http://127.0.0.1:${server.port}`;

const results = {
  schema: 'pyro-render-locator-ab/1',
  timestamp: new Date().toISOString(),
  rounds: ROUNDS,
  scale: SCALE,
  binaries: BINS.map((b) => ({ label: b.label, path: b.path, sha256: sha256File(b.path) })),
  scenarios: {},
  verification: { passed: true, diffs: {}, errors: [] },
};

const savedRefs = {}; // refName -> Buffer (from first binary, round 0)

let anyFailed = false;

try {
  for (const s of activeScenarios) {
    results.scenarios[s.name] = { group: s.group, what: s.what, binaries: {} };
    for (const b of BINS) {
      results.scenarios[s.name].binaries[b.label] = { roundMedians: [], allSamples: [], stages: {}, checks: null, error: null };
    }

    for (let r = 0; r < ROUNDS; r++) {
      // Interleave order on alternating rounds (AB, BA, AB, ...)
      const order = r % 2 === 0 ? BINS : [...BINS].reverse();
      for (const b of order) {
        const slot = results.scenarios[s.name].binaries[b.label];
        process.stderr.write(`[r${r + 1}/${ROUNDS}] ${s.name} (${b.label}) ... `);
        try {
          const out = await s.run(b.path, baseUrl);
          const med = median(out.samplesMs);
          slot.roundMedians.push(med);
          slot.allSamples.push(...out.samplesMs);
          slot.checks = out.checks;
          if (out.stages) {
            for (const [k, vals] of Object.entries(out.stages)) {
              (slot.stages[k] ??= []).push(...vals);
            }
          }
          if (out.refs) {
            for (const [refName, buf] of Object.entries(out.refs)) {
              if (r === 0 && b === BINS[0] && !savedRefs[refName]) {
                savedRefs[refName] = buf;
              }
              // Verify against --verify-baseline if provided
              if (VERIFY_BASELINE && r === 0) {
                const refPath = path.join(VERIFY_BASELINE, 'refs', refName);
                if (fs.existsSync(refPath)) {
                  const cmp = comparePng(fs.readFileSync(refPath), buf);
                  const key = `${b.label}:${refName}`;
                  results.verification.diffs[key] = cmp;
                  if (cmp.dimensionMismatch || cmp.diffRatio > MAX_DIFF_RATIO) {
                    results.verification.passed = false;
                    results.verification.errors.push(
                      `visual drift on ${key}: diffPixels=${cmp.diffPixels}/${cmp.totalPixels} (${(cmp.diffRatio * 100).toFixed(4)}%), maxCh=${cmp.maxChannelDiff}${cmp.dimensionMismatch ? ` dim=${cmp.dimensionMismatch}` : ''}`,
                    );
                    anyFailed = true;
                  }
                }
              }
              // Also cross-verify candidate vs base in 2-binary A/B mode on round 0
              if (BINS.length >= 2 && r === 0 && b !== BINS[0] && savedRefs[refName]) {
                const cmp = comparePng(savedRefs[refName], buf);
                const key = `ab:${b.label}_vs_${BINS[0].label}:${refName}`;
                results.verification.diffs[key] = cmp;
                if (cmp.dimensionMismatch || cmp.diffRatio > MAX_DIFF_RATIO) {
                  results.verification.passed = false;
                  results.verification.errors.push(
                    `A/B visual drift on ${key}: diffPixels=${cmp.diffPixels}/${cmp.totalPixels} (${(cmp.diffRatio * 100).toFixed(4)}%), maxCh=${cmp.maxChannelDiff}`,
                  );
                  anyFailed = true;
                }
              }
            }
          }
          process.stderr.write(`${med.toFixed(2)} ms\n`);
        } catch (err) {
          slot.error = String(err?.stack || err);
          anyFailed = true;
          process.stderr.write(`FAILED: ${err?.message || err}\n`);
        }
      }
    }

    // Finalize summary stats for this scenario
    for (const b of BINS) {
      const slot = results.scenarios[s.name].binaries[b.label];
      slot.summary = summarize(slot.allSamples);
      slot.roundSummary = summarize(slot.roundMedians);
      const stageMedians = {};
      for (const [k, vals] of Object.entries(slot.stages)) stageMedians[k] = Number(median(vals).toFixed(3));
      slot.stageMedians = stageMedians;
      delete slot.allSamples;
      delete slot.stages;
    }
  }
} finally {
  server.stop(true);
}

// ---------- Format Markdown report ----------
const lines = [];
lines.push(`# Render & Locator Benchmark Report`);
lines.push('');
lines.push(`- Date: \`${results.timestamp}\``);
lines.push(`- Rounds: ${ROUNDS}, Scale: ${SCALE}`);
for (const b of results.binaries) {
  lines.push(`- Binary \`${b.label}\`: \`${b.path}\` (sha256 \`${b.sha256.slice(0, 12)}\`)`);
}
lines.push('');

if (BINS.length === 1) {
  const lbl = BINS[0].label;
  lines.push(`| Scenario | Group | Median (ms) | p95 (ms) | Min (ms) | Samples | Notes / Browser Stages |`);
  lines.push(`|---|---|---:|---:|---:|---:|---|`);
  for (const s of activeScenarios) {
    const slot = results.scenarios[s.name].binaries[lbl];
    if (slot.error) {
      lines.push(`| \`${s.name}\` | ${s.group} | FAIL | - | - | 0 | ${slot.error.split('\n')[0]} |`);
      continue;
    }
    const sm = slot.summary;
    const stageStr = Object.keys(slot.stageMedians).length
      ? Object.entries(slot.stageMedians)
          .filter(([k]) => ['snapshot', 'layout', 'scene', 'raster', 'encode', 'total'].includes(k))
          .map(([k, v]) => `${k}=${v}`)
          .join(' ')
      : Object.entries(slot.checks || {})
          .map(([k, v]) => `${k}=${v}`)
          .join(' ');
    lines.push(`| \`${s.name}\` | ${s.group} | ${sm.median.toFixed(2)} | ${sm.p95.toFixed(2)} | ${sm.min.toFixed(2)} | ${sm.n} | ${stageStr} |`);
  }
} else {
  const [b0, b1] = BINS;
  lines.push(`| Scenario | Group | ${b0.label} med (ms) | ${b1.label} med (ms) | Delta | Speedup | p-val |`);
  lines.push(`|---|---|---:|---:|---:|---:|---:|`);
  for (const s of activeScenarios) {
    const s0 = results.scenarios[s.name].binaries[b0.label];
    const s1 = results.scenarios[s.name].binaries[b1.label];
    if (s0.error || s1.error) {
      lines.push(`| \`${s.name}\` | ${s.group} | ${s0.error ? 'FAIL' : s0.summary.median.toFixed(2)} | ${s1.error ? 'FAIL' : s1.summary.median.toFixed(2)} | - | - | - |`);
      continue;
    }
    const m0 = s0.summary.median;
    const m1 = s1.summary.median;
    const pct = ((m1 - m0) / m0) * 100;
    const speedup = m0 / m1;
    const mw = mannWhitney(s0.roundMedians, s1.roundMedians);
    lines.push(
      `| \`${s.name}\` | ${s.group} | ${m0.toFixed(2)} | ${m1.toFixed(2)} | ${pct >= 0 ? '+' : ''}${pct.toFixed(1)}% | ${speedup.toFixed(2)}x | ${mw.p.toFixed(3)} |`,
    );
  }
}

if (Object.keys(results.verification.diffs).length > 0) {
  lines.push('');
  lines.push(`## Visual Pixel-Diff Verification (${results.verification.passed ? 'PASS' : 'FAIL'})`);
  lines.push('');
  lines.push(`| Target | Dimensions | Exact Bytes | Diff Pixels | Max Channel Diff | Diff Ratio |`);
  lines.push(`|---|---|---|---:|---:|---:|`);
  for (const [k, d] of Object.entries(results.verification.diffs)) {
    lines.push(
      `| \`${k}\` | ${d.width}x${d.height} | ${d.exactBytes ? 'yes' : 'no'} | ${d.diffPixels} / ${d.totalPixels} | ${d.maxChannelDiff} | ${(d.diffRatio * 100).toFixed(4)}% |`,
    );
  }
}

if (results.verification.errors.length > 0) {
  lines.push('');
  lines.push('### Verification Errors');
  for (const e of results.verification.errors) lines.push(`- ${e}`);
}

const md = lines.join('\n') + '\n';
console.log('\n' + md);

// ---------- Persist outputs ----------
if (SAVE_BASELINE) {
  fs.mkdirSync(path.join(SAVE_BASELINE, 'refs'), { recursive: true });
  const refMeta = {};
  for (const [name, buf] of Object.entries(savedRefs)) {
    const p = path.join(SAVE_BASELINE, 'refs', name);
    fs.writeFileSync(p, buf);
    const dim = decodePng(buf);
    refMeta[name] = { bytes: buf.length, width: dim.width, height: dim.height, sha256: sha256Buf(buf) };
  }
  results.savedRefs = refMeta;
  fs.writeFileSync(path.join(SAVE_BASELINE, 'baseline.json'), JSON.stringify(results, null, 2) + '\n');
  fs.writeFileSync(path.join(SAVE_BASELINE, 'baseline.md'), md);
  process.stderr.write(`Saved baseline + ${Object.keys(refMeta).length} reference PNGs to ${SAVE_BASELINE}\n`);
}

if (OUT) {
  fs.mkdirSync(path.dirname(OUT), { recursive: true });
  fs.writeFileSync(OUT, JSON.stringify(results, null, 2) + '\n');
  const mdPath = OUT.endsWith('.json') ? OUT.slice(0, -5) + '.md' : OUT + '.md';
  fs.writeFileSync(mdPath, md);
  process.stderr.write(`Wrote results to ${OUT} and ${mdPath}\n`);
}

process.exit(anyFailed ? 1 : 0);
