# Choosing an API

Pyro exposes four APIs over the same browser engine — choose based on whether you are migrating Playwright tests, optimizing new E2E speed, running large suites, or driving raw CDP.

```sh
bunx pyro run                       # Playwright drop-in
bunx pyro e2e e2e --concurrency 16  # Native suite runner (fork mode)
```

## At a glance

| | Playwright module | Native SDK | `pyro e2e` | Raw CDP / Puppeteer |
| --- | --- | --- | --- | --- |
| **Import** | `@povio/pyro/wright` | `@povio/pyro` | `@povio/pyro/e2e` + SDK | Any CDP client |
| **Runner** | `pyro run` (`bun test` workers) | `bun test`, or standalone | `pyro e2e` (single process) | Custom |
| **Authoring** | Playwright (`await` per call) | `page.run([...steps])` | `page.run([...steps])` | One CDP call per op |
| **Commands / test** | One `Pyro.run` per awaited call | Usually one | Usually one | Dozens to hundreds |
| **Waiting** | In-browser settling per call | In-browser retry + settling | Same as SDK | Manual |
| **Pre-boot / Fork** | `use.pyro.boot` (no fork mode) | `pyro.profile()` + auto fork on `serve --fork` | Profiles + fork mode always on (when supported) | `Pyro.*` / `?profile=<id>` |
| **TOS benchmark** | **14.7 ms** vs 41–44 ms stock PW | **~3 ms** vs ~34 ms stock PW | Same as SDK + fork/test | Client-dependent |

*Benchmarks from `bench/results/pyro-tos-e501cef` and package README ([Performance](/guide/performance)).*

## APIs and when to pick each

### Playwright module (`@povio/pyro/wright`)

Use for existing Playwright suites or teams that want zero rewrite. Reimplements Playwright (`chromium.launch`, `connectOverCDP`, locators, routes, fixtures, projects, `--shard`, `expect`, failure video/screenshots; no HTML report or trace viewer). See [Coming from Playwright](/playwright/overview) and [API coverage](/playwright/api-coverage).

```ts
import { test, expect } from '@povio/pyro/wright';

test('saves', async ({ page }) => {
  await page.goto('/settings');
  await page.getByLabel('Name').fill('Ada');
  await page.getByRole('button', { name: 'Save' }).click();
  await expect(page.getByText('Saved')).toBeVisible();
});
```

### Native SDK (`@povio/pyro`)

Use for maximum speed and signed-in scraping. Steps serialize as one `Pyro.run` payload and return values, step results, and network requests; split into multiple `run` calls if you need host JS logic mid-flow. See [Why a native driver](/e2e/overview) and [SDK reference](/reference/sdk).

```ts
import { Pyro, button, check, label, text } from '@povio/pyro';

const pyro = await Pyro.launch();
await pyro.profile('user', { url: 'http://localhost:3000/', localStorage: { token } });
await using page = await pyro.page({ as: 'user', route: '/settings' });
await page.run([
  label('Name').fill('Ada'),
  button('Save').click(),
  check(text('Saved')).visible(),
  check.request('PUT', '/api/settings').status(200),
]);
```

### `pyro e2e` suite runner (`@povio/pyro/e2e`)

Use for large native suites. Unlike `bun test` (separate browsers per worker), `pyro e2e` shares one fork-mode browser across all files so every profile boots once and each test forks, with duration-based `--shard` / `--timings` and `--junit`. See [Suite runner](/e2e/runner).

```sh
pyro e2e e2e --setup e2e/setup.ts --concurrency 16 --junit junit.xml
```

### Raw CDP and Puppeteer

Use for existing CDP tools or low-level CDP commands (`chromium.connectOverCDP` and basic `puppeteer-core` 25 flows work against `pyro serve --port 9222`, though Puppeteer is untested in CI and unimplemented CDP commands return explicit errors). Slowest due to per-command socket hops. See [Puppeteer and raw CDP](/scraping/cdp), [CDP coverage](/reference/cdp), and [Pyro CDP domain](/reference/cdp-domain).

### AI agents

| Interface | Use case | Docs |
| --- | --- | --- |
| `pyro open` / `snapshot -i` / `click @e2` | Shell-first `agent-browser`-compatible CLI (`SKILL.md`, `pyro-agent-browser`) | [AI agents](/scraping/agents) |
| `pyro mcp` | Model Context Protocol server | [MCP server](/agents/mcp) |
| `@povio/pyro/agent` | TypeScript tool-calling functions | [Tool-calling SDK](/agents/sdk) |

## Mixing APIs

All layers share one browser: keep Playwright tests on `@povio/pyro/wright` while rewriting slow specs to `page.run`, drop to raw CDP with `page.send(method, params)` or `context.newCDPSession(page)`, or share one `serve --fork` server across workers with `Pyro.connect()` ([One server, many workers](/e2e/shared-server)).

**Rule of thumb:** existing Playwright → `@povio/pyro/wright`; new or slow tests → Native SDK; hundreds+ native tests → `pyro e2e`; existing CDP tools → raw CDP.
