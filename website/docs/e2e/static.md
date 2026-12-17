# Serving a build: --static

`pyro serve --static ORIGIN=DIR` serves built frontend assets for `ORIGIN` directly from `DIR` in memory (no frontend server required), while letting API calls and non-matching methods hit the real backend or [mocks](/e2e/network#mocks).

```sh
bunx pyro serve --fork --static http://localhost:3000=./dist
```

```ts
const pyro = await Pyro.launch({ args: ['--fork', '--static', `http://localhost:3000=${process.cwd()}/dist`] });
```

## Request resolution & options

For `GET` and `HEAD` requests matching `ORIGIN`:
1. Serves `DIR/<path>` if present (or `DIR/<path>/index.html` for directories).
2. On navigation (document) requests with no matching file, serves `DIR/index.html` (`spa` fallback, default).
3. Everything else (missing non-navigation files like `/api/items`, `POST`/`PUT`/`DELETE`, other origins) goes to the network.

Files are cached in memory up to 512 MB per process (larger/newer files read from disk; `..` segments rejected; no HTTP caching). Interception ([mocks](/e2e/network#mocks) and Playwright routes) runs ahead of `--static`.

| Flag / Env var | Default | Description |
| --- | --- | --- |
| `--static ORIGIN=DIR` (`PYRO_STATIC`, `;`-separated) | — | Repeatable; maps multiple origins (e.g. micro-frontends or CDNs) to directories |
| `--static-fallback spa \| network` | `spa` | `network` forwards missing navigations to origin instead of `index.html` (no env var) |
| `--local-storage <file>` (`PYRO_LOCAL_STORAGE`) | — | Seeds `localStorage` from per-origin JSON; profile `localStorage` overwrites keys |

`--local-storage` expects `{ "http://localhost:3000": { "token": "x" } }` (non-strings are JSON-encoded; profile `localStorage` overwrites matching keys).

## Usage examples

### Built SPA with a real API

```ts
const pyro = await Pyro.launch({ args: ['--fork', '--static', `${apiOrigin}=${dist}`] });
await using page = await pyro.page({
  url: `${apiOrigin}/inbox`,                               // SPA fallback serves index.html
  initScripts: ['localStorage.setItem("token", "t")'],
});
await page.run([check(heading('Todos')).visible(), check.request('GET', '/api/items').status(200)]);
```

### A made-up origin (fully mocked)

`ORIGIN` does not need a listening server when API calls are mocked:

```ts
const pyro = await Pyro.launch({ args: ['--static', `http://app.test=${dist}`] });
await using page = await pyro.page({ initScripts: ['localStorage.setItem("token", "t")'] });
await page.run([
  mock('http://app.test/api/items', { json: [{ id: 7, title: 'Mocked item' }] }),
  goto('http://app.test/'),
  check(text('Mocked item')).visible(),
]);
```

### With `pyro e2e` setup module

```ts
// e2e/setup.ts
export default {
  async setup() { return { origin: 'http://localhost:3000', dist: `${process.cwd()}/apps/web/dist` }; },
  browser: (rt) => ({ args: ['--static', `${rt.origin}=${rt.dist}`] }),
} satisfies Setup<{ origin: string; dist: string }>;
```

Profiles, pools, and fork mode work identically against static origins. See [CI recipes](/e2e/ci) and [Project layout](/recipes/e2e-project-layout).
