# One server, many workers

A fork-mode server stores profiles by name across clients, allowing a launcher to boot profiles once and multiple `bun test --parallel` workers to connect and share them. Prefer [`pyro e2e`](/e2e/runner) for new suites; use this pattern only when you must keep `bun test` or multiple OS processes.

## Launcher & worker pattern

```ts
// shared/run.ts (launcher)
const pyro = await Pyro.launch({ args: ['--fork', '--cdp-max-connections', '64'] });
try {
  await pyro.profile('app', { url: `${APP}/`, localStorage: { token: 't' } });
  await pyro.warm('app');
  const tests = Bun.spawn(['bun', 'test', '--parallel', 'shared/'], {
    stdio: ['inherit', 'inherit', 'inherit'],
    env: { ...process.env, PYRO_WS: pyro.wsEndpoint, APP_URL: APP },
  });
  process.exitCode = await tests.exited;
} finally {
  pyro.close();
}
```

```ts
// shared/a.test.ts (worker)
let pyro: Pyro;
beforeAll(async () => {
  pyro = await Pyro.connect(process.env.PYRO_WS!);
  await pyro.profile(`draft-${process.pid}-a`, { base: 'app', url: `${process.env.APP_URL}/`, setup: [label('New todo').fill('a')] });
});
afterAll(() => pyro?.close());

test.concurrent('uses shared and derived profiles', async () => {
  await using page = await pyro.page({ as: `draft-${process.pid}-a` });
  await page.run([check(label('New todo')).value('a')]);
});
```

`pyro.wsEndpoint` exposes the WebSocket URL (`PYRO_WS` is also read by `@povio/pyro/wright`).

## Profile sharing rules

When `Pyro.capabilities` reports `{ fork: true, sharedProfiles: true }`:

| Call | Behavior on a shared server |
| --- | --- |
| `pyro.profile(name, def)` | Boots if unused, adopts if identical, or rejects on mismatch |
| `pyro.adopt(name)` | Holds an existing server profile without redeclaring it |
| `pyro.page({ as: name })` / `base: name` | Uses or auto-adopts `name` from the server |
| `pyro.releaseProfile(name)` | Drops this client's hold |

- **Definition matching:** Compares `url`, `localStorage`/`initScripts`, `viewport`, `setup`, `base`, `userAgent`, `proxyServer`, and `proxyBypassList` (`pool` is ignored). Mismatches reject with `Pyro.registerPreparedPage: profile <name> is registered with a different definition (release it first)`.
- **`adopt()` errors:** Throws `no profile <name> on this server` if missing, or the profile's `ProfileSetupError` if its setup failed.

Give per-worker derived profiles unique names (e.g. including `process.pid`). A failed setup stays registered until released and returns `ProfileSetupError` to callers; redeclaring the same definition retries setup.

## Lifetimes & connection limits

- **Holds:** Every registration or adoption holds the profile until `releaseProfile(name)` or WebSocket disconnect. The server retires a profile (stopping its template and spares; open pages finish normally) once it has **0 holders and 0 derived profiles**. Inspect with `await pyro.cdp.send('Pyro.preparedProfiles')`.
- **Server lifetime:** `Pyro.launch()` passes `--parent-pid` (`PYRO_PARENT_PID`, watched via kqueue/pidfd) so the server exits if the launcher dies; `pyro.close()` terminates the process group immediately. Standalone `pyro serve --fork` accepts `--parent-pid <PID>`.
- **Connections:** Raise `--cdp-max-connections` (default `16`) to at least `workers × concurrent_tests + workers`.
- **Without `--fork`:** Shared profiles are unavailable; each client owns isolated local pools, and `pyro.adopt()` throws `adopting a profile needs pyro serve --fork`.
