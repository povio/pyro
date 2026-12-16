// Syncs the latest CI benchmark results (from the `bench-results` branch) into
// docs/.vitepress/theme/bench-live.json before VitePress builds.
// BENCH_RESULTS_DIR points at a checkout of that branch; without it, `origin bench-results` is fetched.
// With no results branch yet, any stale bench-live.json is removed and the static fallback data is used.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { writeSite } from '../../bench/scripts/bench-export.mjs';

const site = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
let data = process.env.BENCH_RESULTS_DIR || null;
let tmp = null;
if (!data) {
  try {
    const git = (...a) => execFileSync('git', a, { cwd: path.dirname(site), stdio: ['ignore', 'pipe', 'pipe'], maxBuffer: 1 << 30 });
    git('fetch', '--quiet', '--depth=1', 'origin', 'bench-results');
    tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'bench-results-'));
    execFileSync('tar', ['-x', '-C', tmp], { input: git('archive', 'FETCH_HEAD') });
    data = tmp;
  } catch (e) {
    console.warn(`bench-data: no bench-results branch (${String(e.message).split('\n')[0]}); using static fallback data`);
  }
}
const updated = writeSite(data, path.join(site, 'docs'));
console.log(updated ? 'bench-data: synced live CI benchmark results' : 'bench-data: using static fallback data');
if (tmp) fs.rmSync(tmp, { recursive: true, force: true });
