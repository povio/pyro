# Recipes

Runnable, end-to-end how-tos for Pyro. Pick the recipe closest to your task.

::: tip Before the first `@povio/pyro` release
These recipes use `@povio/pyro`, `pyro run`, and `Pyro`. Until published, install as shown in [Before the first `@povio/pyro` release](/guide/installation#binary-resolution-order).
:::

## Coming from Playwright

Run an existing Playwright suite on Pyro without rewriting tests.

| Recipe | Covers |
| --- | --- |
| [Sign in once with a setup project's storageState](/recipes/playwright-setup-project-auth) | `setup`/`teardown` projects, `storageState`, `globalSetup`, and flag behavior. |
| [Run a large suite in CI with --shard](/recipes/playwright-ci-without-sharding) | Worker sizing, `--shard`, tag splitting (`--grep`), and GitHub Actions. |
| [Run the same suite on Chromium and Pyro](/recipes/playwright-side-by-side) | Browser switch fixture, separate screenshot baselines, diffing logs, and timing. |
| [Triage the first red run](/recipes/playwright-triage-first-failures) | Pre-flight checks, error grouping, and the top migration failures with fixes. |

## Fastest E2E tests

Write a new suite in the native `page.run([...])` style.

| Recipe | Covers |
| --- | --- |
| [Project layout for a new E2E suite](/recipes/e2e-project-layout) | Folder structure, `setup.ts`, one profile per role, seed helpers, specs, and JUnit. |
| [Signing in once](/recipes/e2e-login-once) | Role login once in fork mode, feature snapshots via `base`, and test isolation. |
| [API seeding and cleanup](/recipes/e2e-api-seeding-and-cleanup) | Unique test data, `defer` cleanup, leak checks, and `check.request` assertions. |
| [Mocking backend states](/recipes/e2e-mock-backend-states) | Deterministic error, empty, loading, and slow states using `mock`, `hold`, and `release`. |
| [Visual regression in CI](/recipes/e2e-visual-regression-ci) | OS-specific baselines, `-u` updates, and uploading diffs in GitHub Actions. |

## Scraping and automation

Run jobs with signed-in identities, SPA waits, PDFs, and encrypted profiles.

| Recipe | Covers |
| --- | --- |
| [A pool of signed-in identities](/recipes/scraping-identity-pool) | Per-identity proxy/UA, LRU/round-robin scheduling, concurrency caps, and re-sign-in. |
| [Fork-mode signed-in jobs](/recipes/scraping-fork-signed-in-jobs) | One booted profile per identity on `pyro serve --fork` for millisecond jobs. |
| [Data from single-page apps](/recipes/scraping-spa-data) | Post-`load` `fetch` traps, five waiting/API patterns, pagination, and infinite scroll. |
| [A batch of URLs to PDF](/recipes/scraping-pdf-batch) | Bounded concurrency, A4 + print media, embedded fonts, and `pdftotext` verification. |
| [Moving profiles between machines securely](/recipes/scraping-move-profiles-securely) | AES-256-GCM sealing at rest, in-memory loading, key rotation, and revocation. |
