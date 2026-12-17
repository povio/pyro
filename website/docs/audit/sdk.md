# SDK (`@povio/pyro/audit`)

Import `runAudit` or individual composable helpers directly in TypeScript (`bun test`, `pyro e2e`, or custom scripts).

## Signed-in full-app audit (`runAudit`)

Pass a `profile` to sign in once before the audit begins. In `--fork` mode (the default when `runAudit` launches Pyro), each route forks cleanly from the signed-in snapshot:

```ts
import { button, label, waitForUrl } from '@povio/pyro';
import { formatTerminalReport, runAudit } from '@povio/pyro/audit';

const report = await runAudit({
  baseUrl: 'http://127.0.0.1:3000',
  profile: {
    name: 'member',
    definition: {
      url: 'http://127.0.0.1:3000/login',
      setup: [
        label('Email', { exact: true }).fill('member@example.com'),
        label('Password', { exact: true }).fill('secret-password'),
        button('Log in', { exact: true }).click(),
        waitForUrl(/^https?:\/\/[^/]+\/(?!login)/),
      ],
    },
  },
  routes: ['/', '/orders', '/orders/:id', '/settings'],
  resolveParam: async (pattern) => {
    if (pattern === '/orders/:id') return '/orders/ord_123';
    return undefined;
  },
  widths: [375, 1024, 1440],
  outDir: '.pyro-audit',
});

console.log(formatTerminalReport(report));
```

## Composable per-page helpers

You can also run individual audit steps inside any `@povio/pyro` or `@povio/pyro/e2e` test:

```ts
import { Pyro, goto, idle } from '@povio/pyro';
import {
  AUDIT_INIT_SCRIPT,
  auditA11y,
  auditLayout,
  auditLighthouseLite,
  probeInteractives,
} from '@povio/pyro/audit';

const pyro = await Pyro.launch({ args: ['--fork'] });
await using page = await pyro.page({ initScripts: [AUDIT_INIT_SCRIPT] });

const nav = await page.run([goto('http://127.0.0.1:3000/'), idle()]);
const layout = await auditLayout(page, '/', { widths: [375, 1440] });
const a11y = await auditA11y(page, '/', { includeKeyboard: true });
const lh = await auditLighthouseLite(page, '/', nav.requests);
const explored = await probeInteractives(page, '/', 'http://127.0.0.1:3000', {
  safeMutations: true,
});
```

## Exported API

| Export | Purpose |
| --- | --- |
| `runAudit(opts)` | Full-app crawler + all checks + report artifact generation (`report.html`, `report.md`, `report.json`, PNG contact sheets). |
| `AUDIT_INIT_SCRIPT` | Init script installed via `Profile.initScripts` or `page.addInitScript()` for runtime errors, listener tracking, layout, and diagnostics. |
| `auditLayout(page, route, opts)` | Multi-viewport table/text/dialog/overflow check + optional screenshots. |
| `captureContactSheet(sheetPage, shots, height)` | Stitches base64 PNG viewport shots side-by-side into one PNG `Buffer`. |
| `auditA11y(page, route, opts)` | Combined AX-tree structural checks, reading-order transcript, `axe-core`, and keyboard tab-walk. |
| `auditAxTree` / `auditAxe` / `auditKeyboard` | Individual accessibility audit passes. |
| `formatScreenReaderTranscript(axNodes)` | Renders `Accessibility.getFullAXTree` nodes into a reading-order transcript. |
| `auditLighthouseLite(page, route, requests, opts)` | SEO, Best Practices, image, DOM/request budgets, and coverage diagnostics. |
| `startCoverage(page)` / `collectCoverage(page, active)` | Native JSC precise JS coverage + CSS rule usage tracking helpers. |
| `probeInteractives(page, route, baseOrigin, opts)` | Discovers and clicks ARIA & non-ARIA clickables safely, cross-checks affordances, and audits revealed overlays. |
| `discoverTanStackRoutes(routeTreePath)` | Parses TanStack Router `routeTree.gen.ts` `FileRoutesByTo` routes. |
| `normalizeRoutePattern(routeOrPath)` | Collapses numeric IDs, UUIDs, and hashes to `:id` while preserving query keys. |
| `deduplicateFindings` / `formatHtmlReport` / `formatMarkdownReport` / `formatTerminalReport` / `writeAuditArtifacts` | Report deduplication, formatting, and artifact writing helpers. |
