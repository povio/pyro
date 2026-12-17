// bun test bench/wpt/wdspec.test.mjs
import { expect, test } from 'bun:test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { discoverWdspec, isWdspecPath, parseJunitXml } from './wdspec.mjs';

test('isWdspecPath matches WPT name_is_webdriver rules', () => {
  expect(isWdspecPath('webdriver/tests/classic/new_session/create.py')).toBe(true);
  expect(isWdspecPath('webdriver/tests/bidi/session/status/status.py')).toBe(true);
  expect(isWdspecPath('infrastructure/webdriver/tests/example.py')).toBe(true);
  expect(isWdspecPath('webdriver/conftest.py')).toBe(false);
  expect(isWdspecPath('webdriver/tests/__init__.py')).toBe(false);
  expect(isWdspecPath('webdriver/tests/support/fixtures.py')).toBe(false);
  expect(isWdspecPath('webdriver/top.py')).toBe(false);
  expect(isWdspecPath('core-aam/aamtests/role.py')).toBe(false);
});

test('discoverWdspec discovers webdriver and infrastructure/webdriver python tests', () => {
  const wpt = fs.mkdtempSync(path.join(os.tmpdir(), 'wdspec-disc-'));
  const put = (rel, src = 'def test_ok(): pass\n') => {
    fs.mkdirSync(path.dirname(path.join(wpt, rel)), { recursive: true });
    fs.writeFileSync(path.join(wpt, rel), src);
  };
  try {
    put('webdriver/tests/classic/get_title.py');
    put('webdriver/tests/bidi/log.py', '# META: timeout=long\ndef test_log(): pass\n');
    put('webdriver/tests/support/helpers.py');
    put('webdriver/tests/conftest.py');
    put('infrastructure/webdriver/tests/smoke.py');
    put('infrastructure/other/not_wdspec.py');

    const { tests } = discoverWdspec(wpt, ['webdriver', 'infrastructure']);
    expect(tests).toEqual([
      { dir: 'infrastructure', url: 'infrastructure/webdriver/tests/smoke.py', long: false },
      { dir: 'webdriver', url: 'webdriver/tests/bidi/log.py', long: true },
      { dir: 'webdriver', url: 'webdriver/tests/classic/get_title.py', long: false },
    ]);
  } finally {
    fs.rmSync(wpt, { recursive: true, force: true });
  }
});

test('parseJunitXml parses pass, failure, error, and skipped testcases', () => {
  const xml = `<?xml version="1.0" encoding="utf-8"?>
<testsuites><testsuite name="pytest" tests="4">
  <testcase classname="a" name="test_pass" time="0.1"/>
  <testcase classname="a" name="test_fail" time="0.2"><failure message="assert 1 == 2">trace</failure></testcase>
  <testcase classname="a" name="test_err" time="0.1"><error message="boom"/></testcase>
  <testcase classname="a" name="test_skip" time="0.0"><skipped message="NOT_APPLICABLE &quot;x&quot;"/></testcase>
</testsuite></testsuites>`;
  expect(parseJunitXml(xml)).toEqual([
    { name: 'test_pass', status: 'Pass', msg: '' },
    { name: 'test_fail', status: 'Fail', msg: 'assert 1 == 2' },
    { name: 'test_err', status: 'Fail', msg: 'boom' },
    { name: 'test_skip', status: 'Not Run', msg: 'NOT_APPLICABLE "x"' },
  ]);
});
