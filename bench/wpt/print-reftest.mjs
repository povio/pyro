// Print reftests for run.mjs --kind print-reftest: render a test and its references to PDF via CDP
// Page.printToPDF (WPT's default 5x3 in / zero-margin geometry, honoring @page via preferCSSPageSize), rasterize
// each page at 96 DPI with pdftoppm, and compare page images with WPT's reftest rules.
import { execFile } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';
import { discoverReftests, documentError } from './lib.mjs';
import { difference, equalWithin, fuzzyFor, settle } from './reftest.mjs';
import { decodePng } from '../fidelity/image.ts';

const execFileAsync = promisify(execFile);

export const PRINT_REFTEST_DIRS = ['.'];

/** Every print reftest under `dirs` (files ending in -print before extension or under a print/ directory). */
export function discoverPrintReftests(wpt, dirs, opts = {}) {
  return discoverReftests(wpt, dirs, { ...opts, print: true });
}

const pageNum = (name) => Number(name.match(/-(\d+)\.png$/)?.[1] ?? 0);

/** Rasterizes base64 PDF bytes into an array of { width, height, data: Buffer } images (one per PDF page). */
export async function rasterizePdf(pdfBase64) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pyro-print-reftest-'));
  const pdfPath = path.join(dir, 'out.pdf');
  const prefix = path.join(dir, 'page');
  try {
    fs.writeFileSync(pdfPath, Buffer.from(pdfBase64, 'base64'));
    await execFileAsync('pdftoppm', ['-png', '-r', '96', pdfPath, prefix], { maxBuffer: 16 << 20 });
    const files = fs.readdirSync(dir).filter((f) => f.startsWith('page-') && f.endsWith('.png')).sort((a, b) => pageNum(a) - pageNum(b));
    return files.map((f) => {
      const img = decodePng(fs.readFileSync(path.join(dir, f)));
      return { width: img.width, height: img.height, data: Buffer.from(img.data.buffer, img.data.byteOffset, img.data.byteLength) };
    });
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

/** Compares test page images against reference page-image arrays under WPT's match/mismatch & fuzzy rules. */
export function printVerdict(t, testPages, refPageSets) {
  const parts = [];
  const cmp = t.refs.map((r, i) => {
    const refPages = refPageSets[i];
    if (testPages.length !== refPages.length) {
      parts.push(`${r.rel} ${r.url.split('/').pop()}: page count ${testPages.length} vs ${refPages.length}`);
      return { rel: r.rel, eq: false };
    }
    const fuzzy = fuzzyFor(t, r.url);
    let maxPixels = 0, maxDiff = 0, sizeDiff = false, eq = true;
    for (let p = 0; p < testPages.length; p++) {
      const d = difference(testPages[p], refPages[p]);
      if (d.size) sizeDiff = true;
      if (d.pixels > maxPixels) maxPixels = d.pixels;
      if (d.max > maxDiff) maxDiff = d.max;
      if (!equalWithin(d, fuzzy)) eq = false;
    }
    parts.push(`${r.rel} ${r.url.split('/').pop()}: ${testPages.length}p, ${sizeDiff ? 'size differs' : `${maxPixels} px differ, max ${maxDiff}`}${t.fuzzy ? ` (fuzzy ${JSON.stringify(fuzzy ?? null)})` : ''}`);
    return { rel: r.rel, eq };
  });
  const matches = cmp.filter((c) => c.rel === '==');
  const pass = (!matches.length || matches.some((c) => c.eq)) && cmp.filter((c) => c.rel === '!=').every((c) => !c.eq);
  return { pass, msg: parts.join('; ') };
}

async function renderPrint(page, cdp, base, url, pageRanges, deadline, st) {
  const left = () => Math.max(1, deadline - Date.now());
  let t = Date.now();
  const lap = (k) => { if (st) { const n = Date.now(); st[k] = (st[k] ?? 0) + n - t; t = n; } };
  if (Date.now() >= deadline) return { timeout: true, late: true };
  const response = await page.goto(url === 'about:blank' ? url : `${base}/${url}`, { waitUntil: 'commit', timeout: left() })
    .then((r) => ({ r }), (e) => (Date.now() >= deadline && /Timeout/.test(String(e.message)) ? null : Promise.reject(e)));
  if (!response) return { timeout: true };
  const bad = documentError(response.r, url);
  if (bad) throw new Error(bad);
  lap('goto');
  for (;;) {
    const r = await page.evaluate(settle, left()).catch((e) => (Date.now() < deadline && /destroyed|navigat/i.test(String(e.message)) ? null : Promise.reject(e)));
    lap('settle');
    if (r?.done) {
      const pdf = await cdp.send('Page.printToPDF', {
        paperWidth: 5,
        paperHeight: 3,
        marginTop: 0,
        marginBottom: 0,
        marginLeft: 0,
        marginRight: 0,
        printBackground: true,
        preferCSSPageSize: true,
        ...(pageRanges ? { pageRanges } : {}),
      });
      const pages = await rasterizePdf(pdf.data);
      lap('capture');
      return pages;
    }
    if (r) return { timeout: true, wait: r.wait };
  }
}

export const printRefKey = (base, url, pageRanges = '') => `${pageRanges}|${url === 'about:blank' ? url : `${base}/${url}`}`;
const cache = new Map();
const CACHE_MAX = 48;

async function renderPrintRef(page, cdp, base, url, pageRanges, deadline, st) {
  const key = printRefKey(base, url, pageRanges);
  const hit = cache.get(key);
  if (hit) { cache.delete(key); cache.set(key, hit); if (st) st.cached = (st.cached ?? 0) + 1; return hit; }
  if (st) st.renders = (st.renders ?? 0) + 1;
  const r = await renderPrint(page, cdp, base, url, pageRanges, deadline, st);
  if (r.timeout) return r;
  cache.set(key, r);
  if (cache.size > CACHE_MAX) cache.delete(cache.keys().next().value);
  return r;
}

/** One print reftest: { status, ms, subtests } as run.mjs records it, or throws. */
export async function runPrintReftest(page, t, base, limit) {
  const t0 = Date.now();
  const deadline = t0 + limit;
  const st = { renders: 1 };
  const cdp = await page.context().newCDPSession(page);
  st.setup = Date.now() - t0;
  try {
    const testPages = await renderPrint(page, cdp, base, t.url, t.pageRanges, deadline, st);
    if (testPages.timeout) return { status: 'timeout', ms: Date.now() - t0, subtests: [], stages: st, error: testPages.wait ? 'reftest-wait was not removed' : 'the page did not load' };
    const refs = [];
    for (const r of t.refs) {
      const refPages = await renderPrintRef(page, cdp, base, r.url, t.pageRanges, deadline, st);
      if (refPages.timeout) return { status: 'timeout', ms: Date.now() - t0, subtests: [], stages: st, error: refPages.late ? `no time left for reference ${r.url}` : `reference ${r.url} ${refPages.wait ? 'kept reftest-wait' : 'did not load'}` };
      refs.push(refPages);
    }
    const t1 = Date.now();
    const v = printVerdict(t, testPages, refs);
    st.compare = Date.now() - t1;
    return { status: 'complete', ms: Date.now() - t0, stages: st, subtests: [{ name: 'print-reftest', status: v.pass ? 'Pass' : 'Fail', msg: v.msg.slice(0, 300) }] };
  } finally {
    cdp.detach().catch(() => {});
  }
}
