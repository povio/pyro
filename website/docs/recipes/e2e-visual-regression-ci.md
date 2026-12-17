# Visual regression in CI

Compare page and element screenshots in-browser with `matchScreenshot`, store per-OS baselines, update selectively with `-u`, and upload diffs from GitHub Actions.

Builds on `e2e/setup.ts` and `e2e/profiles.ts` from [Project layout](/recipes/e2e-project-layout).

## Setup and spec (`e2e/visual/projects.test.ts`)

Add `"e2e:visual": "pyro e2e e2e/visual --setup e2e/setup.ts --timeout 30000"` to `package.json`. Commit baseline `.png` + `.json` files in `e2e/visual/__screenshots__/<platform>/`, and add `*.actual.png` and `*.diff.png` to `.gitignore`.

Mock dynamic API data before `route`, assert content visibility before `matchScreenshot`, and separate baselines by `process.platform` (`darwin`, `linux`) when using system fonts:

```ts
// e2e/visual/projects.test.ts
import { join } from 'node:path';
import { test } from '@povio/pyro/e2e';
import { check, css, matchScreenshot, mock, role, route, text } from '@povio/pyro';
import { pageAs } from '../profiles';

const dir = join(import.meta.dir, '__screenshots__', process.platform);
const projects = [{ id: 1, name: 'Handbook', owner: 'ada@example.com' }, { id: 2, name: 'Roadmap', owner: 'max@example.com' }];

test('projects list', async () => {
  await using page = await pageAs('member', '/');
  await page.run([
    mock('/api/projects', { method: 'GET', json: projects }),
    route('/projects'),
    check(text('Roadmap')).visible(),
    matchScreenshot('projects-list', { dir }),
    css('form').matchScreenshot('create-form', { dir }), // element-scoped screenshot
  ]);
});

test('projects error banner', async () => {
  await using page = await pageAs('member', '/');
  await page.run([mock('/api/projects', { method: 'GET', status: 503 }), route('/projects'), check(role('alert')).visible(), matchScreenshot('projects-error', { dir })]);
});
```

## Recording and updating baselines

| Command | Effect |
| --- | --- |
| `bun run e2e:visual` | Compares against baselines; writes missing baseline on first fail, or `.actual.png` and `.diff.png` on mismatch. |
| `bun run e2e:visual -u` | Writes all reached baselines (`.png` + `.json` metadata) and removes `.actual.png` / `.diff.png` on pass. |
| `bun run e2e:visual -u -t 'projects list'` | Re-records baselines only for matching test names. Use `bun run`, not `bunx`, when `-t` has spaces (Bun 1.4.3 `bunx` splits quoted args). |

## GitHub Actions: compare and record Linux baselines

```yaml
# .github/workflows/e2e.yml
name: E2E
on:
  pull_request:
  push: { branches: [main] }
jobs:
  e2e:
    strategy: { fail-fast: false, matrix: { os: [ubuntu-24.04, macos-15] } }
    runs-on: ${{ matrix.os }}
    timeout-minutes: 30
    steps:
      - uses: actions/checkout@v6
      - uses: oven-sh/setup-bun@v2
      - run: bun install --frozen-lockfile
      # - run: bun run build
      - run: bun run e2e:ci
      - uses: actions/upload-artifact@v4
        if: always()
        with: { name: "junit-${{ matrix.os }}", path: junit.xml }
      - uses: actions/upload-artifact@v4
        if: failure()
        with: { name: "screenshot-diffs-${{ matrix.os }}", path: "e2e/**/*.actual.png\ne2e/**/*.diff.png", if-no-files-found: ignore }
```

Record Linux baselines on the exact CI runner image (`ubuntu-24.04`) with a manual workflow, then download and commit them:

```yaml
# .github/workflows/visual-baselines.yml
name: Record Linux visual baselines
on: { workflow_dispatch: }
jobs:
  record:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@v6
      - uses: oven-sh/setup-bun@v2
      - run: bun install --frozen-lockfile
      - run: bun run e2e:visual -u
      - uses: actions/upload-artifact@v4
        with: { name: linux-baselines, path: e2e/visual/__screenshots__/linux }
```

```sh
gh workflow run visual-baselines.yml --ref <branch>
gh run download <run-id> --name linux-baselines --dir e2e/visual/__screenshots__/linux && git add e2e/visual/__screenshots__/linux
```

Next: [Visual tests](/e2e/screenshots) · [CI recipes](/e2e/ci)
