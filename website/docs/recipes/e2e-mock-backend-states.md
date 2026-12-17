# Mocking backend states

Use `mock`, `hold`, and `release` inside `page.run([...])` to test error banners, empty states, loading spinners, disabled submit buttons, and slow APIs deterministically without sleeps.

Builds on `e2e/setup.ts` and `e2e/profiles.ts` from [Project layout](/recipes/e2e-project-layout).

## State matrix

| UI state | Mock options | Flow |
| --- | --- | --- |
| Error banner + Retry | `{ method: 'GET', status: 500, json: { error: 'down' }, times: 1 }` | `route('/projects')` → `button('Retry').click()` |
| Empty list | `{ method: 'GET', json: [] }` | `route('/projects')` |
| Loading spinner (`GET`) | `{ method: 'GET', hold: 'list', json: [...] }` | `route('/projects', { settle: false })` → `release('list')` |
| Slow API without `sleep` | `{ method: 'GET', delay: 400, json: [...] }` | `route('/projects')` (`settle` waits) |
| Disabled button while saving | `{ method: 'POST', hold: 'save', status: 201, json: {...} }` | `click({ settle: false })` → `release('save')` |
| Save error preserving input | `{ method: 'POST', status: 500, json: { error: 'database is down' } }` | `button('Create').click()` |

## Mock before `route`

A `mock` only intercepts requests fired **after** its step. Boot the profile on a quiet route (`/`), register `mock(...)` first, then navigate with `route('/projects')`:

```ts
// e2e/backend-states.test.ts
import { describe, expect, test } from '@povio/pyro/e2e';
import { button, check, label, mock, release, role, route, text } from '@povio/pyro';
import { pageAs } from './profiles';

const page = () => pageAs('member', '/');

describe('projects list', () => {
  test('shows an error banner, then recovers on Retry', async () => {
    await using p = await page();
    await p.run([
      mock('/api/projects', { method: 'GET', status: 500, json: { error: 'down' }, times: 1 }),
      route('/projects'),
      check(role('alert')).text('Could not load projects (500)'),
      button('Retry').click(), // mock consumed by times: 1; Retry hits real API
      check(label('Project name')).visible(),
      check(role('alert')).hidden(),
    ]);
  });

  test('shows the empty state', async () => {
    await using p = await page();
    await p.run([mock('/api/projects', { method: 'GET', json: [] }), route('/projects'), check(text('No projects yet')).visible()]);
  });

  test('shows a spinner while the list loads', async () => {
    await using p = await page();
    await p.run([
      mock('/api/projects', { method: 'GET', hold: 'list', json: [{ id: 1, name: 'Held', owner: 'x' }] }),
      route('/projects', { settle: false }),
      check(text('Loading projects…')).visible(),
      release('list'),
      check(text('Held')).visible(),
      check(text('Loading projects…')).hidden(),
    ]);
  });

  test('waits out a slow API without any sleep', async () => {
    await using p = await page();
    const r = await p.run([
      mock('/api/projects', { method: 'GET', delay: 400, json: [{ id: 1, name: 'Slow', owner: 'x' }] }),
      route('/projects'),
      check(text('Slow')).visible(),
    ]);
    expect((r.results[1] as { settleMs: number }).settleMs).toBeGreaterThan(400);
  });
});

describe('create form', () => {
  test('disables Create while saving', async () => {
    await using p = await page();
    await p.run([
      mock('/api/projects', { method: 'POST', hold: 'save', status: 201, json: { id: 9999, name: 'Draft', owner: 'x' } }),
      route('/projects'),
      label('Project name').fill('Draft'),
      button('Create').click({ settle: false }),
      check(button('Saving…')).disabled(),
      release('save'),
      check(text('Created Draft')).visible(),
      check(button('Create')).enabled(),
    ]);
  });

  test('shows the server error and lets the user try again', async () => {
    await using p = await page();
    await p.run([
      mock('/api/projects', { method: 'POST', status: 500, json: { error: 'database is down' } }),
      route('/projects'),
      label('Project name').fill('Doomed'),
      button('Create').click(),
      check.request('POST', '/api/projects').status(500),
      check(text('Could not create the project (500)')).visible(),
      check(button('Create')).enabled(),
      check(label('Project name')).value('Doomed'),
    ]);
  });
});
```

## Key rules and gotchas

| Rule | Behavior |
| --- | --- |
| Order matters | Register `mock` before `route('/projects')`; `pageAs('member', '/projects')` fetches first. |
| `times: 1` | Expires after one match; otherwise persists for the page lifetime. |
| `method` scoping | Set `method: 'GET'` so a list mock won't intercept `POST /api/projects`. |
| `hold` + `{ settle: false }` | Pass `{ settle: false }` on the trigger step to avoid a 1 s settle wait. |
| `delay` vs `hold` | Use `hold` + `release` for intermediate UI; `delay` for slow-backend timing. |
| Isolation | Mocks live on each `pyro.page()` context and never leak across tests. |

Next: [Requests and mocks](/e2e/network) · [Visual regression in CI](/recipes/e2e-visual-regression-ci)
