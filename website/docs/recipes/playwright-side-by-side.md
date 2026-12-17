# Run the same suite on Chromium and Pyro

Keep one test suite runnable on both stock Playwright (Chromium) and `pyro run` behind `E2E_BROWSER`, diff results, and compare wall-clock runtime.

Install both while migrating: `bun add --dev @povio/pyro @playwright/test && npx playwright install chromium`.

## Switch fixture and shared config

Point all tests and `globalSetup` at `e2e/fixtures.ts`. Type-only imports from `@povio/pyro/wright` are erased at runtime so each runner loads only its own package:

```ts
// e2e/fixtures.ts
import type * as Pyro from '@povio/pyro/wright';

const impl: typeof Pyro =
  process.env.E2E_BROWSER === 'chromium' ? ((await import('@playwright/test')) as any) : await import('@povio/pyro/wright');

export const { chromium, expect } = impl;
export const test = impl.test.extend<{ todoPage: Pyro.Page }>({
  todoPage: async ({ page }, use) => { await page.goto('/todos'); await use(page); },
});
export type { Page } from '@povio/pyro/wright';
```

Keep each browser's `storageState` and screenshot baselines separate. `pyro run` reads `pyro.config.ts` before `playwright.config.ts`; Playwright reads only `playwright.config.ts`:

```ts
// config.base.ts (no runner imports)
const port = Number(process.env.PORT ?? 4517);
export const baseURL = `http://localhost:${port}`;
export const authFile = `e2e/.auth/user-${process.env.E2E_BROWSER ?? 'pyro'}.json`;

export default {
  testDir: './e2e',
  globalSetup: './e2e/global-setup.ts', // imports { chromium } from './fixtures'
  use: { baseURL, storageState: authFile },
  webServer: { command: 'bun app/server.ts', url: `${baseURL}/login`, env: { PORT: String(port) } },
};
```

```ts
// playwright.config.ts
import { defineConfig } from '@playwright/test';
import base from './config.base';
export default defineConfig(base);
```

```ts
// pyro.config.ts
import { defineConfig } from '@povio/pyro/wright';
import base from './config.base';
export default defineConfig(base, { snapshotPathTemplate: '{testDir}/{testFilePath}-snapshots/{arg}-pyro-{platform}{ext}' });
```

Add `e2e/.auth/`, `test-results/`, and `playwright-report/` to `.gitignore`. Record initial baselines separately with `bunx pyro run visual -u` and `E2E_BROWSER=chromium npx playwright test visual -u`.

## Run and compare results

```sh
E2E_BROWSER=chromium npx playwright test --reporter=list > chromium.txt 2>&1
bunx pyro run --reporter list > pyro.txt 2>&1
bun compare.ts chromium.txt pyro.txt
```

To run both simultaneously on one machine, pass a different `PORT` (`PORT=4518 bunx pyro run`).

```ts
// compare.ts: bun compare.ts chromium.txt pyro.txt
import { readFileSync } from 'node:fs';
type Result = { status: 'passed' | 'failed' | 'skipped'; ms?: number };

function parse(file: string): Map<string, Result> {
  const out = new Map<string, Result>();
  const line = /^\s+([✓✘-])\s+\d+\s+(.+?)(?:\s+\((\d+(?:\.\d+)?)(ms|s|m)\))?(?:\s+\(.*\))?\s*$/;
  for (const raw of readFileSync(file, 'utf8').split('\n')) {
    const m = line.exec(raw.replace(/\x1b\[[0-9;]*m/g, ''));
    if (!m) continue;
    const key = m[2].replace(/^\[[^\]]+\] › /, '').replace(/:\d+:\d+ › /, ' › ').replace(/ \(retry #\d+\)/, '');
    const ms = m[3] === undefined ? undefined : Number(m[3]) * (m[4] === 's' ? 1000 : m[4] === 'm' ? 60_000 : 1);
    out.set(key, { status: m[1] === '✓' ? 'passed' : m[1] === '✘' ? 'failed' : 'skipped', ms });
  }
  return out;
}

const [a, b] = [parse(process.argv[2]), parse(process.argv[3])];
const keys = [...new Set([...a.keys(), ...b.keys()])].sort();
for (const k of keys) if (a.get(k)?.status !== b.get(k)?.status) console.log(`${k}: chromium=${a.get(k)?.status ?? 'missing'} pyro=${b.get(k)?.status ?? 'missing'}`);
const both = keys.filter((k) => a.get(k)?.status === 'passed' && b.get(k)?.status === 'passed');
const sum = (m: Map<string, Result>) => both.reduce((s, k) => s + (m.get(k)!.ms ?? 0), 0);
console.log(`Passing on both: ${both.length}/${keys.length} (chromium ${sum(a)} ms, pyro ${sum(b)} ms)`);
```

Tests passing on Chromium and failing on Pyro are migration differences—see [Triage the first failures](/recipes/playwright-triage-first-failures).

## Time both

Compare whole-run `real` wall-clock time (includes browser launch, workers, and `globalSetup`) using matching worker counts, excluding unmigrated tests, and alternating runs:

```sh
for i in 1 2; do
  E2E_BROWSER=chromium /usr/bin/time -p npx playwright test --reporter=dot --workers 4 --grep-invert Saving
  /usr/bin/time -p bunx pyro run --reporter dot -j 4 --grep-invert Saving
done
```

On an Apple M1 Max (10 cores, 6 tests), `real` times were: Chromium `2.80 s` / `3.08 s` vs Pyro `0.99 s` / `0.60 s`. When migration is complete, point `e2e/fixtures.ts` directly at `@povio/pyro/wright`, fold `config.base.ts` + `snapshotPathTemplate` into `playwright.config.ts`, delete `pyro.config.ts`, and uninstall `@playwright/test`.

Next: [Triage the first failures](/recipes/playwright-triage-first-failures) · [Booting pages ahead](/playwright/boot-pools) · [Performance](/guide/performance)
