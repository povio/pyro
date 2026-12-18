// bun test bench/wpt/test262.test.mjs
import { expect, test } from 'bun:test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { checkTest262Outcome, discoverTest262, parseFrontmatter, runTest262Suite } from './test262.mjs';

test('parseFrontmatter extracts flags, includes, and negative metadata', () => {
  const fm = parseFrontmatter(`// copyright\n/*---\ndescripton: demo\nflags: [onlyStrict, async]\nincludes: [propertyHelper.js]\nnegative:\n  phase: runtime\n  type: TypeError\n---*/\nassert(true);\n`);
  expect(fm).toEqual({
    flags: ['onlyStrict', 'async'],
    includes: ['propertyHelper.js'],
    negative: { phase: 'runtime', type: 'TypeError' },
    features: [],
  });
  expect(parseFrontmatter('var x = 1;')).toBeNull();
});

test('discoverTest262 emits WPT manifest URLs and skips fixtures and missing frontmatter', () => {
  const wpt = fs.mkdtempSync(path.join(os.tmpdir(), 'test262-disc-'));
  const put = (rel, src) => {
    fs.mkdirSync(path.dirname(path.join(wpt, rel)), { recursive: true });
    fs.writeFileSync(path.join(wpt, rel), src);
  };
  try {
    put('third_party/test262/test/language/a.js', '/*---\ndescription: ok\n---*/\n');
    put('third_party/test262/test/language/b.js', '/*---\nflags: [onlyStrict]\n---*/\n');
    put('third_party/test262/test/language/c.js', '/*---\nflags: [module]\n---*/\n');
    put('third_party/test262/test/language/d_FIXTURE.js', '/*---\ndescription: fixture\n---*/\n');
    put('third_party/test262/test/language/no_fm.js', 'var x = 1;\n');
    put('third_party/test262/harness/sta.js', '/*---\ndescription: harness\n---*/\n');
    put('infrastructure/test262/smoke.js', '/*---\nflags: [async]\n---*/\n');

    const { tests } = discoverTest262(wpt, ['third_party/test262/test', 'infrastructure/test262']);
    expect(tests.map((t) => [t.url, t.strict, t.module, t.async])).toEqual([
      ['infrastructure/test262/smoke.test262.html', false, false, true],
      ['third_party/test262/test/language/a.test262.html', false, false, false],
      ['third_party/test262/test/language/b.test262.strict.html', true, false, false],
      ['third_party/test262/test/language/c.test262-module.html', false, true, false],
    ]);
  } finally {
    fs.rmSync(wpt, { recursive: true, force: true });
  }
});

test('checkTest262Outcome validates positive and negative outcomes', () => {
  expect(checkTest262Outcome(null, null).pass).toBe(true);
  expect(checkTest262Outcome(null, { name: 'TypeError', message: 'bad' }).pass).toBe(false);
  expect(checkTest262Outcome({ phase: 'parse', type: 'SyntaxError' }, { name: 'SyntaxError', message: 'bad' }).pass).toBe(true);
  expect(checkTest262Outcome({ phase: 'runtime', type: 'TypeError' }, { name: 'RangeError', message: 'bad' }).pass).toBe(false);
  expect(checkTest262Outcome({ phase: 'runtime', type: 'TypeError' }, null).pass).toBe(false);
});

const pyroBin = path.resolve('target/wptiter/pyro');
const maybeTest = fs.existsSync(pyroBin) ? test : test.skip;

maybeTest('runTest262Suite executes classic, strict, negative, async, and module fixtures against pyro', async () => {
  const wpt = fs.mkdtempSync(path.join(os.tmpdir(), 'test262-run-'));
  const put = (rel, src) => {
    fs.mkdirSync(path.dirname(path.join(wpt, rel)), { recursive: true });
    fs.writeFileSync(path.join(wpt, rel), src);
  };
  try {
    put('third_party/test262/harness/sta.js', 'function Test262Error(m){this.message=m;}');
    put('third_party/test262/harness/assert.js', 'function assert(v,m){if(!v)throw new Test262Error(m||"assert");}');
    put('third_party/test262/test/pass.js', '/*---\ndescription: pass\n---*/\nassert(1 + 1 === 2);');
    put('third_party/test262/test/fail.js', '/*---\ndescription: fail\n---*/\nassert(false, "nope");');
    put('third_party/test262/test/neg.js', '/*---\nflags: [onlyStrict]\nnegative:\n  phase: runtime\n  type: TypeError\n---*/\nnull.x;');
    put('third_party/test262/test/async.js', '/*---\nflags: [async]\n---*/\nsetTimeout(() => $DONE(), 10);');
    put('third_party/test262/test/dep_FIXTURE.js', 'export const v = 42;');
    put('third_party/test262/test/mod.js', '/*---\nflags: [module]\n---*/\nimport { v } from "./dep_FIXTURE.js";\nif (v !== 42) throw new Error("bad");');

    const { tests } = discoverTest262(wpt, ['third_party/test262/test']);
    const { results } = await runTest262Suite({ wpt, bin: pyroBin, tests, jobs: 2, timeout: 5000 });
    const byUrl = Object.fromEntries(results.map((r) => [r.url, r.subtests[0]?.status]));
    expect(byUrl).toEqual({
      'third_party/test262/test/async.test262.html': 'Pass',
      'third_party/test262/test/fail.test262.html': 'Fail',
      'third_party/test262/test/mod.test262-module.html': 'Pass',
      'third_party/test262/test/neg.test262.strict.html': 'Pass',
      'third_party/test262/test/pass.test262.html': 'Pass',
    });
  } finally {
    fs.rmSync(wpt, { recursive: true, force: true });
  }
});
