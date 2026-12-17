# Concurrency at scale

Parallelism in Pyro scales by CDP connections: each connection owns one OS thread and one JavaScriptCore engine.

```ts
const pyro = await Pyro.connect('ws://127.0.0.1:9222/', { connections: 4 });
```

## The model

| Level | Scope | Limit |
| --- | --- | --- |
| Server | One `pyro serve` process | Run multiple on distinct ports |
| Connection | One WebSocket client (`connectOverCDP`, `launch`, `Pyro.connect`, `puppeteer.connect`) = 1 thread + 1 JSC engine | `--cdp-max-connections` (default `16`); excess wait in kernel backlog (including `/json/version`) |
| Context | Isolated cookies, storage, cache, network client | `256` per connection |
| Page | Tab inside a context (interleaved on its connection's thread) | `256` per connection |

Closing a connection disposes all its contexts and pages. With `--fork`, every `pyro.page({ as })` opens its own forked-process connection, so `--cdp-max-connections` caps concurrent open pages ([Profiles booted once](/scraping/fork-profiles)).

## Memory

Memory scales with simultaneously open pages:

- Closing a context or page immediately frees memory and returns it to the OS (`PYRO_RELEASE_ON_CLOSE=0` disables OS release for benchmarking). Always close contexts when jobs finish.
- Fork mode shares template memory copy-on-write and exits on close—nothing accumulates across jobs.
- `--prepare` pools keep pre-booted copies in memory; use `--prepare-refill after-close` to cap pool growth.

## How many jobs per server

Size servers from CPU and measured page cost:

- **CPU**: start at ~1 connection per core for heavy SPAs, or more for network-bound pages.
- **Memory**: `(concurrent_pages × page_cost) + (connections × ~6 MB)` below `MemoryMax` / `--memory`. (Measured baseline on macOS: `8 MB` idle server, `~6 MB`/connection, `~2 MB`/page for a tiny app; a 2 MB SPA plateaued at `275 MB` across a 20-page loop.)

Measure your target URL with `ps -o rss= -p <pid>` (or `footprint <pid>` on macOS) as you open contexts across connections.

## Worker pool and native SDK

Give each worker its own connection, run one job per context, and enforce a per-identity `busy` lock plus a per-host rate limiter:

```ts
// Bounded worker pool over N connections (pyro serve --port 9222 --cdp-max-connections 32)
async function worker() {
  const browser = await chromium.connectOverCDP('http://127.0.0.1:9222');
  try {
    while (queue.length || busy.size) {
      const job = takeFreeIdentityJob();
      if (!job) { await sleep(20); continue; }
      busy.add(job.profile);
      const context = await browser.newContext({ storageState: `profiles/${job.profile}.json` });
      try {
        const page = await context.newPage();
        page.setDefaultTimeout(10_000);
        await page.goto(job.url, { timeout: 20_000 });
        if (page.url().includes('/login')) throw new Error('signed out');
        results.push(await page.locator('.product .name').allTextContents());
      } catch (e) {
        retryWithBackoff(job, e);
      } finally {
        await context.close();
        busy.delete(job.profile);
      }
    }
  } finally {
    await browser.close();
  }
}
await Promise.all(Array.from({ length: WORKERS }, worker));
```

In the native SDK, `Pyro.connect(ws, { connections: 4 })` routes each `pyro.page()` to the least-loaded connection—place a semaphore in front of `Promise.all` for large URL lists so you do not open thousands of pages at once.

## Timeouts and retries

| Level | Configuration |
| --- | --- |
| Playwright call | `{ timeout }` on `goto`, `click`, `waitFor`, etc. |
| Playwright page | `page.setDefaultTimeout(ms)`, `page.setDefaultNavigationTimeout(ms)` |
| Native SDK | `page.run(steps, { timeout })` (default `5000` ms/step) or per-step `timeout` |
| Job deadline | Race the job against a timer; close context (or connection if wedged) |

::: warning Infinite JS loops block the connection
Timeouts stop waiting without interrupting synchronous JS (`for (;;) {}`), leaving that connection's thread at 100% CPU until you close the connection (`browser.close()`, `pyro.close()`, or fork page). Keep jobs per connection low so closing a stuck connection is cheap.
:::

- Retry `net::ERR_*`, timeouts, and `5xx` with exponential backoff in a **fresh context**.
- Never retry `4xx` except `429` (honor `Retry-After` and throttle the whole host).

## Measuring

Track job wall time (`performance.now()`), browser time (`r.ms` in native SDK), server RSS/footprint, CPU saturation per core, and `pyro.stats` (`prepared`, `preparedBooting`, `fresh`). See [Performance](/guide/performance) and [Running as a service](/scraping/service).
