import { formatTerminalReport, runAudit, severityRank } from './index.js';
import type { AuditCheckName, Severity } from './types.js';

const ALL_CHECKS = new Set<AuditCheckName>([
  'smoke',
  'layout',
  'a11y',
  'seo',
  'best-practices',
  'perf',
  'explore',
]);

const HELP = `usage: pyro audit [options] <baseUrl> [routes...]

Crawls and audits a web application using Pyro: smoke health, responsive layout,
accessibility (AX tree + screen-reader transcript + keyboard + optional axe-core),
Lighthouse-lite diagnostics (SEO, best practices, JS/CSS coverage), and
interactive exploration of both ARIA and non-ARIA clickables.

  --checks <list>       comma-separated: smoke,layout,a11y,seo,best-practices,perf,explore
  --widths <list>       viewport widths in px (default: 375,1024,1440)
  --max-routes <n>      maximum routes to crawl (default: 30)
  --max-depth <n>       BFS link depth from seed routes (default: 3)
  --max-clicks <n>      interactive probes per route (default: 15)
  --route-tree <path>   TanStack Router routeTree.gen.ts for route discovery
  --out <dir>           write report.html, report.json, report.md, and viewport contact sheets
  --fail-on <severity>  exit 1 if findings >= severity (critical|serious|moderate|minor|none; default: serious)
  --no-safe-mutations   allow POST/PUT/PATCH/DELETE during interactive probing
  --no-screenshots      skip PNG contact sheets even when --out is set
  --timeout <ms>        per-command timeout in ms (default: 25000)
  --json                print JSON report to stdout
  -h, --help
`;

export async function main(argv: string[]): Promise<number> {
  const checks: AuditCheckName[] = [];
  let widths: number[] | undefined;
  let maxRoutes: number | undefined;
  let maxDepth: number | undefined;
  let maxClicksPerPage: number | undefined;
  let routeTreePath: string | undefined;
  let outDir: string | undefined;
  let failOn: Severity | 'none' = 'serious';
  let safeMutations = true;
  let screenshots = true;
  let timeout: number | undefined;
  let jsonOut = false;
  const positional: string[] = [];

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const eq = arg.startsWith('--') ? arg.indexOf('=') : -1;
    const flag = eq > 0 ? arg.slice(0, eq) : arg;
    const inline = eq > 0 ? arg.slice(eq + 1) : undefined;
    const value = () => {
      const v = inline ?? argv[++i];
      if (v === undefined) throw new Error(`${flag} needs a value`);
      return v;
    };

    switch (flag) {
      case '-h':
      case '--help':
        console.log(HELP);
        return 0;
      case '--checks':
        for (const c of value().split(',').map((s) => s.trim()).filter(Boolean)) {
          if (!ALL_CHECKS.has(c as AuditCheckName)) {
            console.error(`pyro audit: unknown check "${c}"`);
            return 2;
          }
          checks.push(c as AuditCheckName);
        }
        break;
      case '--widths':
        widths = value().split(',').map((n) => Number(n.trim())).filter((n) => Number.isFinite(n) && n > 0);
        break;
      case '--max-routes':
        maxRoutes = Number(value());
        break;
      case '--max-depth':
        maxDepth = Number(value());
        break;
      case '--max-clicks':
        maxClicksPerPage = Number(value());
        break;
      case '--route-tree':
        routeTreePath = value();
        break;
      case '--out':
        outDir = value();
        break;
      case '--fail-on': {
        const s = value();
        if (!['critical', 'serious', 'moderate', 'minor', 'none'].includes(s)) {
          console.error(`pyro audit: invalid --fail-on "${s}"`);
          return 2;
        }
        failOn = s as Severity | 'none';
        break;
      }
      case '--no-safe-mutations':
        safeMutations = false;
        break;
      case '--no-screenshots':
        screenshots = false;
        break;
      case '--timeout':
        timeout = Number(value());
        break;
      case '--json':
        jsonOut = true;
        break;
      default:
        if (arg.startsWith('-')) {
          console.error(`pyro audit: unknown option "${arg}"`);
          return 2;
        }
        positional.push(arg);
    }
  }

  const baseUrl = positional[0];
  if (!baseUrl) {
    console.error(HELP);
    return 2;
  }
  const routes = positional.slice(1);

  const report = await runAudit({
    baseUrl,
    ...(routes.length > 0 ? { routes } : {}),
    ...(checks.length > 0 ? { checks } : {}),
    ...(widths ? { widths } : {}),
    ...(maxRoutes !== undefined ? { maxRoutes } : {}),
    ...(maxDepth !== undefined ? { maxDepth } : {}),
    ...(maxClicksPerPage !== undefined ? { maxClicksPerPage } : {}),
    ...(routeTreePath ? { routeTreePath } : {}),
    ...(outDir ? { outDir } : {}),
    safeMutations,
    screenshots,
    ...(timeout !== undefined ? { timeout } : {}),
  });

  if (jsonOut) {
    console.log(JSON.stringify(report, null, 2));
  } else {
    console.log(formatTerminalReport(report));
  }

  if (failOn === 'none') return 0;
  const threshold = severityRank(failOn);
  const failing = report.deduplicatedFindings.some((f) => severityRank(f.severity) <= threshold);
  return failing ? 1 : 0;
}
