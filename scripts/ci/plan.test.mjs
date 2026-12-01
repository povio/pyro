import { test } from 'node:test';
import assert from 'node:assert/strict';
import { plan } from './plan.mjs';

test('client, docs, baselines, wpt.yml orchestration and ordinary Rust edits do not trigger release-toolchain builds', () => {
  for (const p of ['website/index.html', 'packages/pyro/src/index.ts', 'bench/wpt/baseline.json',
    'crates/pyro-dom/src/lib.rs', '.github/workflows/wpt.yml', 'scripts/ci/plan.mjs']) {
    assert.deepEqual(plan([p]), { 'linux-check': false, 'pgo-check': false });
  }
});
test('Linux and JSC integration changes retain both-architecture packaging and client coverage without PGO', () => {
  for (const p of ['scripts/linux/setup.sh', 'scripts/release/bundle-icu-linux.sh', 'crates/pyro-jsc-sys/build.rs',
    'crates/pyro-jsc-sys/webkit/patches/0001.patch', 'scripts/jsc/build.sh', '.github/workflows/jsc-linux.yml']) {
    assert.deepEqual(plan([p]), { 'linux-check': true, 'pgo-check': false });
  }
});
test('PGO-specific changes select optimized Linux builds as well as macOS PGO', () => {
  for (const p of ['scripts/pgo/train.sh', 'crates/pyro-cdp/src/pgo_training.rs',
    '.github/actions/pgo-build/action.yml', '.github/workflows/pgo.yml']) {
    assert.deepEqual(plan([p]), { 'linux-check': true, 'pgo-check': true });
  }
});
