# Pyro Studio app — how this codebase works

Pyro Studio is one app. It replaces an earlier prototype made of six separate HTML pages
(`docs/plans/studio/*.html`), where each page invented its own tickets, prices, routes and
people, and nothing followed the git branch you were on. Those pages are now only a reference
for features and look. **Do not copy their data.**

Read first, in this order:

1. `docs/plans/studio/model.md` — the model in prose. The one rule: everything a mode shows is
   "of the current workspace".
2. `apps/studio/src/model/types.ts` — the same model as types. The contract.
3. `apps/studio/src/sim/WORLD.md` — the one demo project. Every id, name, price, route, table
   and ticket exists once.
4. `apps/studio/src/model/{spec,git,plan,workspace}.ts` — the rules as pure functions (tested).

## Layers

```
src/model     Nouns and rules. Pure TypeScript, no React, no browser APIs. Tested with bun.
src/sim       The simulated app: world data, screens as data, test runner, migrations, API answers.
              Pure except src/sim/app/view (React renderer).
src/store     One zustand store over StudioState, actions = the buttons in model.md, persistence,
              and the mock adapters (agent, Boards, backend) that play over time.
src/ui        Studio's own component kit and theme. Knows nothing about the model.
src/shell     Router, top bar, workspace switcher, mode nav, spotlight, shared dialogs.
src/modes/*   home, overview, build, design, test, demo, backend. Views over the store.
```

Dependencies go one way: `ui` ← `shell`/`modes`; `model` ← `sim` ← `store` ← `shell` ← `modes`.
`model` imports nothing else, except `model/actions.ts`, which composes the model with `sim`.
`ui` imports nothing but React and icons. A mode never imports another mode.

## Rules that keep the modes consistent

1. **No mode owns facts.** Tickets, people, prices, routes, tables, tests, branches come from the
   store. A mode never hard-codes them and never keeps its own copy in localStorage.
2. **No mode draws the demo app by hand.** Every picture of the app (canvas frame, preview,
   comparison, thumbnail, test filmstrip) is `<AppFrame>` from `src/sim` with a spec, a moment
   and a viewport. Two workspaces differ because their specs differ.
3. **Everything is read through the Context** (`project`, `workspace`, `ticket`, `spec`, `now`,
   `editable`). Never read "the first workspace" or "the base spec" directly when the user is
   looking at a workspace.
4. **Every change to the app goes through the store's `change` action**, which refuses when the
   workspace is not editable and returns what to offer instead (start a branch, open locally,
   resume). Never mutate specs or commits anywhere else.
5. **The address names the project and the workspace.** Links between modes are built with the
   router helpers, so switching mode can never lose the branch.
6. Mode-only UI state (selected tab, zoom, open panels) lives in the mode, keyed by project and
   workspace where that matters. It may be persisted through the store's `ui` slice, never in a
   localStorage key of its own.

## Working here

- `bun` only. Scripts: `bun run typecheck`, `bun test ./src`, `bun run build`, `bun run dev` (port 5199).
- Dependencies available: react 19, zustand, lucide-react, clsx, tailwindcss 4, the two
  fontsource fonts. Ask before adding anything else; a small util is better written by hand.
- TypeScript strict. Import with the `@/` alias. `import type` for types
  (`verbatimModuleSyntax` is on).
- Do not run git commands that change anything. This checkout has other people's uncommitted
  work in it. Do not create commits or branches.
- Stay inside the folders your brief gives you. If you need something from another folder,
  prefer adding a new file in your own folder. When a shared file truly needs a line, add it
  with a small exact edit (never rewrite the file) and list it in your report.
- When several agents work at once, another agent's half-written file can break the typecheck
  or build for a moment. Fix only your own files; retry.

## UI rules

- Words: plain language, sentence case, no jargon a designer or product manager would not use.
  "Save" not "Commit", "Share" not "Open PR", "Update from main" not "Rebase". Git words may
  appear as secondary detail (a branch name, a commit id), never as the primary label.
- No time estimates anywhere in the UI or docs.
- Icons: `lucide-react` only. No Unicode symbols or emoji as icons (they do not render in Pyro).
- No native `<select>` and no `<input type="color">` (not painted in Pyro): use the kit's Menu,
  Select and ColorField.
- Use the kit (`src/ui`) and its theme variables. No new colour values in modes. Light and dark
  both work (`light-dark()`).
- Every interactive element is reachable with a real click and has an accessible name
  (`aria-label` on icon-only buttons). Tests drive the app by role and name.
- Density: this is a tool people sit in all day. 13px base text, compact rows, no decorative
  chrome. When in doubt, remove.

## Building a mode or a shell part

Everything below exists and works. Read the named files; they are short and commented.

**Where you are** — `src/shell/here.ts`: `useHere()` → `{ projectId, project, wsId, ticketKey, ctx, me, mode, route }`.
`ctx` is the `Context`: `workspace`, `ticket`, `spec` (the app as this workspace has it, unsaved
changes included), `now` (base at the fork point), `editable`. When the address names a ticket
whose work has not started, `wsId` is base and `ticketKey` is that ticket.

**Addresses** — `src/shell/router.ts`: `useRoute()`, `go(to)`, `href(to)`, `<A to>`, `setParams()`.
`#/p/<project>/w/<workspace>/<mode>/<sub...>?params`. `sub` and `params` belong to the mode: use
them for anything a link should restore (selected tab, table, run, screen). `go({ mode: 'test' })`
keeps the workspace; `go({ w: 'acme-142' })` keeps the mode. Always link with `<A>` or `go`,
never by building hash strings.

**Drawing the app** — `src/shell/world.ts`: `useWorld('built' | 'now' | 'planned')` →
`{ spec, rows, env, borrowed }`, ready for `<AppFrame spec rows route state viewport />` from
`@/sim/app/view` (also `nodeAt`, `nodeRect`; `layers`, `linksOf`, `statesFor`, `initialMoment`,
`dispatch` from `@/sim/app`; `nodeMeta`, `nodeProps`, `nodesOf` from `@/sim/app/nodes`). Read a
node's values with `nodeProps(spec, id)`, never `spec.nodes[id]`. For any other spec (a commit,
a variant) use `worldOf` or pass that spec with the same rows.

**Changing things** — `src/shell/api.ts`: `const edit = useEdit(); await edit({ path, value })`
(or an array for one logical edit). It makes the change, or offers the way to make the workspace
editable, carries the edit over and moves you there. Never call the store's `change` yourself.
Shared flows: `shell.save(here)`, `shell.share(here)`, `shell.signOff(here)`,
`shell.updateFromMain(here)`, `shell.pull(here)`, `shell.startWork(projectId, ticketKey)`,
`shell.park(here)` (asks what to do with unsaved changes), `shell.openChanges(here)`, `shell.openSpotlight(text?)`. Report the selection with
`setSelection({ node, route, label })`; offer Cmd K entries with `useSpotlightSource`.

**Reading** — `src/store/index.ts` hooks (`useStudio`, `useProject`, `useSummary`, `useSummaries`,
`useWaiting`, `useTicket`, `useThread`, `useLatestRun`, `useEnv`, `useUi` + `setUi`) and the pure
functions in `src/model/*` and `src/sim/*` (for example `workspaceChanges`, `branchCommits`,
`behindCommits`, `specAt`, `plannedSpec`, `drift`, `itemStatus`, `summarize`, `overlaps`,
`fileDiffs`, `fileText`, `repoFiles`, `describeChange`, `nodeLabel`, `migrationsBetween`,
`pendingMigrations`, `tableImpact`, `schemaChecks`, `runPlan`, `explainFailure`, `plansTouching`).
Selectors passed to `useStudio` must return a stable value (a primitive, or an object that is
the same until the store changes it); compute lists with `useMemo` from stable inputs.

**Doing** — `src/store/actions.ts`: every other button (start work, agents and messages, tests,
tickets, backend, demo). Each returns a small result: show `text` in a toast when it is refused.

**Components** — `@/ui` only (see `src/ui/index.ts`; the gallery at `dev/kit.html` shows every
one). Theme tokens are Tailwind colours: `bg-panel`, `bg-panel-2`, `border-line`, `text-muted`,
`text-faint`, tones `accent | blue | ok | warn | bad | violet` each with `-ink` (text), `-soft`
(tinted background) and `-line`. Type scale: `text-2xs` 11, `text-xs` 12, `text-sm` 13 (default),
`text-base` 14, `text-lg` 16, `text-xl` 20. Branch names, ids, file names: `font-mono`.

**The earlier prototype is your feature list, not your source.** Each mode has a page in
`docs/plans/studio/` (served at http://127.0.0.1:8765/). Open it in Pyro and click around to see
what the mode did and how it was laid out after several rounds of feedback from the product
owner. Rebuild that on the model; do not port its code or its data.

**Acceptance** is `docs/plans/studio/user-stories.md`: the stories your part appears in must
work with real clicks, with the facts in `src/sim/WORLD.md`.

## Checking your work in Pyro (required)

Pyro is the browser engine this app will ship on, so that is where it is tested: with real
clicks, not `evaluate` tricks. Run your own dev server on the port in your brief (several run
from this folder at once, each with its own cache), and keep it running while you work:

```sh
mkdir -p /tmp/studio-app/<you>/shots && cd /tmp/studio-app/<you> && ln -sfn /tmp/bmcheck/node_modules node_modules
cd /Users/xban1x/Povio/lightningpanda/apps/studio && STUDIO_CACHE=/tmp/studio-app/<you>/.vite nohup bunx --bun vite --port <port> --strictPort --host 127.0.0.1 > /tmp/studio-app/<you>/vite.log 2>&1 &
```

- `http://127.0.0.1:<port>/dev/modes.html#/p/acme-web/w/acme-151/build` is the app with a plain
  dev bar (workspace picker, mode tabs, agent speed, Reset demo). It does not depend on the real
  top bar, which another agent may be rewriting. `http://127.0.0.1:<port>/index.html#/...` is the
  full app.
- Modes are loaded lazily, so another agent's half-written mode does not break yours. A broken
  shared file can: wait a moment and retry, and fix only your own files.

```ts
// /tmp/studio-app/<you>/check.ts   run with: cd /tmp/studio-app/<you> && bun check.ts
import { chromium } from '@povio/pyro/wright';
const browser = await chromium.launch();
const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } });
const page = await ctx.newPage();
const errs: string[] = [];
page.on('console', (m: any) => { if (m.type() === 'error') errs.push(m.text()); });
page.on('pageerror', (e: any) => errs.push('pageerror: ' + e.message));
await page.goto('http://127.0.0.1:<port>/dev/modes.html#/p/acme-web/w/acme-151/build');
await page.waitForTimeout(1500);                                   // first load compiles
await page.evaluate(() => localStorage.clear());                   // start from the seeded demo...
await page.reload(); await page.waitForTimeout(1200);              // ...every run
await page.getByRole('button', { name: 'Save' }).click();          // locators only: page.click() does not exist
await page.waitForTimeout(300);
await page.screenshot({ path: '/tmp/studio-app/<you>/shots/01.png' });
console.log(errs.length ? errs : 'no console errors');
await browser.close();
```

Pyro notes:
- `page.goto` to the same page with another `#address` fails. Change the address with a click, or
  `await page.evaluate(() => { location.hash = '#/p/acme-web/overview'; })`.
- The driver refuses to click `aria-disabled` elements; assert the attribute instead.
- Agents play in real time. For checks, set the speed first: the dev bar's "Agents" select, or
  `localStorage` is not needed: call the action through the UI. Waiting on text with a generous
  timeout beats fixed sleeps.
- Drag with `page.mouse.move/down/up`. Wheel with `page.mouse.wheel`.
- The app saves itself a moment after every change, so `localStorage.clear()` followed by `reload()` can
  have the old document written back in between. To be sure of the seeded demo, clear storage from a
  page of the same origin that does not run the app (`/favicon.svg`), then open the app. `e2e/smoke.ts`
  does this, and visits every view of every workspace in light and dark.

Look at your screenshots (Read the PNG) before you say something works. A flow counts as
working only when you clicked through it in Pyro and saw the result. Judge the picture too:
alignment, spacing, clipped text, empty areas, anything that looks like a prototype instead of
a product. Fix what you see.

## Reporting

End with a short report: what exists (files, entry points, public API), what you verified in
Pyro (which flows, with screenshot paths), what is missing or faked, and every edit you made
outside your folders. Say plainly what does not work.
