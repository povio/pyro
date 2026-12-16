// bun test bench/wpt/print-reftest.test.mjs
import { expect, test } from 'bun:test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { discoverPrintReftests, printVerdict } from './print-reftest.mjs';

test('discoverPrintReftests finds -print.* and print/ tests, parses reftest-pages and fuzzy, and excludes non-print reftests', () => {
  const wpt = fs.mkdtempSync(path.join(os.tmpdir(), 'print-reftest-disc-'));
  const put = (rel, src) => {
    fs.mkdirSync(path.dirname(path.join(wpt, rel)), { recursive: true });
    fs.writeFileSync(path.join(wpt, rel), src);
  };
  try {
    put('css/css-page/ref.html', '<p>ref');
    put('css/css-page/page-size-001-print.html', '<meta name="reftest-pages" content="1-2"><meta name="fuzzy" content="0-1;0-10"><link rel="match" href="ref.html"><p>x');
    put('css/css-page/print/page-break-001.html', '<meta name="timeout" content="long"><link rel="match" href="../ref.html"><p>y');
    put('css/css-page/regular-reftest.html', '<link rel="match" href="ref.html"><p>not print');
    put('css/css-page/driver-print.html', '<link rel="match" href="ref.html"><script src="/resources/testdriver.js"></script>');
    put('css/css-page/th-print.html', '<link rel="match" href="ref.html"><script src="/resources/testharness.js"></script>');

    const stat = discoverPrintReftests(wpt, ['.']);
    expect(stat.tests.map((t) => t.url).sort()).toEqual([
      'css/css-page/page-size-001-print.html',
      'css/css-page/print/page-break-001.html',
    ]);
    const p1 = stat.tests.find((t) => t.url.endsWith('page-size-001-print.html'));
    expect(p1.dir).toBe('css/css-page');
    expect(p1.pageRanges).toBe('1-2');
    expect(p1.fuzzy).toEqual({ '': [[0, 1], [0, 10]] });
    const p2 = stat.tests.find((t) => t.url.endsWith('page-break-001.html'));
    expect(p2.long).toBe(true);
    expect(stat.excluded).toEqual({ 'needs testdriver': 1 });

    const withTd = discoverPrintReftests(wpt, ['.'], { wptserve: true, testdriver: true });
    expect(withTd.tests.map((t) => t.url).sort()).toEqual([
      'css/css-page/driver-print.html',
      'css/css-page/page-size-001-print.html',
      'css/css-page/print/page-break-001.html',
    ]);
  } finally {
    fs.rmSync(wpt, { recursive: true, force: true });
  }
});

test('printVerdict checks page count and per-page pixels with fuzzy tolerance', () => {
  const page = (r, g, b) => ({ width: 2, height: 1, data: Buffer.from([r, g, b, 255, r, g, b, 255]) });
  const t = { refs: [{ url: 'ref.html', rel: '==' }] };
  expect(printVerdict(t, [page(0, 0, 0), page(255, 255, 255)], [[page(0, 0, 0), page(255, 255, 255)]]).pass).toBe(true);
  expect(printVerdict(t, [page(0, 0, 0)], [[page(0, 0, 0), page(0, 0, 0)]]).pass).toBe(false);
  expect(printVerdict(t, [page(0, 0, 0), page(10, 0, 0)], [[page(0, 0, 0), page(0, 0, 0)]]).pass).toBe(false);
  const fuzzyTest = { refs: [{ url: 'ref.html', rel: '==' }], fuzzy: { '': [[0, 10], [0, 2]] } };
  expect(printVerdict(fuzzyTest, [page(0, 0, 0), page(10, 0, 0)], [[page(0, 0, 0), page(0, 0, 0)]]).pass).toBe(true);
});
