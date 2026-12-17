import { mkdirSync, writeFileSync } from 'node:fs';
import { basename, join } from 'node:path';
import type { AuditReport, Category, Finding, Severity } from './types.js';

const SEVERITY_ORDER: Severity[] = ['critical', 'serious', 'moderate', 'minor', 'info'];

export function severityRank(s: Severity): number {
  const idx = SEVERITY_ORDER.indexOf(s);
  return idx === -1 ? 99 : idx;
}

/**
 * Collapses identical findings across multiple routes into one entry while preserving
 * all affected routes in `details.routes`.
 */
export function deduplicateFindings(findings: Finding[]): Finding[] {
  const map = new Map<string, { finding: Finding; routes: Set<string>; states: Set<string> }>();
  for (const f of findings) {
    const key = `${f.id}::${f.category}::${f.severity}::${f.selector ?? ''}::${f.message}`;
    const existing = map.get(key);
    if (!existing) {
      map.set(key, {
        finding: { ...f },
        routes: new Set([f.route]),
        states: new Set(f.state ? [f.state] : []),
      });
    } else {
      existing.routes.add(f.route);
      if (f.state) existing.states.add(f.state);
    }
  }

  return [...map.values()]
    .map(({ finding, routes, states }) => ({
      ...finding,
      details: {
        ...finding.details,
        routes: [...routes],
        ...(states.size > 0 ? { states: [...states] } : {}),
      },
    }))
    .sort((a, b) => severityRank(a.severity) - severityRank(b.severity) || a.id.localeCompare(b.id));
}

export function summarizeCounts(findings: Finding[]): {
  countsBySeverity: Record<Severity, number>;
  countsByCategory: Record<Category, number>;
} {
  const countsBySeverity: Record<Severity, number> = {
    critical: 0,
    serious: 0,
    moderate: 0,
    minor: 0,
    info: 0,
  };
  const countsByCategory: Record<Category, number> = {
    smoke: 0,
    layout: 0,
    a11y: 0,
    interactivity: 0,
    seo: 0,
    'best-practices': 0,
    perf: 0,
  };
  for (const f of findings) {
    countsBySeverity[f.severity]++;
    countsByCategory[f.category]++;
  }
  return { countsBySeverity, countsByCategory };
}

export function formatTerminalReport(report: AuditReport): string {
  const lines: string[] = [];
  lines.push(`Pyro Audit: ${report.baseUrl}`);
  lines.push(
    `Checks: ${report.checks.join(', ')} | Routes: ${report.routesChecked} | States explored: ${report.statesExplored} | Duration: ${report.durationMs} ms`,
  );
  lines.push('');

  for (const r of report.routes) {
    const badge = r.status === 'ok' ? 'ok  ' : 'FAIL';
    const counts = `${r.findings.length} finding(s)`;
    const states = r.revealedStates.length ? ` (+${r.revealedStates.length} state(s))` : '';
    const sheet = r.contactSheetPath ? ` [${r.contactSheetPath}]` : '';
    lines.push(`${badge} ${r.route.padEnd(28)} ${r.heading.slice(0, 30).padEnd(32)} ${counts}${states}${sheet}`);
  }

  lines.push('');
  const s = report.countsBySeverity;
  lines.push(
    `Summary (deduplicated ${report.deduplicatedFindings.length} / total ${report.findings.length}): ` +
      `${s.critical} critical, ${s.serious} serious, ${s.moderate} moderate, ${s.minor} minor, ${s.info} info`,
  );

  for (const f of report.deduplicatedFindings) {
    const routes = (f.details?.routes as string[] | undefined) ?? [f.route];
    const where = routes.length > 2 ? `${routes.slice(0, 2).join(', ')} (+${routes.length - 2} more)` : routes.join(', ');
    lines.push(`  [${f.severity.toUpperCase()}] (${f.category}/${f.id}) ${f.message} — ${where}`);
    if (f.hint) lines.push(`     hint: ${f.hint}`);
  }

  return lines.join('\n');
}

export function formatMarkdownReport(report: AuditReport): string {
  const s = report.countsBySeverity;
  const lines: string[] = [
    '# Pyro Audit Report',
    '',
    `- **Target:** ${report.baseUrl}`,
    `- **Started:** ${report.startedAt}`,
    `- **Duration:** ${report.durationMs} ms`,
    `- **Checks:** ${report.checks.join(', ')}`,
    `- **Routes checked:** ${report.routesChecked}`,
    `- **Interactive states explored:** ${report.statesExplored}`,
    `- **Findings (deduplicated / total):** ${report.deduplicatedFindings.length} / ${report.findings.length} (${s.critical} critical, ${s.serious} serious, ${s.moderate} moderate, ${s.minor} minor, ${s.info} info)`,
    '',
    '## Routes',
    '',
    '| Status | Route | Heading | Findings | Revealed States | Duration |',
    '|---|---|---|---|---|---|',
  ];

  for (const r of report.routes) {
    lines.push(
      `| ${r.status.toUpperCase()} | \`${r.route}\` | ${r.heading.replace(/\|/g, '\\|')} | ${r.findings.length} | ${r.revealedStates.length} | ${r.durationMs} ms |`,
    );
  }

  lines.push('', '## Findings (Deduplicated)', '');
  if (report.deduplicatedFindings.length === 0) {
    lines.push('No issues found.');
  } else {
    lines.push('| Severity | Category | Rule | Message | Routes |');
    lines.push('|---|---|---|---|---|');
    for (const f of report.deduplicatedFindings) {
      const routes = ((f.details?.routes as string[] | undefined) ?? [f.route]).map((x) => `\`${x}\``).join(', ');
      lines.push(
        `| ${f.severity} | ${f.category} | \`${f.id}\` | ${f.message.replace(/\|/g, '\\|')} | ${routes} |`,
      );
    }
  }

  const withTranscript = report.routes.filter((r) => r.screenReaderTranscript);
  if (withTranscript.length > 0) {
    lines.push('', '## Screen-Reader Transcripts', '');
    for (const r of withTranscript) {
      lines.push(`### \`${r.route}\``, '', '```text', r.screenReaderTranscript!, '```', '');
    }
  }

  return `${lines.join('\n')}\n`;
}

function escapeHtml(value: unknown): string {
  return String(value ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

function safeHref(url: string): string {
  return /^https?:\/\//i.test(url) ? escapeHtml(url) : '#';
}

export function formatHtmlReport(report: AuditReport): string {
  const s = report.countsBySeverity;
  const categories = Object.entries(report.countsByCategory).filter(([, count]) => count > 0);
  const routesList = report.routes.map((r) => r.route);

  const findingCards = report.deduplicatedFindings
    .map((f) => {
      const routes = ((f.details?.routes as string[] | undefined) ?? [f.route]);
      const searchBlob = `${f.id} ${f.category} ${f.severity} ${f.message} ${f.selector ?? ''} ${routes.join(' ')}`.toLowerCase();
      return `<article class="finding" data-severity="${escapeHtml(f.severity)}" data-category="${escapeHtml(f.category)}" data-routes="${escapeHtml(JSON.stringify(routes))}" data-search="${escapeHtml(searchBlob)}">
        <header class="finding-head">
          <span class="badge sev-${escapeHtml(f.severity)}">${escapeHtml(f.severity)}</span>
          <span class="badge cat">${escapeHtml(f.category)}</span>
          <code class="rule-id">${escapeHtml(f.id)}</code>
          ${f.helpUrl ? `<a class="help-link" href="${safeHref(f.helpUrl)}" target="_blank" rel="noopener noreferrer">docs</a>` : ''}
        </header>
        <p class="finding-msg">${escapeHtml(f.message)}</p>
        ${f.hint ? `<p class="finding-hint"><strong>Hint:</strong> ${escapeHtml(f.hint)}</p>` : ''}
        ${f.selector ? `<div class="meta-line"><span>Selector:</span> <code>${escapeHtml(f.selector)}</code></div>` : ''}
        ${f.html ? `<pre class="snippet"><code>${escapeHtml(f.html)}</code></pre>` : ''}
        <div class="route-pills">${routes.map((r) => `<span class="route-pill">${escapeHtml(r)}</span>`).join('')}</div>
      </article>`;
    })
    .join('\n');

  const routeCards = report.routes
    .map((r) => {
      const cov = r.metrics?.coverage;
      const sheetRel = r.contactSheetPath ? `./${basename(r.contactSheetPath)}` : undefined;
      return `<details class="route-card" ${r.status === 'fail' ? 'open' : ''}>
        <summary class="route-summary">
          <span class="badge status-${escapeHtml(r.status)}">${escapeHtml(r.status.toUpperCase())}</span>
          <code class="route-path">${escapeHtml(r.route)}</code>
          <span class="route-heading">${escapeHtml(r.heading || '(no heading)')}</span>
          <span class="route-stats">${r.findings.length} finding(s) · ${r.revealedStates.length} state(s) · ${r.durationMs} ms</span>
        </summary>
        <div class="route-body">
          ${
            r.metrics
              ? `<div class="metrics-grid">
                  <div class="metric"><span>DOM nodes</span><strong>${r.metrics.domNodes}</strong></div>
                  <div class="metric"><span>Max depth</span><strong>${r.metrics.maxDomDepth}</strong></div>
                  <div class="metric"><span>Requests</span><strong>${r.metrics.requestCount} (${r.metrics.failedRequests} failed)</strong></div>
                  ${
                    cov
                      ? `<div class="metric"><span>Unused JS</span><strong>${cov.jsUnusedPct}% (${cov.jsUnusedBytes}/${cov.jsTotalBytes} B)</strong><div class="bar"><i style="width:${Math.min(100, cov.jsUnusedPct)}%"></i></div></div>
                         <div class="metric"><span>Unused CSS</span><strong>${cov.cssUnusedPct}% (${cov.cssTotalRules - cov.cssUsedRules}/${cov.cssTotalRules} rules)</strong><div class="bar"><i style="width:${Math.min(100, cov.cssUnusedPct)}%"></i></div></div>`
                      : ''
                  }
                </div>`
              : ''
          }
          ${
            r.revealedStates.length > 0
              ? `<div class="subblock"><h4>Revealed Interactive States</h4><ul>${r.revealedStates.map((st) => `<li><code>${escapeHtml(st)}</code></li>`).join('')}</ul></div>`
              : ''
          }
          ${
            r.liveAnnouncements.length > 0
              ? `<div class="subblock"><h4>Live-Region Announcements</h4><ul>${r.liveAnnouncements.map((a) => `<li>${escapeHtml(a)}</li>`).join('')}</ul></div>`
              : ''
          }
          ${
            sheetRel
              ? `<div class="subblock"><h4>Viewport Contact Sheet</h4><a href="${escapeHtml(sheetRel)}" target="_blank"><img class="contact-sheet" src="${escapeHtml(sheetRel)}" alt="Contact sheet for ${escapeHtml(r.route)}"></a></div>`
              : ''
          }
          ${
            r.screenReaderTranscript
              ? `<details class="subblock"><summary>Screen-Reader AX Transcript</summary><pre class="transcript">${escapeHtml(r.screenReaderTranscript)}</pre></details>`
              : ''
          }
        </div>
      </details>`;
    })
    .join('\n');

  return `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Pyro Audit Report — ${escapeHtml(report.baseUrl)}</title>
  <style>
    :root { --bg: #0f172a; --card: #1e293b; --muted: #94a3b8; --text: #f1f5f9; --border: #334155; --crit: #ef4444; --ser: #f97316; --mod: #eab308; --min: #38bdf8; --info: #94a3b8; --ok: #22c55e; }
    * { box-sizing: border-box; }
    body { margin: 0; font-family: ui-sans-serif, system-ui, -apple-system, sans-serif; background: var(--bg); color: var(--text); line-height: 1.5; }
    .wrap { max-width: 1200px; margin: 0 auto; padding: 24px; }
    h1 { margin: 0 0 6px; font-size: 24px; }
    h2 { margin: 28px 0 12px; font-size: 18px; }
    h4 { margin: 0 0 6px; font-size: 13px; color: var(--muted); text-transform: uppercase; letter-spacing: .04em; }
    .sub { color: var(--muted); font-size: 13px; margin-bottom: 20px; }
    .summary-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(140px, 1fr)); gap: 12px; margin-bottom: 20px; }
    .stat-card { background: var(--card); border: 1px solid var(--border); border-radius: 10px; padding: 12px 14px; }
    .stat-card span { display: block; font-size: 12px; color: var(--muted); text-transform: uppercase; }
    .stat-card strong { font-size: 22px; }
    .filters { display: flex; flex-wrap: wrap; gap: 10px; align-items: center; background: var(--card); border: 1px solid var(--border); border-radius: 10px; padding: 12px; margin-bottom: 16px; }
    .pill-group { display: flex; flex-wrap: wrap; gap: 6px; }
    button.pill { border: 1px solid var(--border); background: transparent; color: var(--text); padding: 4px 10px; border-radius: 999px; font-size: 12px; cursor: pointer; }
    button.pill.active { background: #3b82f6; border-color: #3b82f6; color: #fff; }
    select, input[type="search"] { background: #0f172a; color: var(--text); border: 1px solid var(--border); border-radius: 6px; padding: 6px 10px; font-size: 13px; }
    input[type="search"] { flex: 1; min-width: 200px; }
    .finding { background: var(--card); border: 1px solid var(--border); border-radius: 10px; padding: 14px; margin-bottom: 10px; }
    .finding.hidden { display: none; }
    .finding-head { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; margin-bottom: 6px; }
    .badge { display: inline-block; padding: 2px 8px; border-radius: 999px; font-size: 11px; font-weight: 600; text-transform: uppercase; }
    .sev-critical { background: rgba(239,68,68,.2); color: #fca5a5; }
    .sev-serious { background: rgba(249,115,22,.2); color: #fdba74; }
    .sev-moderate { background: rgba(234,179,8,.2); color: #fde047; }
    .sev-minor { background: rgba(56,189,248,.2); color: #7dd3fc; }
    .sev-info { background: rgba(148,163,184,.2); color: #cbd5e1; }
    .status-ok { background: rgba(34,197,94,.2); color: #86efac; }
    .status-fail { background: rgba(239,68,68,.2); color: #fca5a5; }
    .cat { background: #334155; color: #e2e8f0; }
    .rule-id { font-size: 12px; color: #cbd5e1; }
    .help-link { margin-left: auto; font-size: 12px; color: #60a5fa; }
    .finding-msg { margin: 4px 0; font-size: 14px; }
    .finding-hint { margin: 4px 0; font-size: 13px; color: #cbd5e1; }
    .meta-line { font-size: 12px; color: var(--muted); margin-top: 6px; }
    .snippet, .transcript { background: #0b1120; border: 1px solid var(--border); border-radius: 6px; padding: 10px; overflow-x: auto; font-size: 12px; margin: 8px 0 0; }
    .route-pills { display: flex; flex-wrap: wrap; gap: 6px; margin-top: 8px; }
    .route-pill { font-family: ui-monospace, monospace; font-size: 11px; background: #0f172a; border: 1px solid var(--border); padding: 2px 6px; border-radius: 4px; color: var(--muted); }
    .route-card { background: var(--card); border: 1px solid var(--border); border-radius: 10px; margin-bottom: 10px; overflow: hidden; }
    .route-summary { display: flex; align-items: center; gap: 10px; padding: 12px 14px; cursor: pointer; flex-wrap: wrap; }
    .route-path { font-weight: 600; color: #93c5fd; }
    .route-heading { color: var(--text); font-size: 14px; }
    .route-stats { margin-left: auto; font-size: 12px; color: var(--muted); }
    .route-body { padding: 0 14px 14px; border-top: 1px solid var(--border); }
    .metrics-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(170px, 1fr)); gap: 10px; margin-top: 12px; }
    .metric { background: #0f172a; border: 1px solid var(--border); border-radius: 8px; padding: 8px 10px; font-size: 12px; }
    .metric span { display: block; color: var(--muted); }
    .metric strong { font-size: 14px; }
    .bar { height: 5px; background: #334155; border-radius: 999px; margin-top: 6px; overflow: hidden; }
    .bar i { display: block; height: 100%; background: #f59e0b; }
    .subblock { margin-top: 12px; }
    .contact-sheet { max-width: 100%; border-radius: 6px; border: 1px solid var(--border); background: #fff; }
  </style>
</head>
<body>
  <div class="wrap">
    <h1>Pyro Audit Report</h1>
    <div class="sub">
      Target: <code>${escapeHtml(report.baseUrl)}</code> · Started: ${escapeHtml(report.startedAt)} · Duration: ${report.durationMs} ms · Checks: ${escapeHtml(report.checks.join(', '))}
    </div>

    <div class="summary-grid">
      <div class="stat-card"><span>Routes</span><strong>${report.routesChecked}</strong></div>
      <div class="stat-card"><span>States Explored</span><strong>${report.statesExplored}</strong></div>
      <div class="stat-card"><span>Critical</span><strong>${s.critical}</strong></div>
      <div class="stat-card"><span>Serious</span><strong>${s.serious}</strong></div>
      <div class="stat-card"><span>Moderate</span><strong>${s.moderate}</strong></div>
      <div class="stat-card"><span>Minor / Info</span><strong>${s.minor + s.info}</strong></div>
    </div>

    <h2>Findings (<span id="visible-count">${report.deduplicatedFindings.length}</span> / ${report.deduplicatedFindings.length})</h2>
    <div class="filters">
      <div class="pill-group" id="sev-pills">
        <button class="pill active" data-sev="all">All</button>
        ${SEVERITY_ORDER.map((sev) => `<button class="pill" data-sev="${sev}">${sev} (${s[sev]})</button>`).join('')}
      </div>
      <select id="cat-filter" aria-label="Filter by category">
        <option value="all">All categories</option>
        ${categories.map(([cat, count]) => `<option value="${escapeHtml(cat)}">${escapeHtml(cat)} (${count})</option>`).join('')}
      </select>
      <select id="route-filter" aria-label="Filter by route">
        <option value="all">All routes</option>
        ${routesList.map((r) => `<option value="${escapeHtml(r)}">${escapeHtml(r)}</option>`).join('')}
      </select>
      <input id="search-filter" type="search" placeholder="Search rule, message, selector...">
    </div>

    <div id="findings-list">
      ${findingCards || '<p class="sub">No issues found.</p>'}
    </div>

    <h2>Routes (${report.routesChecked})</h2>
    <div id="routes-list">
      ${routeCards}
    </div>
  </div>
  <script>
    (function () {
      let sev = 'all';
      const cards = Array.from(document.querySelectorAll('#findings-list .finding'));
      const countEl = document.getElementById('visible-count');
      const catEl = document.getElementById('cat-filter');
      const routeEl = document.getElementById('route-filter');
      const searchEl = document.getElementById('search-filter');

      function apply() {
        const cat = catEl.value;
        const route = routeEl.value;
        const q = searchEl.value.trim().toLowerCase();
        let shown = 0;
        for (const el of cards) {
          const okSev = sev === 'all' || el.dataset.severity === sev;
          const okCat = cat === 'all' || el.dataset.category === cat;
          const routes = JSON.parse(el.dataset.routes || '[]');
          const okRoute = route === 'all' || routes.includes(route);
          const okQuery = !q || (el.dataset.search || '').includes(q);
          const vis = okSev && okCat && okRoute && okQuery;
          el.classList.toggle('hidden', !vis);
          if (vis) shown++;
        }
        if (countEl) countEl.textContent = String(shown);
      }

      document.getElementById('sev-pills').addEventListener('click', function (ev) {
        const btn = ev.target.closest('button[data-sev]');
        if (!btn) return;
        sev = btn.dataset.sev;
        for (const b of document.querySelectorAll('#sev-pills .pill')) {
          b.classList.toggle('active', b === btn);
        }
        apply();
      });
      catEl.addEventListener('change', apply);
      routeEl.addEventListener('change', apply);
      searchEl.addEventListener('input', apply);
    })();
  </script>
</body>
</html>
`;
}

export function writeAuditArtifacts(
  outDir: string,
  report: AuditReport,
): { jsonPath: string; markdownPath: string; htmlPath: string } {
  mkdirSync(outDir, { recursive: true });
  const jsonPath = join(outDir, 'report.json');
  const markdownPath = join(outDir, 'report.md');
  const htmlPath = join(outDir, 'report.html');
  writeFileSync(jsonPath, `${JSON.stringify(report, null, 2)}\n`);
  writeFileSync(markdownPath, formatMarkdownReport(report));
  writeFileSync(htmlPath, formatHtmlReport(report));
  return { jsonPath, markdownPath, htmlPath };
}
