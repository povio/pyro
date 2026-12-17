# Fork mode in tests

With `pyro serve --fork` (`PYRO_FORK=1`, or default in [`pyro e2e`](/e2e/runner)), each profile boots once in a template process and every `pyro.page()` gets a copy-on-write `fork()` that exits on `page.close()`.

```ts
const pyro = await Pyro.launch({ args: ['--fork'] });
await pyro.profile('signed-out', { url: `${APP}/` });
await pyro.profile('app', {
  base: 'signed-out',
  url: `${APP}/`,
  setup: [label('Email').fill('ada@example.com'), button('Sign in').click(), check(text('Signed in')).visible()],
});

test.concurrent('starts signed in', async () => {
  await using page = await pyro.page({ as: 'app' });
  const r = await page.run([evaluate('localStorage.getItem("token")', 'token')]);
  expect(r.values.token).toBe('tok-ada@example.com');
});
```

## Platform support & auto-detection

Supported on **macOS Apple silicon** and **Linux x64/arm64** (patched JavaScriptCore; `pyro version` shows `fork: true`). Not supported on **macOS Intel** (falls back to per-page booting).

On connect, the SDK checks `Pyro.capabilities`: when `{ fork: true }`, `pyro.profile()` registers once in the template, `pyro.page()` opens a dedicated forked WebSocket connection (ignoring `connections` and `pool`), and `page.close()` exits the child process.

## Setup steps

`setup` runs once in the template after the page loads and settles (newer than 0.0.39: polling apps settle after 2 s loaded with no in-flight request/navigation). Always end `setup` with a `check(...)` verifying the target state.

If a step fails, `pyro.profile()` rejects with `ProfileSetupError` (`.profile`, `.step`; `step` is `undefined` if `base` failed), no pages are handed out (`pyro.page` / `pyro.warm` throw the same error), and the server prints `pyro: template: profile N: setup step M (...): ...` to stderr. (Up to 0.0.33, failures only logged to stderr.)

### Base chains

`base: 'other'` forks from another profile's post-setup snapshot without re-navigating to `url` (still pass the same `url`, then `route` inside `setup` or `pyro.page()`). Waits up to 90 s if the base is still booting. Release per-file derived profiles via `pyro.releaseProfile(name)` or `defer()` so their templates exit.

## What tests still share

Fork mode isolates browser state (DOM, `localStorage`, cookies, mocks, timers), **not** your backend or database:

- Seed unique data per test via API and clean up afterwards ([API seeding and cleanup](/recipes/e2e-api-seeding-and-cleanup)).
- Never sign out on a shared profile's page (revokes the backend session for all forks); test sign-out on a page from the signed-out profile ([Signing in once](/recipes/e2e-login-once)).
- Use `route` or `url` in `pyro.page()` when a test needs newly seeded backend data not present in the snapshot.
- Use `test.serial` / `describe.serial` ([`pyro e2e`](/e2e/runner#serial-tests)) only when tests must share server state.

## Cost model & limits

| Phase | Cost / Notes |
| --- | --- |
| Boot & `setup` | Paid once per profile in the template |
| Fork & open | Template keeps `PYRO_FORK_SPARES` forks ready (default `2`); ~3.4 ms `fork()`, ~20 ms `pyro.page()` to ready (uses 32 MB template JIT pool on macOS) |
| Execution & close | Runs without DFG/FTL JIT (`JSC_useDFGJIT=true` overrides); process exits directly on close |
| Limits | CPU-bound (size `-j` to cores); capped by `--cdp-max-connections` (default `16`, `pyro e2e` sets ≥64). Templates keep running app timers/polling while alive |

## Vite dev server caveats

Forked pages sever the template's HMR WebSocket and miss dependency re-optimization reloads (`504 Outdated Optimize Dep`). In your `vite.e2e.config.ts`, set a dedicated `cacheDir: 'node_modules/.vite-e2e'` and strip Vite's lost-connection reload:

```ts
const noReloadOnLostConnection: Plugin = {
  name: 'e2e-no-reload-on-lost-connection',
  enforce: 'post',
  transform(code, id) {
    if (!id.includes('vite/dist/client/client.mjs')) return null;
    const patched = code.replace(/await waitForSuccessfulPing\(url\.href\);\s*location\.reload\(\);/, 'return;');
    if (patched === code) throw new Error('Vite HMR reload pattern changed');
    return patched;
  },
};
```

Serving a production build with [`--static`](/e2e/static) avoids both issues. For sharing one forking server across `bun test --parallel` workers, see [One server, many workers](/e2e/shared-server).
