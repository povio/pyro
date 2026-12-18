import { readFileSync } from 'node:fs';
import { evaluate, idle, keyboard, mock, unmock, type Page } from '../index.js';
import { auditA11y } from './a11y.js';
import { auditLayout } from './layout.js';
import type {
  ExploreOptions,
  Finding,
  InteractiveCandidate,
  UiStateDiff,
  UiStateSnapshot,
} from './types.js';

const UUID_SEGMENT = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const NUMERIC_SEGMENT = /^\d+$/;
const LONG_HEX_OR_HASH = /^(?=.*\d)[a-z0-9_-]{16,}$/i;

/**
 * Normalizes dynamic path segments (numeric IDs, UUIDs, long tokens) to `:id`
 * so crawlers don't visit thousands of identical detail routes.
 */
export function normalizeRoutePattern(routeOrPath: string): string {
  const qIdx = routeOrPath.indexOf('?');
  const pathOnly = qIdx >= 0 ? routeOrPath.slice(0, qIdx) : routeOrPath;
  const queryRaw = qIdx >= 0 ? routeOrPath.slice(qIdx + 1) : '';

  const normalizeSeg = (seg: string) => {
    if (!seg) return seg;
    if (UUID_SEGMENT.test(seg) || NUMERIC_SEGMENT.test(seg) || LONG_HEX_OR_HASH.test(seg)) {
      return ':id';
    }
    if (seg.startsWith('$')) return `:${seg.slice(1)}`;
    return seg;
  };

  const parts = pathOnly.split('/').map(normalizeSeg);
  const normalizedPath = parts.join('/') || '/';

  if (!queryRaw) return normalizedPath;
  const params = new URLSearchParams(queryRaw);
  const entries = [...params.entries()]
    .map(([k, v]) => [k, normalizeSeg(v)] as const)
    .sort(([a], [b]) => a.localeCompare(b));
  if (entries.length === 0) return normalizedPath;
  const queryStr = entries.map(([k, v]) => `${k}=${v}`).join('&');
  return `${normalizedPath}?${queryStr}`;
}

/**
 * Optional route discovery helper for TanStack Router (`apps/fe/src/routeTree.gen.ts`).
 */
export function discoverTanStackRoutes(routeTreePath: string): string[] {
  const src = readFileSync(routeTreePath, 'utf8');
  const block = /interface FileRoutesByTo \{([\s\S]*?)\n\}/.exec(src)?.[1] ?? '';
  return [...block.matchAll(/'([^']+)':/g)].map((m) => m[1]);
}

function isMutatingMethod(method: string): boolean {
  const m = method.toUpperCase();
  return m === 'POST' || m === 'PUT' || m === 'PATCH' || m === 'DELETE';
}

/**
 * Probes interactive elements (both ARIA and non-ARIA / non-cursor-pointer clickables)
 * on the currently loaded page, audits revealed overlays/panels, and returns
 * interactivity cross-check findings + newly discovered same-origin routes.
 */
export async function probeInteractives(
  page: Page,
  route: string,
  baseOrigin: string,
  opts: ExploreOptions & {
    widths?: number[];
    viewportHeight?: number;
    ignoreSelectors?: string[];
    axeSource?: string;
    includeAxe?: boolean;
  } = {},
): Promise<{ findings: Finding[]; discoveredRoutes: string[]; revealedStates: string[] }> {
  const timeout = opts.timeout ?? 15_000;
  const maxClicks = opts.maxClicksPerPage ?? 15;
  const safeMutations = opts.safeMutations ?? true;
  const checksAfterReveal = opts.checksAfterReveal ?? ['smoke', 'layout', 'a11y'];

  const findings: Finding[] = [];
  const discoveredRoutes = new Set<string>();
  const revealedStates: string[] = [];

  if (safeMutations) {
    // Stub mutating network requests during safe exploration so probing unknown buttons never destroys data.
    await page
      .run([
        mock(/.*/, { method: 'POST', status: 200, json: { ok: true, blockedByPyroAudit: true } }),
        mock(/.*/, { method: 'PUT', status: 200, json: { ok: true, blockedByPyroAudit: true } }),
        mock(/.*/, { method: 'PATCH', status: 200, json: { ok: true, blockedByPyroAudit: true } }),
        mock(/.*/, { method: 'DELETE', status: 200, json: { ok: true, blockedByPyroAudit: true } }),
      ])
      .catch(() => {});
  }

  try {
    const discoverRes = await page.run(
      [
        evaluate(
          `window.__pyroAudit?.discoverInteractives(${JSON.stringify({
            maxRepeatedSiblings: opts.maxRepeatedSiblings ?? 2,
            ...(opts.destructivePattern ? { destructiveRegexSource: opts.destructivePattern.source } : {}),
          })}) ?? []`,
          'candidates',
        ),
      ],
      { timeout },
    );
    const candidates = (discoverRes.values.candidates as InteractiveCandidate[] | undefined) ?? [];

    let clicks = 0;
    const auditedStates = new Set<string>();

    for (const c of candidates) {
      if (clicks >= maxClicks) break;
      if (c.disabled) continue;
      if (safeMutations && c.isDestructive) continue;

      // For normal <a href> links (excluding #/javascript:), record same-origin route for BFS crawl instead of navigating away mid-probe.
      if (
        c.tag === 'a' &&
        c.href &&
        !c.href.startsWith('#') &&
        !c.href.startsWith('javascript:') &&
        !c.hasClickHandler
      ) {
        try {
          const u = new URL(c.href, `${baseOrigin}${route}`);
          if (u.origin === baseOrigin) {
            discoveredRoutes.add(`${u.pathname}${u.search}`);
          }
        } catch {}
        continue;
      }

      // Skip text/select form inputs during general click probing.
      if (c.tag === 'input' || c.tag === 'textarea' || c.tag === 'select') continue;

      const visibleRes = await page
        .run([evaluate(`window.__pyroAudit?.isVisibleSelector(${JSON.stringify(c.selector)}) ?? false`, 'vis')], {
          timeout,
        })
        .catch(() => undefined);
      if (!visibleRes?.values?.vis) continue;

      clicks++;
      const beforeRes = await page.run(
        [
          evaluate('window.__pyroAudit?.drainProblems() ?? []'),
          evaluate('window.__pyroAudit?.snapshotUiState()', 'before'),
        ],
        { timeout },
      );
      const before = beforeRes.values.before as UiStateSnapshot | undefined;
      if (!before) continue;

      const clickRes = await page.run(
        [
          evaluate(`window.__pyroAudit?.clickSelector(${JSON.stringify(c.selector)}) ?? false`, 'clicked'),
          idle({ timeout: 2500 }),
          evaluate(
            `window.__pyroAudit?.diffUiState(${JSON.stringify(before)})`,
            'diff',
          ),
          evaluate('window.__pyroAudit?.drainProblems() ?? []', 'problems'),
        ],
        { timeout },
      );

      if (!clickRes.values.clicked) continue;

      const diff = clickRes.values.diff as (UiStateDiff & { after?: UiStateSnapshot }) | undefined;
      const runtimeProblems = (clickRes.values.problems as string[] | undefined) ?? [];
      const mutatingNetworkActivity = clickRes.requests.some((r) => isMutatingMethod(r.method));
      const anyNetworkActivity = clickRes.requests.length > 0;
      const somethingHappened = Boolean(diff?.changed) || anyNetworkActivity;

      for (const err of runtimeProblems) {
        findings.push({
          id: 'smoke-click-runtime-error',
          category: 'smoke',
          severity: 'serious',
          message: `Clicking ${c.selector}${c.name ? ` ("${c.name}")` : ''} triggered ${err}`,
          selector: c.selector,
          route,
        });
      }
      for (const req of clickRes.requests) {
        if (req.status !== null && req.status >= 400) {
          findings.push({
            id: 'smoke-click-http-error',
            category: 'smoke',
            severity: 'serious',
            message: `Clicking ${c.selector} caused HTTP ${req.status} ${req.url}`,
            selector: c.selector,
            route,
          });
        }
      }

      // ---- Interactivity Cross-Checks ----
      const isEffectivelyClickable = c.hasClickHandler || somethingHappened;

      if (isEffectivelyClickable && !c.hasSemanticRole) {
        findings.push({
          id: 'clickable-non-semantic',
          category: 'a11y',
          severity: 'serious',
          message: `Non-semantic <${c.tag}> (${c.selector}${c.text ? `, "${c.text}"` : ''}) handles clicks or changes UI without an interactive role${c.focusable ? '' : ' or keyboard focusability'}`,
          hint: 'Use a native <button> / <a href> or add role="button" + tabindex="0" + Enter/Space handler',
          selector: c.selector,
          route,
        });
      }

      if (isEffectivelyClickable && c.tag !== 'button' && c.tag !== 'a' && c.cursor !== 'pointer') {
        findings.push({
          id: 'clickable-missing-cursor',
          category: 'interactivity',
          severity: 'moderate',
          message: `Interactive <${c.tag}> (${c.selector}${c.text ? `, "${c.text}"` : ''}) has no cursor: pointer affordance (cursor is "${c.cursor}")`,
          hint: 'Add cursor: pointer (or use a native <button>/<a href>) so users recognize it is clickable',
          selector: c.selector,
          route,
        });
      }

      let isSameRouteLink = false;
      if (c.tag === 'a' && c.href) {
        try {
          const target = new URL(c.href, `${baseOrigin}${route}`);
          const current = new URL(`${baseOrigin}${route}`);
          isSameRouteLink =
            target.origin === current.origin &&
            `${target.pathname}${target.search}` === `${current.pathname}${current.search}`;
        } catch {}
      }

      if (
        !somethingHappened &&
        !mutatingNetworkActivity &&
        !isSameRouteLink &&
        (c.tag === 'button' || c.role === 'button' || c.cursor === 'pointer')
      ) {
        findings.push({
          id: 'dead-clickable',
          category: 'interactivity',
          severity: 'minor',
          message: `Clicking ${c.selector}${c.name ? ` ("${c.name}")` : ''} produced no DOM, URL, focus, or network change`,
          hint: 'Verify the handler is wired up and not a dead control or misplaced cursor: pointer',
          selector: c.selector,
          route,
        });
      }

      // ---- Audit newly revealed UI / overlays (ARIA or non-ARIA) ----
      if (diff?.newOverlays && diff.newOverlays.length > 0) {
        for (const ov of diff.newOverlays) {
          if (!ov.isAriaOverlay) {
            findings.push({
              id: 'overlay-missing-semantics',
              category: 'a11y',
              severity: 'moderate',
              message: `Opened overlay ${ov.selector} has no ARIA dialog/menu/listbox role (role="${ov.role}")`,
              hint: 'Add role="dialog" (or menu/listbox) and aria-modal="true" / aria-labelledby, and move focus inside',
              selector: ov.selector,
              route,
              state: diff.stateLabel,
            });
          }
        }
      }

      if (diff?.urlChanged) {
        try {
          const u = new URL(diff.toUrl);
          if (u.origin === baseOrigin) {
            discoveredRoutes.add(`${u.pathname}${u.search}`);
          }
        } catch {}
        // Navigate back to continue probing the current route.
        await page
          .run(
            [
              evaluate(`history.back();`),
              idle({ timeout: 2500 }),
            ],
            { timeout },
          )
          .catch(() => {});
        continue;
      }

      if (diff?.changed && diff.stateLabel && !auditedStates.has(diff.stateLabel)) {
        auditedStates.add(diff.stateLabel);
        revealedStates.push(diff.stateLabel);

        if (checksAfterReveal.includes('layout')) {
          const layoutRes = await auditLayout(page, route, {
            widths: opts.widths && opts.widths.length > 0 ? [opts.widths[0], opts.widths[opts.widths.length - 1]] : [1440],
            viewportHeight: opts.viewportHeight,
            ignoreSelectors: opts.ignoreSelectors,
            requireHeading: false,
            captureScreenshots: false,
            state: diff.stateLabel,
            timeout,
          });
          findings.push(...layoutRes.findings);
        }

        if (checksAfterReveal.includes('a11y')) {
          const a11yRes = await auditA11y(page, route, {
            includeAxTree: true,
            includeAxe: opts.includeAxe,
            axeSource: opts.axeSource,
            includeKeyboard: false,
            state: diff.stateLabel,
            timeout,
          });
          findings.push(...a11yRes.findings);
        }

        // Try closing revealed overlay with Escape, or clicking trigger again to toggle closed.
        if (diff.newOverlays.length > 0) {
          await page.run([keyboard.press('Escape', { settle: true })], { timeout }).catch(() => {});
          const stillOpen = await page
            .run([evaluate(`window.__pyroAudit?.isVisibleSelector(${JSON.stringify(diff.newOverlays[0].selector)}) ?? false`, 'open')], { timeout })
            .catch(() => undefined);
          if (stillOpen?.values?.open) {
            await page.run([evaluate(`window.__pyroAudit?.clickSelector(${JSON.stringify(c.selector)})`)], { timeout }).catch(() => {});
          }
        }
      }
    }
  } finally {
    if (safeMutations) {
      await page.run([unmock()]).catch(() => {});
    }
  }

  return {
    findings,
    discoveredRoutes: [...discoveredRoutes],
    revealedStates,
  };
}
