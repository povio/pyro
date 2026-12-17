// bun test bench/wpt/aamtest.test.mjs
import { expect, test } from 'bun:test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { discoverAamtests, isAamtestPath } from './aamtest.mjs';

test('isAamtestPath matches WPT name_is_aamtest rules', () => {
  expect(isAamtestPath('core-aam/aamtests/attribute/aria_label.py')).toBe(true);
  expect(isAamtestPath('html-aam/aamtests/a.py')).toBe(true);
  expect(isAamtestPath('core-aam/aamtests/__init__.py')).toBe(false);
  expect(isAamtestPath('core-aam/aamtests/conftest.py')).toBe(false);
  expect(isAamtestPath('core-aam/aamtests/support/axapi_wrapper.py')).toBe(false);
  expect(isAamtestPath('core-aam/roles.html')).toBe(false);
});

test('discoverAamtests finds python tests under aamtests directories', () => {
  const wpt = fs.mkdtempSync(path.join(os.tmpdir(), 'aamtest-disc-'));
  const put = (rel, src = 'def test_ax(): pass\n') => {
    fs.mkdirSync(path.dirname(path.join(wpt, rel)), { recursive: true });
    fs.writeFileSync(path.join(wpt, rel), src);
  };
  try {
    put('core-aam/aamtests/role/button.py');
    put('mathml-aam/aamtests/math.py', '# META: timeout=long\n');
    put('core-aam/aamtests/conftest.py');
    put('core-aam/aamtests/support/fixtures.py');
    put('core-aam/roles.html', '<script src="/resources/testharness.js"></script>');

    const { tests } = discoverAamtests(wpt, ['.']);
    expect(tests).toEqual([
      { dir: 'core-aam', url: 'core-aam/aamtests/role/button.py', long: false },
      { dir: 'mathml-aam', url: 'mathml-aam/aamtests/math.py', long: true },
    ]);
  } finally {
    fs.rmSync(wpt, { recursive: true, force: true });
  }
});
