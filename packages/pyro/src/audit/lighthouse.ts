import { evaluate, type Page, type RunResult } from '../index.js';
import type { CoverageMetrics, Finding, LighthouseLiteOptions, LighthouseMetrics } from './types.js';

type RequestRecord = RunResult['requests'][number];

interface JsCoverageEntry {
  scriptId: string;
  url: string;
  functions: Array<{
    functionName: string;
    ranges: Array<{ startOffset: number; endOffset: number; count: number }>;
    isBlockCoverage?: boolean;
  }>;
}

interface CssRuleUsage {
  styleSheetId: string;
  startOffset: number;
  endOffset: number;
  used: boolean;
}

/**
 * Computes exact JS used vs total bytes for one script using a sweep-line
 * over nested function/block ranges (inner ranges override outer ones).
 */
export function computeScriptCoverageBytes(
  functions: JsCoverageEntry['functions'],
): { totalBytes: number; usedBytes: number } {
  const ranges: Array<{ start: number; end: number; count: number; len: number }> = [];
  let maxEnd = 0;
  for (const fn of functions) {
    for (const r of fn.ranges) {
      if (r.endOffset > r.startOffset) {
        ranges.push({ start: r.startOffset, end: r.endOffset, count: r.count, len: r.endOffset - r.startOffset });
        if (r.endOffset > maxEnd) maxEnd = r.endOffset;
      }
    }
  }
  if (ranges.length === 0 || maxEnd === 0) return { totalBytes: 0, usedBytes: 0 };

  const coords = new Set<number>();
  for (const r of ranges) {
    coords.add(r.start);
    coords.add(r.end);
  }
  const points = [...coords].sort((a, b) => a - b);
  // Sort outer-to-inner so inner blocks overwrite outer counts.
  ranges.sort((a, b) => a.start - b.start || b.len - a.len);

  let totalBytes = 0;
  let usedBytes = 0;
  for (let i = 0; i < points.length - 1; i++) {
    const segStart = points[i];
    const segEnd = points[i + 1];
    const segLen = segEnd - segStart;
    if (segLen <= 0) continue;

    let activeCount = -1;
    for (const r of ranges) {
      if (r.start <= segStart && r.end >= segEnd) {
        activeCount = r.count;
      }
    }
    if (activeCount >= 0) {
      totalBytes += segLen;
      if (activeCount > 0) usedBytes += segLen;
    }
  }
  return { totalBytes, usedBytes };
}

/**
 * Starts native JS precise block coverage and CSS rule usage tracking on `page`.
 * Fails silently if the browser binary lacks coverage support.
 */
export async function startCoverage(page: Page): Promise<{ js: boolean; css: boolean }> {
  let js = false;
  let css = false;
  try {
    await page.send('Profiler.enable');
    await page.send('Profiler.startPreciseCoverage', { callCount: false, detailed: true });
    js = true;
  } catch {
    js = false;
  }
  try {
    await page.send('CSS.enable');
    await page.send('CSS.startRuleUsageTracking');
    css = true;
  } catch {
    css = false;
  }
  return { js, css };
}

/**
 * Stops/collects JS and CSS coverage metrics from `page`.
 */
export async function collectCoverage(
  page: Page,
  active: { js: boolean; css: boolean },
): Promise<CoverageMetrics | undefined> {
  if (!active.js && !active.css) return undefined;
  let jsTotalBytes = 0;
  let jsUsedBytes = 0;
  let cssTotalRules = 0;
  let cssUsedRules = 0;

  if (active.js) {
    try {
      const res = await page.send<{ result?: JsCoverageEntry[] }>('Profiler.takePreciseCoverage');
      for (const script of res?.result ?? []) {
        const { totalBytes, usedBytes } = computeScriptCoverageBytes(script.functions);
        jsTotalBytes += totalBytes;
        jsUsedBytes += usedBytes;
      }
      await page.send('Profiler.stopPreciseCoverage').catch(() => {});
      await page.send('Profiler.disable').catch(() => {});
    } catch {
      // Ignore if page navigated away or closed.
    }
  }

  if (active.css) {
    try {
      const res = await page.send<{ ruleUsage?: CssRuleUsage[] }>('CSS.stopRuleUsageTracking');
      for (const r of res?.ruleUsage ?? []) {
        cssTotalRules++;
        if (r.used) cssUsedRules++;
      }
      await page.send('CSS.disable').catch(() => {});
    } catch {
      // Ignore if page navigated away or closed.
    }
  }

  const jsUnusedBytes = Math.max(0, jsTotalBytes - jsUsedBytes);
  const jsUnusedPct = jsTotalBytes > 0 ? Math.round((jsUnusedBytes / jsTotalBytes) * 100) : 0;
  const cssUnusedPct =
    cssTotalRules > 0 ? Math.round(((cssTotalRules - cssUsedRules) / cssTotalRules) * 100) : 0;

  return {
    jsTotalBytes,
    jsUsedBytes,
    jsUnusedBytes,
    jsUnusedPct,
    cssTotalRules,
    cssUsedRules,
    cssUnusedPct,
  };
}

interface PageDiagnostics {
  title: string;
  metaDesc: string;
  canonical: string;
  robots: string;
  htmlLang: string;
  viewportMeta: string;
  hasDoctype: boolean;
  charset: string;
  badLinks: Array<{ selector: string; text: string }>;
  images: Array<{
    selector: string;
    src: string;
    missingAlt: boolean;
    missingDimensions: boolean;
    oversized: boolean;
    distorted: boolean;
    naturalWidth: number;
    naturalHeight: number;
    renderedWidth: number;
    renderedHeight: number;
  }>;
  smallTapTargets: Array<{ selector: string; width: number; height: number }>;
  renderBlockingScripts: string[];
  domNodes: number;
  maxDomDepth: number;
  isHttps: boolean;
  mixedContentUrls: string[];
}

/**
 * Lighthouse-lite diagnostics: SEO, Best Practices, DOM/asset budgets, and native JS/CSS coverage.
 */
export async function auditLighthouseLite(
  page: Page,
  route: string,
  requests: RequestRecord[],
  opts: LighthouseLiteOptions & { coverage?: CoverageMetrics; timeout?: number } = {},
): Promise<{ findings: Finding[]; metrics: LighthouseMetrics }> {
  const res = await page.run(
    [evaluate('window.__pyroAudit?.collectPageDiagnostics()', 'diag')],
    { timeout: opts.timeout ?? 15_000 },
  );
  const d = res.values.diag as PageDiagnostics | undefined;
  const findings: Finding[] = [];

  if (d) {
    // ---- SEO ----
    if (!d.title) {
      findings.push({
        id: 'seo-missing-title',
        category: 'seo',
        severity: 'moderate',
        message: 'Document has no <title> element',
        route,
      });
    }
    if (!d.metaDesc) {
      findings.push({
        id: 'seo-missing-meta-description',
        category: 'seo',
        severity: 'minor',
        message: 'Document has no <meta name="description">',
        route,
      });
    }
    if (!d.htmlLang) {
      findings.push({
        id: 'seo-missing-html-lang',
        category: 'a11y',
        severity: 'serious',
        message: '<html> element has no lang attribute',
        hint: 'Add e.g. <html lang="en"> for screen readers and search engines',
        route,
      });
    }
    if (!d.viewportMeta) {
      findings.push({
        id: 'seo-missing-viewport',
        category: 'seo',
        severity: 'moderate',
        message: 'Document has no <meta name="viewport"> tag',
        route,
      });
    }
    if (/\bnoindex\b/i.test(d.robots)) {
      findings.push({
        id: 'seo-noindex',
        category: 'seo',
        severity: 'info',
        message: `Document has robots meta "${d.robots}"`,
        route,
      });
    }
    for (const link of d.badLinks) {
      findings.push({
        id: 'seo-generic-link-text',
        category: 'seo',
        severity: 'minor',
        message: `Link has non-descriptive text "${link.text}"`,
        selector: link.selector,
        route,
      });
    }
    if (d.smallTapTargets.length > 0) {
      findings.push({
        id: 'seo-small-tap-targets',
        category: 'seo',
        severity: 'minor',
        message: `${d.smallTapTargets.length} interactive control(s) smaller than 24×24 px on mobile`,
        selector: d.smallTapTargets[0].selector,
        route,
        details: { targets: d.smallTapTargets },
      });
    }

    // ---- Best Practices & Images ----
    if (!d.hasDoctype) {
      findings.push({
        id: 'bp-missing-doctype',
        category: 'best-practices',
        severity: 'moderate',
        message: 'Document is missing a <!doctype html> declaration (quirks mode risk)',
        route,
      });
    }
    if (d.mixedContentUrls.length > 0) {
      findings.push({
        id: 'bp-mixed-content',
        category: 'best-practices',
        severity: 'serious',
        message: `Found ${d.mixedContentUrls.length} insecure http:// subresource(s) on HTTPS page`,
        route,
        details: { urls: d.mixedContentUrls },
      });
    }
    for (const img of d.images) {
      if (img.missingAlt) {
        findings.push({
          id: 'a11y-img-missing-alt',
          category: 'a11y',
          severity: 'serious',
          message: `Visible <img> (${img.src || img.selector}) is missing an alt attribute`,
          selector: img.selector,
          route,
        });
      }
      if (img.missingDimensions) {
        findings.push({
          id: 'perf-img-missing-dimensions',
          category: 'perf',
          severity: 'minor',
          message: `<img> (${img.src || img.selector}) has no explicit width/height attributes (CLS risk)`,
          selector: img.selector,
          route,
        });
      }
      if (img.oversized) {
        findings.push({
          id: 'perf-oversized-image',
          category: 'perf',
          severity: 'minor',
          message: `<img> (${img.src || img.selector}) natural size ${img.naturalWidth}×${img.naturalHeight} is much larger than rendered ${img.renderedWidth}×${img.renderedHeight}`,
          selector: img.selector,
          route,
        });
      }
      if (img.distorted) {
        findings.push({
          id: 'bp-distorted-image',
          category: 'best-practices',
          severity: 'minor',
          message: `<img> (${img.src || img.selector}) aspect ratio is distorted (${img.naturalWidth}×${img.naturalHeight} rendered at ${img.renderedWidth}×${img.renderedHeight})`,
          selector: img.selector,
          route,
        });
      }
    }

    // ---- Performance Budgets ----
    const maxDomNodes = opts.maxDomNodes ?? 1500;
    const maxDomDepth = opts.maxDomDepth ?? 32;
    if (d.domNodes > maxDomNodes) {
      findings.push({
        id: 'perf-large-dom',
        category: 'perf',
        severity: 'moderate',
        message: `DOM has ${d.domNodes} nodes (budget: ${maxDomNodes})`,
        route,
      });
    }
    if (d.maxDomDepth > maxDomDepth) {
      findings.push({
        id: 'perf-deep-dom',
        category: 'perf',
        severity: 'minor',
        message: `DOM depth reaches ${d.maxDomDepth} levels (budget: ${maxDomDepth})`,
        route,
      });
    }
    if (d.renderBlockingScripts.length > 0) {
      findings.push({
        id: 'perf-render-blocking-scripts',
        category: 'perf',
        severity: 'minor',
        message: `${d.renderBlockingScripts.length} render-blocking <script> tag(s) in <head> without async/defer`,
        route,
        details: { scripts: d.renderBlockingScripts },
      });
    }
  }

  const maxRequests = opts.maxRequests ?? 80;
  if (requests.length > maxRequests) {
    findings.push({
      id: 'perf-many-requests',
      category: 'perf',
      severity: 'minor',
      message: `Route sent ${requests.length} requests (budget: ${maxRequests})`,
      route,
    });
  }

  if (opts.coverage) {
    const maxUnusedJsPct = opts.maxUnusedJsPct ?? 75;
    const maxUnusedCssPct = opts.maxUnusedCssPct ?? 85;
    if (opts.coverage.jsTotalBytes > 20_000 && opts.coverage.jsUnusedPct > maxUnusedJsPct) {
      findings.push({
        id: 'perf-unused-js',
        category: 'perf',
        severity: 'minor',
        message: `${opts.coverage.jsUnusedPct}% of executed JS bytes (${opts.coverage.jsUnusedBytes} / ${opts.coverage.jsTotalBytes}) were unused on initial load`,
        route,
      });
    }
    if (opts.coverage.cssTotalRules > 20 && opts.coverage.cssUnusedPct > maxUnusedCssPct) {
      findings.push({
        id: 'perf-unused-css',
        category: 'perf',
        severity: 'minor',
        message: `${opts.coverage.cssUnusedPct}% of CSS rules (${opts.coverage.cssTotalRules - opts.coverage.cssUsedRules} / ${opts.coverage.cssTotalRules}) were unused`,
        route,
      });
    }
  }

  const metrics: LighthouseMetrics = {
    domNodes: d?.domNodes ?? 0,
    maxDomDepth: d?.maxDomDepth ?? 0,
    requestCount: requests.length,
    failedRequests: requests.filter((r) => (r.status !== null && r.status >= 400) || r.error !== null).length,
    ...(opts.coverage ? { coverage: opts.coverage } : {}),
  };

  return { findings, metrics };
}
