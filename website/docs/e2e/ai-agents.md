# Writing tests with AI agents

`@povio/pyro` ships `node_modules/@povio/pyro/LLM.md`, a concise, version-matched guide for coding agents covering the seed-then-run model, locators, steps, Playwright porting, and failure diagnosis (source types live in `src/steps.ts` and `src/index.ts`).

For agents driving a browser via MCP/tool calls (`pyro mcp`, `@povio/pyro/agent`), see [AI agents: MCP and tool calling](/scraping/agents).

## Pointing your agent at `LLM.md`

| Tool | Setup |
| --- | --- |
| **Claude Code** | In `e2e/CLAUDE.md`: `Read and follow @../node_modules/@povio/pyro/LLM.md before writing or changing a test.` |
| **Cursor** | In `.cursor/rules/pyro.mdc` (`globs: e2e/**/*.test.ts`): `Before writing or changing a test, read node_modules/@povio/pyro/LLM.md and follow it.` |
| **Codex / others** | Add the same instruction to `AGENTS.md` (or paste `LLM.md` directly if the agent lacks file access) |

## Short rules snippet

Include project-specific profiles and seed helpers alongside these rules:

```markdown
## E2E tests (@povio/pyro)
- Seed data via API, then run ONE `page.run([...])` (split only if test JS must run mid-flow).
- Acquire pages from profiles: `await using page = await pyro.page({ as: 'employee', route: '/path' })`. Never sign in inside tests.
- Locators: `role` + name (`button('Save')`, `dialog().button('OK')`) → `label`/`placeholder`/`text` → `testId` → `css`. Strings are case-insensitive substrings; pass `{ exact: true }` for whole matches.
- Assert UI with `check(loc)...` and network with `check.request('POST', '/exact/path').status(200)` in the same `run`.
- Use `read(as)` / `evaluate(expr, as)` only for values computed in JS, asserted via `expect(r.values.x)`.
- Profiles: <list roles> · Seed helpers: <path>
```

## Review checklist & anti-patterns

Reject or fix these common agent mistakes:
- **No waits/retries:** No `sleep`, `waitForTimeout`, `expect.poll`, `waitForResponse`, `try/catch` around steps, or raised timeouts to hide failures.
- **No UI login/seeding in tests:** Put auth in profile `localStorage` or fork-mode `setup`, and seed via API.
- **No one-run-per-step or shared pages:** Batch steps into one `page.run([...])` and use `await using` per test.
- **Do not rewrite working Playwright suites** unless latency matters—just swap imports to `@povio/pyro/wright` ([Porting from Playwright](/e2e/porting)).

## Verification

Confirm new tests have one `page.run([...])` per flow, role/label locators, `check.request` in the same run as the action, and `await using` on every page, then stress-test under load to surface races:

```sh
pyro e2e -j 16
```

See [Debugging failures](/e2e/debugging) for interpreting `RunError` output.
