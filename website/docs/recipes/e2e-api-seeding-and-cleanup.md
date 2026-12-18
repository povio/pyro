# API seeding and cleanup

Seed test state via your REST API, isolate concurrent tests with unique names, clean up with `defer`, fail the run on leaked records in `teardown`, and assert request payloads with `check.request`.

Builds on the app, `e2e/profiles.ts`, and `package.json` from [Project layout](/recipes/e2e-project-layout).

## Shared seed and leak check (`e2e/setup.ts`)

Seed read-only shared fixtures (`Handbook`) in `setup()`, and fail `teardown()` if any test leaves non-shared records behind:

```ts
// e2e/setup.ts (teardown excerpt; setup() matches Project layout)
async teardown(rt) {
  const res = await fetch(`${rt.origin}/api/projects`, { headers: { authorization: `Bearer ${rt.sessions.admin.token}` } });
  const left = (await res.json()).filter((p: { name: string }) => p.name !== 'Handbook');
  rt.stop();
  if (left.length) throw new Error(`tests left ${left.length} projects behind: ${left.map((p: { name: string }) => p.name).join(', ')}`);
}
```

## Seed and cleanup helpers (`e2e/api.ts`)

`defer()` runs after each test in LIFO order, even on failure or timeout. Default names use `testInfo()?.name` so leaked rows identify their test:

```ts
// e2e/api.ts
import { defer, testInfo } from '@povio/pyro/e2e';
import { rt, type Role } from './profiles';

async function call(role: Role, method: string, path: string, body?: unknown) {
  const res = await fetch(`${rt().origin}${path}`, {
    method,
    headers: { 'content-type': 'application/json', authorization: `Bearer ${rt().sessions[role].token}` },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!res.ok) throw new Error(`${method} ${path}: ${res.status} ${await res.text()}`);
  return res.status === 204 ? undefined : res.json();
}

export const unique = (what: string) => `${what} ${crypto.randomUUID().slice(0, 8)}`;

export async function seedProject(role: Role, name = unique(testInfo()?.name ?? 'project')) {
  const project: { id: number; name: string } = await call(role, 'POST', '/api/projects', { name });
  defer(() => deleteProject(project.id));
  return project;
}

export const deleteProject = (id: number) =>
  fetch(`${rt().origin}/api/projects/${id}`, { method: 'DELETE', headers: { authorization: `Bearer ${rt().sessions.admin.token}` } }); // tolerates 404

export async function findProject(name: string) {
  const list: { id: number; name: string }[] = await call('admin', 'GET', '/api/projects');
  return list.find((p) => p.name === name);
}
```

## Specs with `check.request` (`e2e/projects-api.test.ts`)

```ts
import { defer, expect, test } from '@povio/pyro/e2e';
import { button, check, label, testId, text } from '@povio/pyro';
import { pageAs } from './profiles';
import { deleteProject, findProject, seedProject, unique } from './api';

test('the create form posts exactly the name', async () => {
  const name = unique('Budget');
  defer(async () => { const c = await findProject(name); if (c) await deleteProject(c.id); });
  await using page = await pageAs('member', '/projects');
  const r = await page.run([
    label('Project name').fill(name),
    button('Create').click(),
    check.request('POST', '/api/projects').status(201).body(`"name":"${name}"`).bodyKeys(['name']).headers({ authorization: /^Bearer [0-9a-f-]{36}$/ }).count(1),
    check(text(`Created ${name}`)).visible(),
  ]);
  const post = r.requests.find((q) => q.method === 'POST') as { postData?: string } | undefined; // postData exists at runtime
  expect(JSON.parse(post?.postData ?? '{}')).toEqual({ name });
});

test('deletes a seeded project', async () => {
  const project = await seedProject('admin');
  await using page = await pageAs('admin', '/projects');
  await page.run([
    button(`Delete ${project.name}`).click(),
    check.request('DELETE', `/api/projects/${project.id}`).status(204),
    check(testId(`project-${project.id}`)).count(0),
  ]);
  expect(await findProject(project.name)).toBeUndefined();
});
```

## `check.request` modifiers and diagnostics

| Modifier | Asserts |
| --- | --- |
| `.status(code)` | Response HTTP status. |
| `.body(str \| RegExp)` | Substring or pattern match against raw request body. |
| `.bodyKeys(['k1', ...])` | JSON object has these exact top-level keys (catches extra fields). |
| `.headers({ name: val })` | Header matches; sensitive headers like `authorization` print as `[REDACTED]` on failure. |
| `.count(n)` | Exact count of requests matching all modifiers (prevents double-submits). |

- **Debugging mismatches:** Failing `body`, `bodyKeys`, or `headers` checks report `0 matching requests ... want 1`; inspect `r.requests` (see [Debugging failures](/e2e/debugging#reading-results-and-requests)).
- **No delete endpoint?** Prefix records per test and purge by prefix or reset the DB in `teardown`, or scope each test to its own tenant/user.

Next: [Mocking backend states](/recipes/e2e-mock-backend-states) · [Requests and mocks](/e2e/network)
