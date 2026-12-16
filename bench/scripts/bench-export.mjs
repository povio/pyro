// Exports CI benchmark outputs (cdp-3way.json, pdf-print.json, locators-3way.json)
// into the `bench-results` branch format and syncs `latest.json` into website/docs/.vitepress/theme/bench-live.json.
//
// Usage:
//   bun bench/scripts/bench-export.mjs export \
//     --data <dir> --cdp <cdp-3way.json> --locators <locators-3way.json> --pdf <pdf-print.json> \
//     [--meta <meta.json>] --sha <sha> --date <iso> --subject <subject>
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { median } from './cdp-perf-stats.mjs';

function round4(v) {
  return v != null && Number.isFinite(v) ? +v.toFixed(4) : null;
}

function scenarioMedian(res) {
  if (!res?.stats?.n || !Array.isArray(res.roundMedians) || res.roundMedians.length === 0) {
    return null;
  }
  return round4(median(res.roundMedians));
}

function readJson(filePath) {
  return JSON.parse(fs.readFileSync(filePath, 'utf8'));
}

function writeJson(filePath, data) {
  fs.mkdirSync(path.dirname(filePath), { recursive: true });
  fs.writeFileSync(filePath, `${JSON.stringify(data, null, 2)}\n`);
}

function parseCdpReport(filePath) {
  if (!filePath || !fs.existsSync(filePath)) return null;
  const report = readJson(filePath);
  if (report.schema !== 'pyro-cdp-perf/1') {
    throw new Error(`${filePath}: unexpected schema ${report.schema}`);
  }
  return report;
}

export function exportRun({
  dataDir,
  cdpPath = null,
  locatorsPath = null,
  pdfPath = null,
  metaPath = null,
  sha = '',
  date = new Date().toISOString(),
  subject = '',
}) {
  if (!dataDir) throw new Error('exportRun requires dataDir');
  if (!sha) throw new Error('exportRun requires sha');

  const cdpReport = parseCdpReport(cdpPath);
  const pdfReport = parseCdpReport(pdfPath);
  const locatorsReport = locatorsPath && fs.existsSync(locatorsPath) ? readJson(locatorsPath) : null;
  const extraMeta = metaPath && fs.existsSync(metaPath) ? readJson(metaPath) : {};

  const cdp = {};
  if (cdpReport) {
    for (const s of cdpReport.scenarios ?? []) {
      cdp[s.name] = {
        group: s.group ?? null,
        pyro: scenarioMedian(s.results?.pyro),
        lightpanda: scenarioMedian(s.results?.lightpanda),
        chrome: scenarioMedian(s.results?.chrome),
      };
    }
  }

  const pdf = {};
  if (pdfReport) {
    for (const s of pdfReport.scenarios ?? []) {
      pdf[s.name] = {
        group: s.group ?? null,
        pyro: scenarioMedian(s.results?.pyro),
        chrome: scenarioMedian(s.results?.chrome),
      };
    }
  }

  const locators = {};
  if (locatorsReport) {
    for (const r of locatorsReport.rows ?? []) {
      locators[r.scenario] = {
        pyro: round4(r.pyroMs),
        lightpanda: round4(r.lightpandaMs),
        chrome: round4(r.chromeMs),
      };
    }
  }

  const pyroBin = cdpReport?.bins?.find((b) => b.label === 'pyro')
    ?? pdfReport?.bins?.find((b) => b.label === 'pyro');
  const rawBinarySha = extraMeta.binarySha ?? pyroBin?.sha256 ?? '';
  const binarySha = rawBinarySha ? rawBinarySha.slice(0, 12) : '';

  const fallbackHost = cdpReport?.meta?.platform && cdpReport?.meta?.arch
    ? `${cdpReport.meta.platform} ${cdpReport.meta.arch}`
    : '';

  const meta = {
    sha,
    shortSha: sha.slice(0, 9),
    date,
    dateShort: date.slice(0, 10),
    subject,
    binarySha,
    host: extraMeta.host ?? fallbackHost,
    lightpandaVersion: extraMeta.lightpandaVersion ?? '',
    chromeVersion: extraMeta.chromeVersion ?? '',
    pyroVersion: extraMeta.pyroVersion ?? '',
    runId: extraMeta.runId ? String(extraMeta.runId) : '',
    runUrl: extraMeta.runUrl ?? '',
    event: extraMeta.event ?? '',
  };

  const snapshot = {
    schema: 'pyro-bench-results/1',
    meta,
    cdp,
    pdf,
    locators,
  };

  writeJson(path.join(dataDir, 'runs', `${sha}.json`), snapshot);
  writeJson(path.join(dataDir, 'latest.json'), snapshot);

  const indexPath = path.join(dataDir, 'index.json');
  const existing = fs.existsSync(indexPath) ? readJson(indexPath) : [];
  const summary = {
    sha: meta.sha,
    shortSha: meta.shortSha,
    date: meta.date,
    subject: meta.subject,
    host: meta.host,
    event: meta.event,
    runId: meta.runId,
    keyMetrics: {
      dom2k: cdp['page.navigate.dom2k']?.pyro ?? null,
      targetLifecycle: cdp['target.lifecycle']?.pyro ?? null,
      pwFlow: cdp['pw.flow.e2e']?.pyro ?? null,
      getByRole: locators['locator.getByRole.2k']?.pyro ?? null,
      mutate2k: locators['dom.mutate.2k']?.pyro ?? null,
      pdfAvoid: pdf['pdf.paginate.avoid']?.pyro ?? null,
    },
  };

  const index = [
    ...existing.filter((entry) => entry.sha !== meta.sha),
    summary,
  ].sort((a, b) => String(a.date).localeCompare(String(b.date)));

  writeJson(indexPath, index);
  return snapshot;
}

export function writeSite(dataDir, docsDir) {
  const outPath = path.join(docsDir, '.vitepress/theme/bench-live.json');
  const latestPath = dataDir ? path.join(dataDir, 'latest.json') : null;
  if (!latestPath || !fs.existsSync(latestPath)) {
    fs.rmSync(outPath, { force: true });
    return false;
  }
  const latest = readJson(latestPath);
  writeJson(outPath, latest);
  return true;
}

function main(argv) {
  const [cmd, ...rest] = argv;
  if (cmd !== 'export') {
    console.error('usage: bun bench/scripts/bench-export.mjs export --data DIR [--cdp FILE] [--locators FILE] [--pdf FILE] [--meta FILE] --sha SHA --date ISO --subject SUBJECT');
    process.exit(2);
  }
  const arg = (k, d = null) => {
    const i = rest.indexOf(k);
    return i >= 0 ? rest[i + 1] : d;
  };
  const dataDir = arg('--data');
  const sha = arg('--sha');
  if (!dataDir || !sha) {
    console.error('--data and --sha are required');
    process.exit(2);
  }
  exportRun({
    dataDir,
    cdpPath: arg('--cdp'),
    locatorsPath: arg('--locators'),
    pdfPath: arg('--pdf'),
    metaPath: arg('--meta'),
    sha,
    date: arg('--date', new Date().toISOString()),
    subject: arg('--subject', ''),
  });
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2));
}
