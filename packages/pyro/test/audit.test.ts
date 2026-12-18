import { afterAll, beforeAll, describe, expect, test } from 'bun:test';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { main as auditCli } from '../src/audit/cli.js';
import {
  computeScriptCoverageBytes,
  deduplicateFindings,
  formatHtmlReport,
  formatMarkdownReport,
  formatScreenReaderTranscript,
  layoutHints,
  normalizeRoutePattern,
  runAudit,
  type AuditReport,
  type AxNodeLike,
  type Finding,
} from '../src/audit/index.js';

const root = join(import.meta.dir, '../../..');
const bin =
  process.env.PYRO_BIN ??
  [join(root, 'target/release/pyro'), join(root, 'target/debug/pyro')].find(existsSync);

describe('audit unit helpers', () => {
  test('normalizeRoutePattern collapses numeric IDs, UUIDs, and $params while preserving query routes', () => {
    expect(normalizeRoutePattern('/')).toBe('/');
    expect(normalizeRoutePattern('/items/42')).toBe('/items/:id');
    expect(normalizeRoutePattern('/items/42?tab=info')).toBe('/items/:id?tab=info');
    expect(normalizeRoutePattern('/orders/550e8400-e29b-41d4-a716-446655440000/edit')).toBe('/orders/:id/edit');
    expect(normalizeRoutePattern('/?section=matters&matterId=550e8400-e29b-41d4-a716-446655440000&tab=overview')).toBe(
      '/?matterId=:id&section=matters&tab=overview',
    );
    expect(normalizeRoutePattern('/users/$userId')).toBe('/users/:userId');
  });

  test('layoutHints provides pixel delta guidance for headers and selects', () => {
    const hints = layoutHints([
      '"Customer Reference" is cut off (column header, 90 px for 140 px of text)',
      '"Very Long Option Name" is cut off (picked option of a Select, 80 px for 150 px of text)',
    ]);
    expect(hints.length).toBe(2);
    expect(hints[0]).toContain('at least 50 px');
    expect(hints[1]).toContain('80 px for 150 px');
  });

  test('formatScreenReaderTranscript renders reading-order hierarchy and states', () => {
    const nodes: AxNodeLike[] = [
      { nodeId: '1', ignored: false, role: { type: 'role', value: 'RootWebArea' }, name: { type: 'computedString', value: 'Demo' }, childIds: ['2', '3'] },
      {
        nodeId: '2',
        ignored: false,
        role: { type: 'role', value: 'heading' },
        name: { type: 'computedString', value: 'Welcome' },
        properties: [{ name: 'level', value: { type: 'integer', value: 1 } }],
        childIds: [],
      },
      {
        nodeId: '3',
        ignored: false,
        role: { type: 'role', value: 'button' },
        name: { type: 'computedString', value: 'Save' },
        properties: [{ name: 'disabled', value: { type: 'boolean', value: true } }],
        childIds: [],
      },
    ];
    const transcript = formatScreenReaderTranscript(nodes);
    expect(transcript).toContain('RootWebArea "Demo"');
    expect(transcript).toContain('  heading "Welcome" [level=1]');
    expect(transcript).toContain('  button "Save" [disabled]');
  });

  test('computeScriptCoverageBytes handles nested uncovered blocks via sweep-line', () => {
    const res = computeScriptCoverageBytes([
      {
        functionName: 'outer',
        ranges: [
          { startOffset: 0, endOffset: 100, count: 1 },
          { startOffset: 40, endOffset: 70, count: 0 },
        ],
      },
    ]);
    expect(res.totalBytes).toBe(100);
    expect(res.usedBytes).toBe(70);
  });

  test('deduplicateFindings merges identical issues across routes and formats markdown & html', () => {
    const raw: Finding[] = [
      { id: 'seo-missing-meta-description', category: 'seo', severity: 'minor', message: 'Missing <script>alert(1)</script> meta', route: '/' },
      { id: 'seo-missing-meta-description', category: 'seo', severity: 'minor', message: 'Missing <script>alert(1)</script> meta', route: '/items' },
      { id: 'smoke-http-error', category: 'smoke', severity: 'critical', message: 'HTTP 500', route: '/broken' },
    ];
    const deduped = deduplicateFindings(raw);
    expect(deduped.length).toBe(2);
    expect(deduped[0].id).toBe('smoke-http-error');
    expect(deduped[1].details?.routes).toEqual(['/', '/items']);

    const report: AuditReport = {
      baseUrl: 'http://localhost:3000',
      startedAt: '2026-01-01T00:00:00.000Z',
      durationMs: 120,
      checks: ['smoke', 'seo'],
      routesChecked: 2,
      statesExplored: 0,
      routes: [
        {
          route: '/',
          pattern: '/',
          heading: 'Home <b>tag</b>',
          status: 'ok',
          findings: [raw[0]],
          discoveredLinks: ['/items'],
          revealedStates: [],
          liveAnnouncements: [],
          contactSheetPath: '/tmp/out/home.png',
          screenReaderTranscript: 'RootWebArea "Home"',
          durationMs: 50,
        },
        { route: '/broken', pattern: '/broken', heading: 'Broken', status: 'fail', findings: [raw[2]], discoveredLinks: [], revealedStates: [], liveAnnouncements: [], durationMs: 70 },
      ],
      findings: raw,
      deduplicatedFindings: deduped,
      countsBySeverity: { critical: 1, serious: 0, moderate: 0, minor: 1, info: 0 },
      countsByCategory: { smoke: 1, layout: 0, a11y: 0, interactivity: 0, seo: 1, 'best-practices': 0, perf: 0 },
      artifacts: { contactSheets: [] },
    };
    const md = formatMarkdownReport(report);
    expect(md).toContain('# Pyro Audit Report');
    expect(md).toContain('`smoke-http-error`');
    expect(md).toContain('`/`, `/items`');

    const html = formatHtmlReport(report);
    expect(html).toContain('<!doctype html>');
    expect(html).toContain('id="sev-pills"');
    expect(html).toContain('&lt;script&gt;alert(1)&lt;/script&gt;');
    expect(html).toContain('Home &lt;b&gt;tag&lt;/b&gt;');
    expect(html).toContain('src="./home.png"');
    expect(html).toContain('RootWebArea &quot;Home&quot;');
  });
});

describe('audit integration against real Pyro', () => {
  const TINY_PNG = Buffer.from(
    'iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGP4z8AARAwQCgAf7gP9i18U1AAAAABJRU5ErkJggg==',
    'base64',
  );

  let server: ReturnType<typeof Bun.serve>;
  let baseUrl: string;
  let outDir: string;

  beforeAll(() => {
    outDir = mkdtempSync(join(tmpdir(), 'pyro-audit-'));
    server = Bun.serve({
      port: 0,
      fetch(req) {
        const { pathname } = new URL(req.url);
        if (pathname === '/pixel.png') {
          return new Response(TINY_PNG, { headers: { 'content-type': 'image/png' } });
        }
        if (pathname === '/missing.json') {
          return new Response('not found', { status: 404 });
        }
        if (pathname === '/') {
          return new Response(
            `<!doctype html>
            <html>
              <head>
                <title>Audit Home</title>
                <meta name="viewport" content="width=device-width, initial-scale=1">
                <style>
                  body { margin: 0; font-family: sans-serif; }
                  .clipped-h1 { width: 90px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
                  .wide-box { width: 820px; height: 20px; background: #eee; }
                  .unused-rule-one { color: red; }
                  #custom-modal { display: none; position: fixed; top: 40px; left: 40px; width: 240px; height: 120px; background: white; border: 1px solid #333; z-index: 50; }
                </style>
              </head>
              <body>
                <h1 class="clipped-h1">Extremely Long Page Heading That Clips</h1>
                <h3>Skipped Heading Level</h3>
                <div class="wide-box">overflowing box</div>
                <img src="/pixel.png">
                <nav>
                  <a href="/items">Items</a>
                  <a href="/items/1">Item 1</a>
                  <a href="/items/2">Item 2</a>
                  <a href="/items/3">Item 3</a>
                  <a href="/broken">Broken</a>
                </nav>
                <button id="icon-only-btn" type="button"><svg width="16" height="16"></svg></button>
                <button id="dead-btn" type="button">Dead Button</button>
                <div id="open-custom">Open Custom Panel</div>
                <div id="custom-modal">Custom Modal Content <button id="close-modal" type="button">Close</button></div>
                <script>
                  function neverCalled() { return 1 + 2 + 3; }
                  document.getElementById('open-custom').addEventListener('click', function () {
                    document.getElementById('custom-modal').style.display = 'block';
                  });
                  document.getElementById('close-modal').addEventListener('click', function () {
                    document.getElementById('custom-modal').style.display = 'none';
                  });
                </script>
              </body>
            </html>`,
            { headers: { 'content-type': 'text/html' } },
          );
        }
        if (pathname === '/items' || pathname.startsWith('/items/')) {
          return new Response(
            `<!doctype html><html lang="en"><head><title>Item</title><meta name="description" content="Item view"><meta name="viewport" content="width=device-width, initial-scale=1"></head>
            <body><main><h1>Item ${pathname}</h1></main></body></html>`,
            { headers: { 'content-type': 'text/html' } },
          );
        }
        if (pathname === '/broken') {
          return new Response(
            `<!doctype html><html lang="en"><head><title>Broken</title><meta name="description" content="Broken view"><meta name="viewport" content="width=device-width, initial-scale=1"></head>
            <body><main><h1>Broken Page</h1></main>
            <script>
              console.error('intentional console failure');
              fetch('/missing.json');
            </script></body></html>`,
            { headers: { 'content-type': 'text/html' } },
          );
        }
        return new Response('not found', { status: 404 });
      },
    });
    baseUrl = `http://127.0.0.1:${server.port}`;
  });

  afterAll(() => {
    server?.stop(true);
    rmSync(outDir, { recursive: true, force: true });
  });

  test.skipIf(!bin)(
    'crawls app, detects non-ARIA/non-pointer clickables, overlays, layout, a11y, smoke & coverage',
    async () => {
      const report = await runAudit({
        baseUrl,
        bin,
        widths: [375, 1440],
        maxRoutes: 10,
        maxDepth: 2,
        maxPerPattern: 2,
        outDir,
      });

      const visited = report.routes.map((r) => r.route);
      expect(visited).toContain('/');
      expect(visited).toContain('/items');
      expect(visited).toContain('/items/1');
      expect(visited).toContain('/items/2');
      // maxPerPattern: 2 skips /items/3 because /items/:id already ran twice.
      expect(visited).not.toContain('/items/3');
      expect(visited).toContain('/broken');

      const home = report.routes.find((r) => r.route === '/')!;
      const homeIds = new Set(home.findings.map((f) => f.id));

      // Layout faults (clipped heading + horizontal overflow)
      expect(homeIds.has('layout-text-clipped')).toBe(true);
      expect(homeIds.has('layout-horizontal-scroll')).toBe(true);

      // Non-ARIA, non-cursor-pointer <div id="open-custom"> + non-ARIA modal + dead button
      expect(homeIds.has('clickable-non-semantic')).toBe(true);
      expect(homeIds.has('clickable-missing-cursor')).toBe(true);
      expect(homeIds.has('overlay-missing-semantics')).toBe(true);
      expect(homeIds.has('dead-clickable')).toBe(true);
      expect(home.revealedStates.some((s) => s.includes('Custom Modal Content'))).toBe(true);

      // Native AX-tree + built-in axe-core checks + screen-reader transcript
      expect(homeIds.has('a11y-axe-not-installed')).toBe(false);
      expect([...homeIds].some((id) => id.startsWith('axe-'))).toBe(true);
      expect(homeIds.has('a11y-unnamed-control')).toBe(true);
      expect(homeIds.has('a11y-skipped-heading-level')).toBe(true);
      expect(homeIds.has('a11y-missing-main-landmark')).toBe(true);
      expect(home.screenReaderTranscript).toContain('RootWebArea "Audit Home"');

      // Lighthouse-lite diagnostics
      expect(homeIds.has('seo-missing-meta-description')).toBe(true);
      expect(homeIds.has('seo-missing-html-lang')).toBe(true);
      expect(homeIds.has('a11y-img-missing-alt')).toBe(true);
      expect(homeIds.has('perf-img-missing-dimensions')).toBe(true);
      expect(home.metrics?.domNodes).toBeGreaterThan(5);

      // Smoke runtime + HTTP error on /broken
      const broken = report.routes.find((r) => r.route === '/broken')!;
      const brokenIds = new Set(broken.findings.map((f) => f.id));
      expect(brokenIds.has('smoke-runtime-error')).toBe(true);
      expect(brokenIds.has('smoke-http-error')).toBe(true);

      // Artifacts written
      expect(existsSync(report.artifacts.jsonPath!)).toBe(true);
      expect(existsSync(report.artifacts.markdownPath!)).toBe(true);
      expect(existsSync(report.artifacts.htmlPath!)).toBe(true);
      const md = readFileSync(report.artifacts.markdownPath!, 'utf8');
      expect(md).toContain('# Pyro Audit Report');
      const html = readFileSync(report.artifacts.htmlPath!, 'utf8');
      expect(html).toContain('<!doctype html>');
      expect(html).toContain('clickable-non-semantic');
    },
    60_000,
  );

  test('CLI --help exits 0', async () => {
    const logs: string[] = [];
    const origLog = console.log;
    console.log = (...args: unknown[]) => logs.push(args.join(' '));
    try {
      const code = await auditCli(['--help']);
      expect(code).toBe(0);
      expect(logs.join('\n')).toContain('usage: pyro audit');
    } finally {
      console.log = origLog;
    }
  });

  test.skipIf(!bin)(
    'CLI runs against live server, emits JSON report, and exits 1 on serious findings',
    async () => {
      const cliOut = mkdtempSync(join(tmpdir(), 'pyro-audit-cli-'));
      const prevBin = process.env.PYRO_BIN;
      process.env.PYRO_BIN = bin;
      const logs: string[] = [];
      const origLog = console.log;
      console.log = (...args: unknown[]) => logs.push(args.join(' '));
      try {
        const code = await auditCli([baseUrl, '--out', cliOut, '--max-routes', '2', '--json']);
        expect(code).toBe(1);
        const parsed = JSON.parse(logs.join('\n')) as AuditReport;
        expect(parsed.routesChecked).toBe(2);
        expect(existsSync(join(cliOut, 'report.json'))).toBe(true);
      } finally {
        console.log = origLog;
        if (prevBin === undefined) delete process.env.PYRO_BIN;
        else process.env.PYRO_BIN = prevBin;
        rmSync(cliOut, { recursive: true, force: true });
      }
    },
    60_000,
  );
});
