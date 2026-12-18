// Accessibility API Mapping test discovery for run.mjs --kind aamtest.
// WPT aamtests are pytest files under **/aamtests/*.py using WebDriver fixtures + OS accessibility wrappers;
// execution reuses wdspec.mjs's runPytestSuite.
import fs from 'node:fs';
import path from 'node:path';
import { areaOf } from './lib.mjs';
import { walkPy } from './wdspec.mjs';

export const AAMTEST_DIRS = ['.'];
const NON_TEST_DIRS = new Set(['.git', 'resources', 'support', 'tools', 'conftest']);

/** WPT manifest `name_is_aamtest`: .py files under an `aamtests` directory (excluding __init__.py / conftest.py). */
export function isAamtestPath(rel) {
  const parts = rel.split('/');
  const base = parts[parts.length - 1];
  if (!base.endsWith('.py') || base === '__init__.py' || base === 'conftest.py') return false;
  const dirs = parts.slice(0, -1);
  if (dirs.some((p) => NON_TEST_DIRS.has(p))) return false;
  return dirs.includes('aamtests');
}

export function discoverAamtests(wpt, dirs) {
  const tests = [];
  const seen = new Set();
  for (const d of dirs) {
    for (const f of walkPy(path.join(wpt, d))) {
      const rel = path.relative(wpt, f).split(path.sep).join('/');
      if (seen.has(rel) || !isAamtestPath(rel)) continue;
      seen.add(rel);
      const head = fs.readFileSync(f, 'utf8').slice(0, 2048);
      const long = /^#\s*META:\s*timeout=long\b/m.test(head);
      tests.push({ dir: areaOf(rel), url: rel, long });
    }
  }
  tests.sort((a, b) => (a.url < b.url ? -1 : 1));
  return { tests, excluded: {} };
}
