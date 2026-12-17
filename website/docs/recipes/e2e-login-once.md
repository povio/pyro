# Signing in once

Boot the app once, sign in once per role via the UI in fork mode, and derive per-feature snapshots with `base` so tests start signed in on the target screen.

Use this for `httpOnly` cookie sessions or client-state logins (for `localStorage` tokens, see [Project layout](/recipes/e2e-project-layout)). Requires fork mode (macOS Apple silicon, Linux x64/arm64).

## Snapshot hierarchy

```text
signed-out            boots /login once
├── admin             setup: sign in as ada@example.com once
└── member            setup: sign in as max@example.com once
    └── member-projects   setup: route('/projects') once for the file
```

## Role profiles (`e2e/profiles.ts`)

Start only the backend and static server in `e2e/setup.ts` (`browser: (rt) => ({ args: ['--static', `${rt.origin}=${rt.dist}`] })`), then register shared memoized role profiles:

```ts
// e2e/profiles.ts
import { browser, setupResult } from '@povio/pyro/e2e';
import { button, check, label, text } from '@povio/pyro';
import type { Runtime } from './setup';

export const rt = () => setupResult<Runtime>();
export const signIn = (email: string, password: string) => [
  label('Email').fill(email),
  label('Password').fill(password),
  button('Sign in').click(),
  check(text('Signed in as')).visible(), // always assert target state at the end of setup
];

let roles: Promise<void> | undefined;
export function roleProfiles() {
  return (roles ??= (async () => {
    const pyro = await browser();
    const url = `${rt().origin}/login`;
    await pyro.profile('signed-out', { url, viewport: { width: 1280, height: 800 } });
    await pyro.profile('admin', { base: 'signed-out', url, setup: signIn('ada@example.com', 'admin-pass') });
    await pyro.profile('member', { base: 'signed-out', url, setup: signIn('max@example.com', 'member-pass') });
  })());
}
```

A failing `setup` step rejects `pyro.profile()` with `ProfileSetupError` (in releases ≤0.0.33, failures only log to stderr; see [Setup steps](/e2e/fork#setup-steps)).

## Per-feature snapshot (`base`)

Register a feature profile in `beforeAll` and release it in `defer` so its template process exits after the `describe`. Pass the base's `url` (required) and move with `route`:

```ts
// e2e/projects.test.ts
import { beforeAll, browser, defer, describe, test } from '@povio/pyro/e2e';
import { button, check, heading, label, route, testId, text } from '@povio/pyro';
import { roleProfiles, rt } from './profiles';
import { api, unique } from './api';

describe('projects', () => {
  beforeAll(async () => {
    await roleProfiles();
    const pyro = await browser();
    await pyro.profile('member-projects', {
      base: 'member',
      url: `${rt().origin}/login`,
      setup: [route('/projects'), check(label('Project name')).visible()],
    });
    defer(() => pyro.releaseProfile('member-projects'));
  });

  test('creates a project', async () => {
    const name = unique('Roadmap');
    defer(() => api('DELETE', `/api/projects?name=${name}`));
    await using page = await (await browser()).page({ as: 'member-projects' });
    await page.run([label('Project name').fill(name), button('Create').click(), check.request('POST', '/api/projects').status(201), check(text(`Created ${name}`)).visible()]);
  });

  test('shows a project created after the snapshot', async () => {
    const project = await api('POST', '/api/projects', { name: unique('Seeded') });
    defer(() => api('DELETE', `/api/projects/${project.id}`));
    // Pass route so the app re-fetches instead of using the snapshot's stale list
    await using page = await (await browser()).page({ as: 'member-projects', route: '/projects' });
    await page.run([check(heading('Projects')).visible(), check(testId(`project-${project.id}`)).visible()]);
  });
});
```

## Tests that sign out

Pages forked from `member` share the same server session token. Signing out on a `member` page revokes that token on the server and breaks concurrent/subsequent `member` pages and `ProfileSetupError` hooks. Sign in fresh from `signed-out` instead:

```ts
// e2e/auth.test.ts
import { browser, test } from '@povio/pyro/e2e';
import { button, check, heading } from '@povio/pyro';
import { roleProfiles, signIn } from './profiles';

test('signs out', async () => {
  await roleProfiles();
  await using page = await (await browser()).page({ as: 'signed-out' });
  await page.run([...signIn('max@example.com', 'member-pass'), button('Sign out').click(), check.request('POST', '/api/logout').status(204), check(heading('Sign in')).visible()]);
});
```

## Keeping tests independent

| Rule | Why |
| --- | --- |
| Unique data + `defer` cleanup | Specs across all files run concurrently against one backend. |
| Never mutate shared sessions | Logout, password, and role tests must start from `signed-out`. |
| Use `route` for post-snapshot data | Snapshots freeze DOM/state at the moment `setup` finished. |
| Avoid implicit ordering | Use `test.serial` / `describe.serial` only when server state requires it. |

Next: [API seeding and cleanup](/recipes/e2e-api-seeding-and-cleanup) · [Fork mode in tests](/e2e/fork)
