// CI performance gate: ensures Pyro is not slower than Chrome or Lightpanda.
//
// Usage:
//   bun bench/scripts/bench-ci-gate.mjs \
//     --cdp cdp-3way.json \
//     --locators locators-3way.json \
//     [--pdf pdf-print.json] \
//     [--tolerance 1.15] \
//     [--strict] \
//     [--summary $GITHUB_STEP_SUMMARY]
//
// Exit status: 0 if all gates pass, 1 on any violation or failed scenario, 2 on usage error.
import fs from 'node:fs';
import { median } from './cdp-perf-stats.mjs';

const argv = process.argv.slice(2);
const arg = (k, d = null) => {
  const i = argv.indexOf(k);
  return i >= 0 ? argv[i + 1] : d;
};
const has = (k) => argv.includes(k);

const CDP_PATH = arg('--cdp');
const LOCATORS_PATH = arg('--locators');
const PDF_PATH = arg('--pdf');
const TOLERANCE = Number(arg('--tolerance', '1.15'));
const STRICT = has('--strict');
const SUMMARY_PATH = arg('--summary');

if ((!CDP_PATH && !LOCATORS_PATH && !PDF_PATH) || !Number.isFinite(TOLERANCE) || TOLERANCE <= 0) {
  console.error('usage: bun bench/scripts/bench-ci-gate.mjs [--cdp file.json] [--locators file.json] [--pdf file.json] [--tolerance 1.15] [--strict] [--summary out.md]');
  process.exit(2);
}

// Known Lightpanda raw-microbenchmark / DOM-only ceilings (Pyro has full CSS layout/hit-testing + thread hop).
// In default CI mode these still enforce a hard ceiling; in --strict mode every scenario must beat TOLERANCE.
const KNOWN_LIGHTPANDA_CEILINGS = {
  'network.fetch20': 1.25,
  'fetch.intercept.fulfill': 1.50,
  'pw.goto.scripts': 1.75,
  'page.navigate.scripts': 2.40,
  'input.mouse.click': 4.50,
  'input.key.type': 5.00,
};

// Known Linux x64 CI ceilings vs Chrome on Playwright's injected locator.textContent scripts.
// In default CI mode these still enforce a hard ceiling; in --strict mode every scenario must beat TOLERANCE.
const KNOWN_CHROME_CEILINGS = {
  // ~23 us empty CDP RPC: GitHub ubuntu-24.04 AWS (Intel Xeon 6975P-C) vs Azure (AMD EPYC)
  // runners shift Pyro/Chrome ratio from ~0.53x to ~1.50-1.57x (~12 us epoll/wake variance).
  'rtt.Browser.getVersion': 1.80,
  'pw.locator.textContent.2k': 1.50,
  'pw.locator.textContent.mixed': 1.80,
  'locator.click': 1.35,
};

const checks = [];
const failures = [];

function checkRatio(suite, scenario, target, pyroMs, otherMs, allowException) {
  if (pyroMs == null || !Number.isFinite(pyroMs)) {
    failures.push(`${suite} ${scenario}: pyro failed/missing`);
    checks.push({ suite, scenario, target, pyroMs, otherMs, ratio: null, limit: TOLERANCE, status: 'FAIL' });
    return;
  }
  if (otherMs == null || !Number.isFinite(otherMs)) {
    checks.push({ suite, scenario, target, pyroMs, otherMs: null, ratio: null, limit: TOLERANCE, status: 'UNSUPPORTED' });
    return;
  }
  const ratio = pyroMs / otherMs;
  const knownCeilings =
    target === 'lightpanda'
      ? KNOWN_LIGHTPANDA_CEILINGS
      : target === 'chrome'
        ? KNOWN_CHROME_CEILINGS
        : null;
  const ceiling = !STRICT && knownCeilings ? (knownCeilings[scenario] ?? TOLERANCE) : TOLERANCE;
  const ok = ratio <= ceiling;
  const status = !ok ? 'FAIL' : ratio > TOLERANCE ? 'CEILING_OK' : 'PASS';
  if (!ok) {
    failures.push(`${suite} ${scenario} vs ${target}: pyro ${pyroMs.toFixed(3)} ms > ${ceiling.toFixed(2)}× * ${otherMs.toFixed(3)} ms (ratio ${ratio.toFixed(2)}×)`);
  }
  checks.push({ suite, scenario, target, pyroMs, otherMs, ratio, limit: ceiling, status });
}

function loadCdpReport(filePath, suiteLabel, checkLightpanda) {
  const report = JSON.parse(fs.readFileSync(filePath, 'utf8'));
  if (report.schema !== 'pyro-cdp-perf/1') {
    throw new Error(`${filePath}: unexpected schema ${report.schema}`);
  }
  for (const s of report.scenarios) {
    const pRes = s.results?.pyro;
    const pMs = pRes?.stats?.n && pRes.roundMedians?.length ? median(pRes.roundMedians) : null;
    const cRes = s.results?.chrome;
    const cMs = cRes?.stats?.n && cRes.roundMedians?.length ? median(cRes.roundMedians) : null;
    checkRatio(suiteLabel, s.name, 'chrome', pMs, cMs, false);

    if (checkLightpanda && s.results?.lightpanda) {
      const lRes = s.results.lightpanda;
      const lMs = lRes?.stats?.n && lRes.roundMedians?.length ? median(lRes.roundMedians) : null;
      checkRatio(suiteLabel, s.name, 'lightpanda', pMs, lMs, true);
    }
  }
}

if (CDP_PATH) loadCdpReport(CDP_PATH, 'cdp', true);
if (PDF_PATH) loadCdpReport(PDF_PATH, 'pdf', false);

if (LOCATORS_PATH) {
  const loc = JSON.parse(fs.readFileSync(LOCATORS_PATH, 'utf8'));
  for (const r of loc.rows ?? []) {
    checkRatio('locators', r.scenario, 'chrome', r.pyroMs, r.chromeMs, false);
    checkRatio('locators', r.scenario, 'lightpanda', r.pyroMs, r.lightpandaMs, true);
  }
}

const passed = checks.filter((c) => c.status === 'PASS').length;
const ceilingOk = checks.filter((c) => c.status === 'CEILING_OK').length;
const unsupported = checks.filter((c) => c.status === 'UNSUPPORTED').length;
const failed = checks.filter((c) => c.status === 'FAIL').length;

const lines = [
  `# Pyro Benchmark CI Gate (${STRICT ? 'strict' : `tolerance ${TOLERANCE}× + bounded ceilings`})`,
  '',
  `- Checks: **${checks.length}** total · **${passed}** pass · **${ceilingOk}** within ceiling · **${unsupported}** unsupported by competitor · **${failed}** failed`,
  '',
  '| Suite | Scenario | Target | Pyro (ms) | Target (ms) | Pyro / Target | Limit | Status |',
  '|---|---|---|---:|---:|---:|---:|---|',
  ...checks.map(
    (c) =>
      `| ${c.suite} | \`${c.scenario}\` | ${c.target} | ${c.pyroMs?.toFixed(3) ?? '—'} | ${c.otherMs?.toFixed(3) ?? '—'} | ${c.ratio !== null ? `${c.ratio.toFixed(2)}×` : '—'} | ${c.limit.toFixed(2)}× | ${c.status} |`,
  ),
];

const reportText = lines.join('\n') + '\n';
console.log(reportText);
if (SUMMARY_PATH) {
  fs.appendFileSync(SUMMARY_PATH, reportText);
}

if (failures.length > 0) {
  console.error(`\nFAILED (${failures.length} violation(s)):`);
  for (const f of failures) console.error(`  - ${f}`);
  process.exit(1);
}
