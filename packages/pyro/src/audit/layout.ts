import { evaluate, viewport, type Page } from '../index.js';
import { layoutHints } from './page-script.js';
import type { Finding, LayoutOptions } from './types.js';

export const DEFAULT_LAYOUT_WIDTHS = [375, 1024, 1440];
export const DEFAULT_LAYOUT_HEIGHT = 900;

export interface LayoutAuditResult {
  findings: Finding[];
  shots: Array<{ width: number; base64: string }>;
}

function classifyLayoutFault(fault: string): { id: string; severity: Finding['severity'] } {
  if (fault.startsWith('a table is cut off')) return { id: 'layout-table-clipped', severity: 'serious' };
  if (fault.startsWith('a table needs sideways scrolling')) return { id: 'layout-table-overflow', severity: 'moderate' };
  if (fault.includes('is cut off (')) return { id: 'layout-text-clipped', severity: 'moderate' };
  if (fault.startsWith("the dialog's content is wider")) return { id: 'layout-dialog-overflow', severity: 'serious' };
  if (fault.startsWith('the page scrolls sideways')) return { id: 'layout-horizontal-scroll', severity: 'serious' };
  if (fault.startsWith('the page has no heading')) return { id: 'layout-missing-h1', severity: 'moderate' };
  return { id: 'layout-fault', severity: 'moderate' };
}

/**
 * Measures layout across viewports (or the current viewport if `widths` is empty)
 * and optionally captures base64 PNG screenshots at each width.
 */
export async function auditLayout(
  page: Page,
  route: string,
  opts: LayoutOptions & { captureScreenshots?: boolean; state?: string } = {},
): Promise<LayoutAuditResult> {
  const widths = opts.widths && opts.widths.length > 0 ? opts.widths : [1440];
  const height = opts.viewportHeight ?? DEFAULT_LAYOUT_HEIGHT;
  const timeout = opts.timeout ?? 20_000;
  const measureArgs = JSON.stringify({
    ignoreSelectors: opts.ignoreSelectors,
    appRootSelector: opts.appRootSelector,
    requireHeading: opts.requireHeading ?? true,
  });

  const shots: Array<{ width: number; base64: string }> = [];
  const merged = new Map<string, { text: string; widths: number[] }>();

  for (const width of widths) {
    const res = await page.run(
      [
        viewport(width, height, { settle: true }),
        evaluate(`window.__pyroAudit?.measureLayout(${measureArgs}) ?? []`, 'faults'),
      ],
      { timeout },
    );

    const faults = (res.values.faults as string[] | undefined) ?? [];
    for (const text of faults) {
      const key = text.replaceAll(/\d+/g, '#');
      const entry = merged.get(key) ?? { text, widths: [] };
      entry.widths.push(width);
      merged.set(key, entry);
    }

    if (opts.captureScreenshots) {
      try {
        const shot = await page.send<{ data?: string }>('Page.captureScreenshot', { format: 'png' });
        if (shot?.data) shots.push({ width, base64: shot.data });
      } catch {
        // Pyro binary may be built without the `render` feature; skip screenshots gracefully.
      }
    }
  }

  const allTexts = [...merged.values()].map((m) => m.text);
  const hints = layoutHints(allTexts);

  const findings: Finding[] = [];
  for (const entry of merged.values()) {
    const { id, severity } = classifyLayoutFault(entry.text);
    const matchingHint = hints.find((h) => {
      if (entry.text.includes('(column header,')) return h.includes('table columns');
      if (entry.text.includes('(picked option of a Select,')) return h.includes('Select');
      return false;
    });
    findings.push({
      id,
      category: 'layout',
      severity,
      message: `Layout at ${entry.widths.join(', ')} px: ${entry.text}`,
      hint: matchingHint,
      route,
      state: opts.state,
      viewport: entry.widths[0],
      details: { widths: entry.widths },
    });
  }

  return { findings, shots };
}

/**
 * Stitches multi-viewport base64 PNG screenshots side-by-side into a single PNG Buffer
 * using a helper `Page`. Returns `null` if screenshot capture is unsupported.
 */
export async function captureContactSheet(
  sheetPage: Page,
  shots: Array<{ width: number; base64: string }>,
  height = DEFAULT_LAYOUT_HEIGHT,
  timeout = 20_000,
): Promise<Buffer | null> {
  if (shots.length === 0) return null;
  const gap = 16;
  const sheetWidth = shots.reduce((sum, s) => sum + s.width, 0) + gap * (shots.length + 1);
  const images = shots
    .map((s) => `<img src="data:image/png;base64,${s.base64}" width="${s.width}" height="${height}">`)
    .join('');
  const bodyCss = `margin:0;padding:${gap}px;display:flex;gap:${gap}px;background:#888`;

  try {
    await sheetPage.run(
      [
        viewport(sheetWidth, height + gap * 2),
        evaluate(
          `(async () => {
            document.body.style.cssText = ${JSON.stringify(bodyCss)};
            document.body.innerHTML = ${JSON.stringify(images)};
            await Promise.all([...document.images].map((img) => img.decode().catch(() => undefined)));
          })()`,
        ),
      ],
      { timeout },
    );
    const { data } = await sheetPage.send<{ data?: string }>('Page.captureScreenshot', { format: 'png' });
    return data ? Buffer.from(data, 'base64') : null;
  } catch {
    return null;
  }
}
