import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { Pyro, evaluate, goto, idle, viewport, type Page } from '../index.js';
import { auditA11y } from './a11y.js';
import { discoverTanStackRoutes, normalizeRoutePattern, probeInteractives } from './explore.js';
import { auditLayout, captureContactSheet, DEFAULT_LAYOUT_HEIGHT, DEFAULT_LAYOUT_WIDTHS } from './layout.js';
import { auditLighthouseLite, collectCoverage, startCoverage } from './lighthouse.js';
import { AUDIT_INIT_SCRIPT } from './page-script.js';
import { deduplicateFindings, summarizeCounts, writeAuditArtifacts } from './report.js';
import type {
  AuditCheckName,
  AuditOptions,
  AuditReport,
  Finding,
  LighthouseMetrics,
  RouteReport,
} from './types.js';

export * from './types.js';
export { AUDIT_INIT_SCRIPT, layoutHints } from './page-script.js';
export { auditLayout, captureContactSheet, DEFAULT_LAYOUT_WIDTHS, DEFAULT_LAYOUT_HEIGHT } from './layout.js';
export { auditA11y, auditAxTree, auditAxe, auditKeyboard, formatScreenReaderTranscript } from './a11y.js';
export { auditLighthouseLite, collectCoverage, computeScriptCoverageBytes, startCoverage } from './lighthouse.js';
export { discoverTanStackRoutes, normalizeRoutePattern, probeInteractives } from './explore.js';
export {
  deduplicateFindings,
  formatHtmlReport,
  formatMarkdownReport,
  formatTerminalReport,
  severityRank,
  summarizeCounts,
  writeAuditArtifacts,
} from './report.js';

const DEFAULT_CHECKS: AuditCheckName[] = ['smoke', 'layout', 'a11y', 'seo', 'best-practices', 'perf', 'explore'];

function sanitizeRouteFilename(route: string): string {
  return route.replaceAll(/[^A-Za-z0-9-]+/g, '_').replace(/^_+|_+$/g, '') || 'home';
}

function normalizeSeedRoute(input: string, baseOrigin: string): string {
  if (input.startsWith('http://') || input.startsWith('https://')) {
    const u = new URL(input);
    if (u.origin !== baseOrigin) return '/';
    return `${u.pathname}${u.search}` || '/';
  }
  return input.startsWith('/') ? input : `/${input}`;
}

/**
 * Runs a full-app or multi-route audit (smoke, responsive layout, a11y,
 * Lighthouse-lite diagnostics, and ARIA + non-ARIA interactive exploration).
 */
export async function runAudit(opts: AuditOptions): Promise<AuditReport> {
  const startedAt = new Date().toISOString();
  const t0 = performance.now();
  const base = new URL(opts.baseUrl);
  const baseOrigin = base.origin;
  const checks = opts.checks && opts.checks.length > 0 ? opts.checks : DEFAULT_CHECKS;
  const widths = [...(opts.widths && opts.widths.length > 0 ? opts.widths : DEFAULT_LAYOUT_WIDTHS)].sort(
    (a, b) => a - b,
  );
  const viewportHeight = opts.viewportHeight ?? DEFAULT_LAYOUT_HEIGHT;
  const maxRoutes = opts.maxRoutes ?? 30;
  const maxDepth = opts.maxDepth ?? 3;
  const maxPerPattern = opts.maxPerPattern ?? 2;
  const timeout = opts.timeout ?? 25_000;
  const wantScreenshots = Boolean(opts.outDir) && (opts.screenshots ?? true);

  if (opts.outDir) mkdirSync(opts.outDir, { recursive: true });

  const ownsBrowser = !opts.pyro;
  let pyro: Pyro;
  if (opts.pyro) {
    pyro = opts.pyro;
  } else {
    try {
      pyro = await Pyro.launch({ ...(opts.bin ? { bin: opts.bin } : {}), args: ['--fork'] });
    } catch {
      pyro = await Pyro.launch({ ...(opts.bin ? { bin: opts.bin } : {}) });
    }
  }

  let profileName: string | undefined;
  if (opts.profile) {
    profileName = opts.profile.name;
    const mergedInitScripts = [AUDIT_INIT_SCRIPT, ...(opts.profile.definition.initScripts ?? [])];
    await pyro.profile(profileName, {
      ...opts.profile.definition,
      initScripts: mergedInitScripts,
    });
  }

  // Build initial queue of routes.
  const seedInputs: string[] = [];
  if (opts.routes && opts.routes.length > 0) {
    seedInputs.push(...opts.routes);
  } else {
    seedInputs.push(`${base.pathname}${base.search}` || '/');
    if (opts.routeTreePath) {
      for (const r of discoverTanStackRoutes(opts.routeTreePath)) {
        if (!r.startsWith('/code-examples')) seedInputs.push(r);
      }
    }
  }

  const queue: Array<{ route: string; depth: number }> = [];
  const queuedOrVisited = new Set<string>();
  const patternCounts = new Map<string, number>();

  const enqueue = async (rawRoute: string, depth: number, isSeed = false) => {
    if (depth > maxDepth) return;
    let route = normalizeSeedRoute(rawRoute, baseOrigin);
    if (/[$:]/.test(route)) {
      if (!opts.resolveParam) return;
      const resolved = await opts.resolveParam(route);
      if (!resolved) return;
      route = normalizeSeedRoute(resolved, baseOrigin);
    }
    if (queuedOrVisited.has(route)) return;
    const pattern = normalizeRoutePattern(route);
    const seenForPattern = patternCounts.get(pattern) ?? 0;
    if (!isSeed && seenForPattern >= maxPerPattern) return;
    queuedOrVisited.add(route);
    patternCounts.set(pattern, seenForPattern + 1);
    queue.push({ route, depth });
  };

  for (const s of seedInputs) {
    await enqueue(s, 0, Boolean(opts.routes && opts.routes.length > 0));
  }

  const routeReports: RouteReport[] = [];
  const contactSheets: string[] = [];
  let sheetPage: Page | undefined;

  try {
    if (wantScreenshots) {
      sheetPage = await pyro.page({ url: 'about:blank' });
    }

    while (queue.length > 0 && routeReports.length < maxRoutes) {
      const { route, depth } = queue.shift()!;
      const routeStart = performance.now();
      const pattern = normalizeRoutePattern(route);
      const findings: Finding[] = [];
      const revealedStates: string[] = [];
      let heading = '';
      let discoveredLinks: string[] = [];
      let screenReaderTranscript = '';
      let liveAnnouncements: string[] = [];
      let contactSheetPath: string | undefined;
      let metrics: LighthouseMetrics | undefined;

      const page = await pyro.page(
        profileName
          ? { as: profileName }
          : { initScripts: [AUDIT_INIT_SCRIPT] },
      );

      try {
        const wantCoverage = checks.includes('perf');
        const covState = wantCoverage ? await startCoverage(page) : { js: false, css: false };

        const targetUrl = `${baseOrigin}${route}`;
        const navRes = await page.run(
          [
            viewport(widths[widths.length - 1], viewportHeight),
            goto(targetUrl, { timeout }),
            idle({ timeout: Math.min(timeout, 10_000) }),
            evaluate('document.querySelector("h1, h2")?.textContent?.replace(/\\s+/g, " ").trim() ?? ""', 'heading'),
            evaluate('location.href', 'landedUrl'),
            evaluate('window.__pyroAudit?.drainProblems() ?? []', 'problems'),
            evaluate('window.__pyroAudit?.collectSameOriginLinks() ?? []', 'links'),
          ],
          { timeout },
        );

        heading = String(navRes.values.heading ?? '').slice(0, 120);
        discoveredLinks = ((navRes.values.links as string[] | undefined) ?? []).map((l) =>
          normalizeSeedRoute(l, baseOrigin),
        );

        // Smoke checks: HTTP >= 400, network failures, runtime/console errors, unexpected redirects.
        if (checks.includes('smoke')) {
          const idleResult = navRes.results[2] as { settled?: boolean } | undefined;
          if (idleResult && idleResult.settled === false) {
            findings.push({
              id: 'smoke-page-not-settled',
              category: 'smoke',
              severity: 'moderate',
              message: `Route did not reach network/timer idle before timeout`,
              route,
            });
          }
          for (const req of navRes.requests) {
            if (req.status !== null && req.status >= 400) {
              findings.push({
                id: 'smoke-http-error',
                category: 'smoke',
                severity: req.status >= 500 ? 'critical' : 'serious',
                message: `HTTP ${req.status} ${req.method} ${req.url}`,
                route,
                details: { status: req.status, method: req.method, url: req.url },
              });
            } else if (req.error) {
              findings.push({
                id: 'smoke-request-failed',
                category: 'smoke',
                severity: 'serious',
                message: `Request failed (${req.error}): ${req.method} ${req.url}`,
                route,
              });
            }
          }
          for (const err of (navRes.values.problems as string[] | undefined) ?? []) {
            findings.push({
              id: 'smoke-runtime-error',
              category: 'smoke',
              severity: 'serious',
              message: err,
              route,
            });
          }
          const landed = String(navRes.values.landedUrl ?? '');
          if (landed) {
            const landedPath = new URL(landed).pathname;
            const expectedPath = route.split('?')[0];
            if (landedPath.replace(/\/$/, '') !== expectedPath.replace(/\/$/, '')) {
              findings.push({
                id: 'smoke-unexpected-redirect',
                category: 'smoke',
                severity: 'info',
                message: `Route redirected from ${expectedPath} to ${landedPath}`,
                route,
              });
            }
          }
        }

        // Responsive layout + optional contact sheet.
        if (checks.includes('layout')) {
          const layoutRes = await auditLayout(page, route, {
            widths,
            viewportHeight,
            ignoreSelectors: opts.ignoreSelectors,
            captureScreenshots: wantScreenshots,
            timeout,
          });
          findings.push(...layoutRes.findings);

          if (wantScreenshots && sheetPage && opts.outDir && layoutRes.shots.length > 0) {
            const png = await captureContactSheet(sheetPage, layoutRes.shots, viewportHeight, timeout);
            if (png) {
              const fileName = `${sanitizeRouteFilename(route)}.png`;
              const fullPath = join(opts.outDir, fileName);
              writeFileSync(fullPath, png);
              contactSheetPath = fullPath;
              contactSheets.push(fullPath);
            }
          }
        }

        // Accessibility audit (AX tree + screen-reader transcript + optional axe-core + keyboard walk).
        if (checks.includes('a11y')) {
          const a11yRes = await auditA11y(page, route, {
            includeAxTree: true,
            includeAxe: true,
            axeSource: opts.axeSource,
            includeKeyboard: true,
            timeout,
          });
          findings.push(...a11yRes.findings);
          screenReaderTranscript = a11yRes.transcript;
          liveAnnouncements = a11yRes.liveAnnouncements;
        }

        // Lighthouse-lite (SEO, Best Practices, Perf + JS/CSS coverage).
        if (checks.includes('seo') || checks.includes('best-practices') || checks.includes('perf')) {
          const coverage = wantCoverage ? await collectCoverage(page, covState) : undefined;
          const lh = await auditLighthouseLite(page, route, navRes.requests, { coverage, timeout });
          for (const f of lh.findings) {
            if (
              (f.category === 'seo' && checks.includes('seo')) ||
              (f.category === 'best-practices' && checks.includes('best-practices')) ||
              (f.category === 'perf' && checks.includes('perf')) ||
              (f.category === 'a11y' && checks.includes('a11y'))
            ) {
              findings.push(f);
            }
          }
          metrics = lh.metrics;
        }

        // Interactive explorer (ARIA + non-ARIA / non-cursor-pointer clickables).
        if (checks.includes('explore')) {
          const explored = await probeInteractives(page, route, baseOrigin, {
            maxClicksPerPage: opts.maxClicksPerPage,
            maxRepeatedSiblings: opts.maxRepeatedSiblings,
            safeMutations: opts.safeMutations,
            widths,
            viewportHeight,
            ignoreSelectors: opts.ignoreSelectors,
            axeSource: opts.axeSource,
            includeAxe: checks.includes('a11y'),
            timeout,
          });
          findings.push(...explored.findings);
          revealedStates.push(...explored.revealedStates);
          for (const r of explored.discoveredRoutes) {
            if (!discoveredLinks.includes(r)) discoveredLinks.push(r);
          }
        }

        // Enqueue newly discovered same-origin routes for BFS crawl.
        for (const link of discoveredLinks) {
          await enqueue(link, depth + 1);
        }
      } catch (err) {
        findings.push({
          id: 'smoke-route-error',
          category: 'smoke',
          severity: 'critical',
          message: err instanceof Error ? err.message : String(err),
          route,
        });
      } finally {
        try {
          page.close();
        } catch {}
      }

      const blocking = findings.some((f) => f.severity === 'critical' || f.severity === 'serious');
      routeReports.push({
        route,
        pattern,
        heading,
        status: blocking ? 'fail' : 'ok',
        findings,
        discoveredLinks,
        revealedStates,
        ...(screenReaderTranscript ? { screenReaderTranscript } : {}),
        liveAnnouncements,
        ...(contactSheetPath ? { contactSheetPath } : {}),
        ...(metrics ? { metrics } : {}),
        durationMs: Math.round(performance.now() - routeStart),
      });
    }
  } finally {
    try {
      sheetPage?.close();
    } catch {}
    try {
      if (ownsBrowser) pyro.close();
    } catch {}
  }

  const allFindings = routeReports.flatMap((r) => r.findings);
  const deduped = deduplicateFindings(allFindings);
  const { countsBySeverity, countsByCategory } = summarizeCounts(deduped);
  const statesExplored = routeReports.reduce((sum, r) => sum + r.revealedStates.length, 0);

  const report: AuditReport = {
    baseUrl: opts.baseUrl,
    startedAt,
    durationMs: Math.round(performance.now() - t0),
    checks,
    routesChecked: routeReports.length,
    statesExplored,
    routes: routeReports,
    findings: allFindings,
    deduplicatedFindings: deduped,
    countsBySeverity,
    countsByCategory,
    artifacts: {
      ...(opts.outDir ? { outDir: opts.outDir } : {}),
      contactSheets,
    },
  };

  if (opts.outDir) {
    const { jsonPath, markdownPath, htmlPath } = writeAuditArtifacts(opts.outDir, report);
    report.artifacts.jsonPath = jsonPath;
    report.artifacts.markdownPath = markdownPath;
    report.artifacts.htmlPath = htmlPath;
  }

  return report;
}
