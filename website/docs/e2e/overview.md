# Why a native driver

`page.run(steps)` executes an entire E2E test inside the browser as a single `Pyro.run` CDP command, eliminating per-step round trips, client polling, and per-test app boots.

```ts
test.concurrent('closes a position', async () => {
  const position = await api.createPosition();
  await using page = await pyro.page({ as: 'employee', route: `/positions/${position.id}` });
  await page.run([
    check(text(position.number)).visible(),
    button('Settings', { exact: true }).press('Enter'),
    dialog().hasText('will be closed').button('Close Position', { exact: true }).click(),
    check.request('POST', `/positions/${position.id}/close`).status(200),
    check(button('Reopen Position')).count(1),
  ]);
});
```

If you already have a Playwright suite, switch imports to `@povio/pyro/wright` to run it unchanged ([Coming from Playwright](/playwright/overview)); use the native driver for new suites or latency-critical tests.

## Classic vs. native driver

| Cost | Classic driver | Native driver |
| --- | --- | --- |
| Round trips | ≥1 per action and assertion | 1 per `page.run` |
| Waiting | Client polls over CDP | Browser retries on DOM mutation (5 s default timeout) |
| Post-action settle | Fixed waits, `waitForResponse`, retry loops | Next step waits until tasks, timers (≤50 ms), frames, and action requests settle (1 s cap) |
| App boot | Fresh context and boot per test | [Profiles](/e2e/profiles) pre-boot pages or [fork mode](/e2e/fork) forks booted snapshots |
| Locators & checks | Injected JavaScript | Rust against the live DOM |

Each step resolves its locator in [strict mode](/e2e/locators#strict-mode), verifies actionability, executes or retries on DOM mutation, then settles. See [Settling and auto-waiting](/guide/settling).

## Measured benchmarks

Measured on an Apple M1 Max (`bench/results/pyro-tos-e501cef` and PR #289; see [Performance](/guide/performance)):

| Flow / Suite | Configuration | Result |
| --- | --- | --- |
| TOS close flow (single test, median) | Playwright over CDP / `@povio/pyro/wright` | 34.2 ms / 14.7 ms |
| TOS close flow (single test, median) | Native `Pyro.run`, fresh page / pre-booted / 4 connections | 8.6 ms / 6.8 ms / 2.7 ms |
| TOS full suite (2,158 tests, 309 files) | `bun test --parallel=8 --max-concurrency=1` (8 browsers) | 380 s (2,158/2,158 pass) |
| TOS full suite (2,158 tests, 309 files) | `pyro e2e -j 12` / `-j 16` (1 browser) | 362 s (2,157 pass) / 313 s (2,154 pass) |

## When not to use it

- **Playwright HTML reports, traces, or video:** Native SDK only provides screenshots and [raw frames](/scraping/pdf#raw-frames); video (`recordVideo`, `use.video`) requires `@povio/pyro/wright`.
- **Transient in-flight UI states:** Actions settle before the next step runs; use a [held mock](/e2e/network#holding-a-request) to freeze loading states.
- **Chromium-specific rendering or behavior:** Pyro uses its own engine ([Behaviour differences](/playwright/differences), [Web platform support](/reference/web-platform)).

## Next

- [Your first test](/e2e/first-test) · [Locators](/e2e/locators) · [Steps and checks](/e2e/steps) · [Profiles and page pools](/e2e/profiles) · [Suite runner: pyro e2e](/e2e/runner)
- Recipes: [Project layout](/recipes/e2e-project-layout) · [Signing in once](/recipes/e2e-login-once) · [API seeding and cleanup](/recipes/e2e-api-seeding-and-cleanup) · [Mocking backend states](/recipes/e2e-mock-backend-states) · [Visual regression in CI](/recipes/e2e-visual-regression-ci)
