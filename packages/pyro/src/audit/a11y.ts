import { existsSync, readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { evaluate, keyboard, type Page } from '../index.js';
import type { A11yOptions, AxNodeLike, Finding } from './types.js';

const INTERACTIVE_AX_ROLES = new Set([
  'button',
  'link',
  'textbox',
  'searchbox',
  'combobox',
  'listbox',
  'checkbox',
  'radio',
  'switch',
  'tab',
  'menuitem',
  'menuitemcheckbox',
  'menuitemradio',
  'slider',
  'spinbutton',
]);

const LANDMARK_AX_ROLES = new Set([
  'main',
  'navigation',
  'banner',
  'contentinfo',
  'complementary',
  'search',
  'region',
  'form',
]);

function axProp(node: AxNodeLike, propName: string): unknown {
  return node.properties?.find((p) => p.name === propName)?.value?.value;
}

/**
 * Formats CDP `Accessibility.getFullAXTree` nodes into a deterministic reading-order
 * screen-reader transcript.
 */
export function formatScreenReaderTranscript(nodes: AxNodeLike[]): string {
  if (nodes.length === 0) return '';
  const byId = new Map(nodes.map((n) => [n.nodeId, n]));
  const lines: string[] = [];

  const walk = (id: string, depth: number) => {
    const node = byId.get(id);
    if (!node) return;
    let nextDepth = depth;
    const role = node.role?.value ?? '';
    const name = (node.name?.value ?? '').trim();

    if (!node.ignored && role !== 'StaticText' && role !== 'none' && role !== 'InlineTextBox') {
      const states: string[] = [];
      const level = axProp(node, 'level');
      if (role === 'heading' && typeof level === 'number') states.push(`level=${level}`);
      if (axProp(node, 'required') === true) states.push('required');
      if (axProp(node, 'disabled') === true) states.push('disabled');
      const expanded = axProp(node, 'expanded');
      if (typeof expanded === 'boolean') states.push(expanded ? 'expanded' : 'collapsed');
      const checked = axProp(node, 'checked');
      if (checked === 'true' || checked === true) states.push('checked');
      else if (checked === 'mixed') states.push('mixed');
      if (axProp(node, 'invalid') === 'true' || axProp(node, 'invalid') === true) states.push('invalid');

      const isGenericEmpty = (role === 'generic' || role === 'paragraph') && !name && states.length === 0;
      if (!isGenericEmpty) {
        const indent = '  '.repeat(depth);
        const stateStr = states.length ? ` [${states.join(', ')}]` : '';
        const nameStr = name ? ` "${name}"` : '';
        lines.push(`${indent}${role}${nameStr}${stateStr}`);
        nextDepth = depth + 1;
      }
    } else if (!node.ignored && role === 'StaticText' && name) {
      // Include standalone StaticText only if parent isn't already repeating the exact name.
      const parent = node.parentId ? byId.get(node.parentId) : undefined;
      const parentName = (parent?.name?.value ?? '').trim();
      if (!parentName || (parent?.role?.value === 'generic' || parent?.role?.value === 'paragraph')) {
        lines.push(`${'  '.repeat(depth)}text "${name}"`);
      }
    }

    for (const childId of node.childIds ?? []) {
      walk(childId, nextDepth);
    }
  };

  walk(nodes[0].nodeId, 0);
  return lines.join('\n');
}

/**
 * Audits the page's CDP Accessibility tree (`Accessibility.getFullAXTree`):
 * landmarks, heading hierarchy, unnamed interactive controls, and produces a
 * reading-order screen-reader transcript.
 */
export async function auditAxTree(
  page: Page,
  route: string,
  opts: { state?: string; requireMainLandmark?: boolean } = {},
): Promise<{ findings: Finding[]; transcript: string }> {
  let nodes: AxNodeLike[] = [];
  try {
    const res = await page.send<{ nodes?: AxNodeLike[] }>('Accessibility.getFullAXTree', {});
    nodes = res?.nodes ?? [];
  } catch {
    return { findings: [], transcript: '' };
  }

  const transcript = formatScreenReaderTranscript(nodes);
  const findings: Finding[] = [];
  const active = nodes.filter((n) => !n.ignored);

  const landmarks = active.filter((n) => LANDMARK_AX_ROLES.has(n.role?.value ?? ''));
  const hasMain = landmarks.some((n) => n.role?.value === 'main');
  if ((opts.requireMainLandmark ?? true) && !hasMain && !opts.state) {
    findings.push({
      id: 'a11y-missing-main-landmark',
      category: 'a11y',
      severity: 'moderate',
      message: 'Page has no <main> / role="main" landmark in the accessibility tree',
      hint: 'Wrap primary page content in a <main> landmark for screen-reader navigation',
      route,
      state: opts.state,
    });
  }

  // Duplicate landmarks of the same role without distinguishing labels.
  const landmarkCounts = new Map<string, number>();
  for (const lm of landmarks) {
    const role = lm.role?.value ?? '';
    const name = (lm.name?.value ?? '').trim();
    if (!name) {
      landmarkCounts.set(role, (landmarkCounts.get(role) ?? 0) + 1);
    }
  }
  for (const [role, count] of landmarkCounts) {
    if (count > 1) {
      findings.push({
        id: 'a11y-duplicate-unlabeled-landmark',
        category: 'a11y',
        severity: 'moderate',
        message: `Found ${count} unlabeled "${role}" landmarks`,
        hint: `Add unique aria-label attributes when multiple <${role === 'navigation' ? 'nav' : role}> landmarks exist`,
        route,
        state: opts.state,
      });
    }
  }

  // Heading hierarchy & multiple h1s.
  const headings = active
    .filter((n) => n.role?.value === 'heading')
    .map((n) => ({
      level: Number(axProp(n, 'level') ?? 0),
      name: (n.name?.value ?? '').trim(),
    }))
    .filter((h) => h.level >= 1 && h.level <= 6);

  const h1Count = headings.filter((h) => h.level === 1).length;
  if (h1Count > 1 && !opts.state) {
    findings.push({
      id: 'a11y-multiple-h1',
      category: 'a11y',
      severity: 'minor',
      message: `Page exposes ${h1Count} level-1 headings`,
      hint: 'Use a single <h1> for the primary page title',
      route,
      state: opts.state,
    });
  }

  let prevLevel = 0;
  for (const h of headings) {
    if (prevLevel > 0 && h.level > prevLevel + 1) {
      findings.push({
        id: 'a11y-skipped-heading-level',
        category: 'a11y',
        severity: 'moderate',
        message: `Heading level jumped from h${prevLevel} to h${h.level} ("${h.name || 'untitled'}")`,
        hint: `Avoid skipping heading levels (use h${prevLevel + 1} instead of h${h.level})`,
        route,
        state: opts.state,
      });
    }
    prevLevel = h.level;
  }

  // Interactive controls with empty accessible name.
  for (const node of active) {
    const role = node.role?.value ?? '';
    if (!INTERACTIVE_AX_ROLES.has(role)) continue;
    const name = (node.name?.value ?? '').trim();
    if (!name) {
      findings.push({
        id: 'a11y-unnamed-control',
        category: 'a11y',
        severity: 'serious',
        message: `Interactive ${role} has an empty accessible name`,
        hint: 'Add visible text, aria-label, aria-labelledby, or an img alt inside the control',
        route,
        state: opts.state,
        details: { role, backendDOMNodeId: node.backendDOMNodeId },
      });
    }
  }

  return { findings, transcript };
}

function resolveAxeSource(explicit?: string): string | null {
  if (explicit) return explicit;
  const starts = [process.cwd(), dirname(fileURLToPath(import.meta.url))];
  for (const start of starts) {
    let dir = resolve(start);
    for (;;) {
      const candidate = join(dir, 'node_modules', 'axe-core', 'axe.min.js');
      if (existsSync(candidate)) {
        try {
          return readFileSync(candidate, 'utf8');
        } catch {
          return null;
        }
      }
      const parent = dirname(dir);
      if (parent === dir) break;
      dir = parent;
    }
  }
  return null;
}

/**
 * Runs `axe-core` WCAG rules in the page when `axe-core` is installed (or `opts.axeSource` is provided).
 */
export async function auditAxe(
  page: Page,
  route: string,
  opts: A11yOptions & { state?: string } = {},
): Promise<Finding[]> {
  if (opts.includeAxe === false) return [];
  const source = resolveAxeSource(opts.axeSource);
  if (!source) {
    return [
      {
        id: 'a11y-axe-not-installed',
        category: 'a11y',
        severity: 'info',
        message: 'axe-core package not found; skipped axe-core WCAG rules (native AX-tree and keyboard checks still ran)',
        hint: 'Install `axe-core` as a devDependency to enable full WCAG 2.1/2.2 rule scanning',
        route,
        state: opts.state,
      },
    ];
  }

  const tags = opts.axeTags ?? ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa'];
  const timeout = opts.timeout ?? 25_000;
  try {
    const { values } = await page.run(
      [
        evaluate(`if (!window.axe) { (0, eval)(${JSON.stringify(source)}); }`),
        evaluate(
          `window.axe.run(document, { runOnly: { type: 'tag', values: ${JSON.stringify(tags)} } })`,
          'audit',
        ),
      ],
      { timeout },
    );

    const result = values.audit as {
      violations?: Array<{
        id: string;
        impact?: string;
        help: string;
        helpUrl: string;
        nodes: Array<{ target: string[]; html: string }>;
      }>;
    };

    const findings: Finding[] = [];
    for (const v of result?.violations ?? []) {
      const impact = v.impact === 'critical' || v.impact === 'serious' || v.impact === 'moderate' || v.impact === 'minor'
        ? v.impact
        : 'moderate';
      const firstNode = v.nodes[0];
      findings.push({
        id: `axe-${v.id}`,
        category: 'a11y',
        severity: impact,
        message: `${v.help} (${v.nodes.length} element${v.nodes.length === 1 ? '' : 's'})`,
        selector: firstNode?.target.join(' '),
        html: firstNode?.html.slice(0, 200),
        helpUrl: v.helpUrl,
        route,
        state: opts.state,
        details: {
          nodes: v.nodes.slice(0, 5).map((n) => ({ target: n.target.join(' '), html: n.html.slice(0, 200) })),
        },
      });
    }
    return findings;
  } catch (error) {
    return [
      {
        id: 'a11y-axe-error',
        category: 'a11y',
        severity: 'info',
        message: `axe-core scan failed: ${error instanceof Error ? error.message : String(error)}`,
        route,
        state: opts.state,
      },
    ];
  }
}

/**
 * Tab-walks the current page to detect keyboard traps and missing visible focus indicators.
 */
export async function auditKeyboard(
  page: Page,
  route: string,
  opts: { maxTabs?: number; timeout?: number; state?: string } = {},
): Promise<Finding[]> {
  const maxTabs = opts.maxTabs ?? 25;
  const timeout = opts.timeout ?? 15_000;
  const findings: Finding[] = [];
  const visited = new Set<string>();
  const missingFocus = new Set<string>();
  let previousSelector = '';
  let stuckCount = 0;

  // Reset focus to document body before walking.
  await page.run([evaluate('document.activeElement?.blur?.()')], { timeout }).catch(() => {});

  for (let i = 0; i < maxTabs; i++) {
    const res = await page.run(
      [
        keyboard.press('Tab'),
        evaluate('window.__pyroAudit?.inspectActiveElement() ?? { selector: "body", hasFocusIndicator: true }', 'focus'),
      ],
      { timeout },
    );
    const info = res.values.focus as
      | { selector: string; hasFocusIndicator: boolean; outline: string; boxShadow: string; tag?: string; text?: string }
      | undefined;
    if (!info || info.selector === 'body') break;

    if (info.selector === previousSelector) {
      stuckCount++;
      if (stuckCount >= 2) {
        findings.push({
          id: 'a11y-keyboard-trap',
          category: 'a11y',
          severity: 'critical',
          message: `Potential keyboard trap: Tab remained stuck on ${info.selector}`,
          selector: info.selector,
          route,
          state: opts.state,
        });
        break;
      }
    } else {
      stuckCount = 0;
    }

    if (!info.hasFocusIndicator && !missingFocus.has(info.selector)) {
      missingFocus.add(info.selector);
      findings.push({
        id: 'a11y-missing-focus-indicator',
        category: 'a11y',
        severity: 'moderate',
        message: `Focused element ${info.selector}${info.text ? ` ("${info.text}")` : ''} has no visible outline or box-shadow`,
        hint: 'Add a visible :focus-visible outline or ring (>= 3:1 contrast)',
        selector: info.selector,
        route,
        state: opts.state,
      });
    }

    if (visited.has(info.selector)) break; // Wrapped around the tab ring cleanly.
    visited.add(info.selector);
    previousSelector = info.selector;
  }

  return findings;
}

/**
 * Combined accessibility audit: native AX tree + screen-reader transcript + optional axe-core + keyboard walk.
 */
export async function auditA11y(
  page: Page,
  route: string,
  opts: A11yOptions & { state?: string } = {},
): Promise<{ findings: Finding[]; transcript: string; liveAnnouncements: string[] }> {
  const findings: Finding[] = [];
  let transcript = '';

  if (opts.includeAxTree !== false) {
    const ax = await auditAxTree(page, route, { state: opts.state });
    findings.push(...ax.findings);
    transcript = ax.transcript;
  }

  const axeFindings = await auditAxe(page, route, opts);
  findings.push(...axeFindings);

  if (opts.includeKeyboard) {
    const kbFindings = await auditKeyboard(page, route, {
      maxTabs: opts.maxTabs,
      timeout: opts.timeout,
      state: opts.state,
    });
    findings.push(...kbFindings);
  }

  const liveRes = await page
    .run([evaluate('window.__pyroAudit?.drainAnnouncements() ?? []', 'live')], { timeout: opts.timeout ?? 10_000 })
    .catch(() => undefined);
  const liveAnnouncements = (liveRes?.values?.live as string[] | undefined) ?? [];

  return { findings, transcript, liveAnnouncements };
}
