# Project layout for a new E2E suite

Structure a native `pyro e2e` suite with a single setup module, one booted profile per role, API seed helpers, and JUnit reporting.

## Directory layout

| Path | Purpose | Lifecycle |
| --- | --- | --- |
| `e2e/setup.ts` | Start API, sign in roles via API, seed shared data | Once before any spec loads |
| `e2e/profiles.ts` | Register one `pyro.profile()` per role (memoized) | Once on first `pageAs()` call |
| `e2e/api.ts` | Create/delete unique per-test data via API | Per test |
| `e2e/<feature>.test.ts` | Feature specs (`describe` per screen) | All files in one shared queue |

## Scripts and `.gitignore`

```json
// package.json
{
  "scripts": {
    "e2e": "pyro e2e e2e --setup e2e/setup.ts --timeout 30000",
    "e2e:ci": "pyro e2e e2e --setup e2e/setup.ts --timeout 30000 --junit junit.xml"
  }
}
```

Install `@povio/pyro` as a dev dependency (`bun add --dev @povio/pyro`; see [Installation](/guide/installation#binary-resolution-order) before release). `--timeout 30000` exceeds the 5 s default step timeout so failing steps report their selector/reason instead of `TimeoutError`. Add `node_modules`, `junit.xml`, `*.actual.png`, and `*.diff.png` to `.gitignore`.

## Setup and profiles

`setup()` starts your backend (or spawns it with a health check) and signs in each role via API. `--static` serves `dist/` on the API's origin so `/api/...` routes hit the backend with no separate frontend server:

```ts
// e2e/setup.ts
import type { Setup } from '@povio/pyro/e2e';
import { startApi } from '../api/server';

type Session = { token: string; user: { name: string; role: string } };
export type Runtime = { origin: string; dist: string; sessions: { admin: Session; member: Session }; stop: () => void };

const signIn = (origin: string, email: string, password: string): Promise<Session> =>
  fetch(`${origin}/api/login`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ email, password }),
  }).then((r) => { if (!r.ok) throw new Error(`sign-in ${email}: ${r.status}`); return r.json(); });

export default {
  async setup() {
    const api = startApi();
    const origin = api.url.origin;
    const [admin, member] = await Promise.all([signIn(origin, 'ada@example.com', 'admin-pass'), signIn(origin, 'max@example.com', 'member-pass')]);
    await fetch(`${origin}/api/projects`, { method: 'POST', headers: { authorization: `Bearer ${admin.token}` }, body: JSON.stringify({ name: 'Handbook' }) });
    return { origin, dist: new URL('../dist', import.meta.url).pathname, sessions: { admin, member }, stop: () => api.stop(true) };
  },
  browser: (rt) => ({ args: ['--static', `${rt.origin}=${rt.dist}`] }),
  teardown: (rt) => rt.stop(),
} satisfies Setup<Runtime>;
```

`e2e/profiles.ts` registers each role once across the shared module graph using `localStorage` sessions and navigates forked pages in-place with `route`:

```ts
// e2e/profiles.ts
import { browser, setupResult } from '@povio/pyro/e2e';
import type { Runtime } from './setup';

export type Role = 'admin' | 'member';
export const rt = () => setupResult<Runtime>();

let registered: Promise<void> | undefined;
function profiles() {
  return (registered ??= (async () => {
    const pyro = await browser();
    const { origin, sessions } = rt();
    for (const role of ['admin', 'member'] as const) {
      await pyro.profile(role, { url: `${origin}/`, localStorage: { session: JSON.stringify(sessions[role]) }, viewport: { width: 1280, height: 800 } });
    }
  })());
}

export async function pageAs(role: Role, route: string) {
  await profiles();
  return (await browser()).page({ as: role, route });
}
```

## Specs and running

```ts
// e2e/users.test.ts
import { describe, test } from '@povio/pyro/e2e';
import { check, heading, row, text } from '@povio/pyro';
import { pageAs } from './profiles';

describe('users', () => {
  test('an admin sees every user', async () => {
    await using page = await pageAs('admin', '/users');
    await page.run([check(heading('Users')).visible(), check(row('Max Member')).containsText('member'), check(row()).count(3)]);
  });

  test('a member is refused', async () => {
    await using page = await pageAs('member', '/users');
    await page.run([check.request('GET', '/api/users').status(403), check(text('Only admins can see users')).visible()]);
  });
});
```

Run locally with `bun run e2e` or generate `junit.xml` in CI with `bun run e2e:ci`. On failure, `RunError` reports the failing `step` index in `page.run([...])` and what the browser saw (see [Debugging failures](/e2e/debugging)).

Next: [Signing in once](/recipes/e2e-login-once) · [API seeding and cleanup](/recipes/e2e-api-seeding-and-cleanup) · [CI recipes](/e2e/ci)
