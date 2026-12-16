import { describe, expect, test } from 'bun:test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { exportRun, writeSite } from './bench-export.mjs';

function makeTmpDir() {
  return fs.mkdtempSync(path.join(os.tmpdir(), 'bench-export-test-'));
}

function writeJson(file, data) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, JSON.stringify(data));
}

describe('bench-export', () => {
  test('exportRun writes snapshot, latest.json, and deduplicated sorted index.json', () => {
    const tmp = makeTmpDir();
    try {
      const inputs = path.join(tmp, 'in');
      const dataDir = path.join(tmp, 'data');

      writeJson(path.join(inputs, 'cdp.json'), {
        schema: 'pyro-cdp-perf/1',
        meta: { platform: 'linux', arch: 'x64' },
        bins: [{ label: 'pyro', sha256: 'abcdef1234567890fedcba' }],
        scenarios: [
          {
            name: 'page.navigate.dom2k',
            group: 'navigation',
            results: {
              pyro: { stats: { n: 5 }, roundMedians: [3.1, 3.2, 3.3, 3.4, 3.5] },
              lightpanda: { stats: { n: 5 }, roundMedians: [4.5, 4.6, 4.7, 4.8, 4.9] },
              chrome: { stats: { n: 5 }, roundMedians: [15.0, 15.5, 16.0, 16.5, 17.0] },
            },
          },
          {
            name: 'target.lifecycle',
            group: 'targets',
            results: {
              pyro: { stats: { n: 3 }, roundMedians: [0.4, 0.5, 0.6] },
              lightpanda: { stats: { n: 3 }, roundMedians: [0.9, 1.0, 1.1] },
              chrome: { stats: { n: 3 }, roundMedians: [20.0, 21.0, 22.0] },
            },
          },
          {
            name: 'pw.flow.e2e',
            group: 'playwright',
            results: {
              pyro: { stats: { n: 3 }, roundMedians: [10.0, 10.5, 11.0] },
              lightpanda: { stats: { n: 3 }, roundMedians: [24.0, 25.0, 26.0] },
              chrome: { stats: { n: 3 }, roundMedians: [80.0, 82.0, 84.0] },
            },
          },
        ],
      });

      writeJson(path.join(inputs, 'pdf.json'), {
        schema: 'pyro-cdp-perf/1',
        bins: [{ label: 'pyro', sha256: 'abcdef1234567890fedcba' }],
        scenarios: [
          {
            name: 'pdf.paginate.avoid',
            group: 'pdf',
            results: {
              pyro: { stats: { n: 3 }, roundMedians: [1.7, 1.8, 1.9] },
              chrome: { stats: { n: 3 }, roundMedians: [3.7, 3.8, 3.9] },
            },
          },
        ],
      });

      writeJson(path.join(inputs, 'locators.json'), {
        reps: 10,
        warmup: 1,
        rows: [
          { scenario: 'locator.getByRole.2k', pyroMs: 0.19, chromeMs: 16.4, lightpandaMs: 20.29 },
          { scenario: 'locator.click', pyroMs: 9.15, chromeMs: 33.41, lightpandaMs: null },
          { scenario: 'dom.mutate.2k', pyroMs: 0.72, chromeMs: 10.42, lightpandaMs: 0.9 },
        ],
      });

      writeJson(path.join(inputs, 'meta.json'), {
        host: 'Ubuntu 24.04 Linux x64 (4 CPUs, EPYC)',
        lightpandaVersion: '1.1.0-nightly.99999',
        chromeVersion: 'Chromium 135.0',
        pyroVersion: 'pyro 0.0.59',
        runId: '123456',
        runUrl: 'https://github.com/povio/pyro/actions/runs/123456',
        event: 'push',
      });

      const snap1 = exportRun({
        dataDir,
        cdpPath: path.join(inputs, 'cdp.json'),
        pdfPath: path.join(inputs, 'pdf.json'),
        locatorsPath: path.join(inputs, 'locators.json'),
        metaPath: path.join(inputs, 'meta.json'),
        sha: '1111111111111111111111111111111111111111',
        date: '2026-12-16T10:00:00Z',
        subject: 'feat: initial bench',
      });

      expect(snap1.schema).toBe('pyro-bench-results/1');
      expect(snap1.meta.shortSha).toBe('111111111');
      expect(snap1.meta.dateShort).toBe('2026-12-16');
      expect(snap1.meta.binarySha).toBe('abcdef123456');
      expect(snap1.cdp['page.navigate.dom2k'].pyro).toBe(3.3);
      expect(snap1.pdf['pdf.paginate.avoid'].chrome).toBe(3.8);
      expect(snap1.locators['locator.click'].lightpanda).toBeNull();

      // Export an older commit to verify chronological sorting, and re-export sha1 to verify deduplication.
      exportRun({
        dataDir,
        cdpPath: path.join(inputs, 'cdp.json'),
        pdfPath: path.join(inputs, 'pdf.json'),
        locatorsPath: path.join(inputs, 'locators.json'),
        sha: '0000000000000000000000000000000000000000',
        date: '2026-12-15T10:00:00Z',
        subject: 'older commit',
      });

      exportRun({
        dataDir,
        cdpPath: path.join(inputs, 'cdp.json'),
        pdfPath: path.join(inputs, 'pdf.json'),
        locatorsPath: path.join(inputs, 'locators.json'),
        metaPath: path.join(inputs, 'meta.json'),
        sha: '1111111111111111111111111111111111111111',
        date: '2026-12-16T10:00:00Z',
        subject: 'feat: updated subject',
      });

      const index = JSON.parse(fs.readFileSync(path.join(dataDir, 'index.json'), 'utf8'));
      expect(index).toHaveLength(2);
      expect(index[0].sha).toBe('0000000000000000000000000000000000000000');
      expect(index[1].sha).toBe('1111111111111111111111111111111111111111');
      expect(index[1].subject).toBe('feat: updated subject');
      expect(index[1].keyMetrics).toEqual({
        dom2k: 3.3,
        targetLifecycle: 0.5,
        pwFlow: 10.5,
        getByRole: 0.19,
        mutate2k: 0.72,
        pdfAvoid: 1.8,
      });

      const latest = JSON.parse(fs.readFileSync(path.join(dataDir, 'latest.json'), 'utf8'));
      expect(latest.meta.subject).toBe('feat: updated subject');
      expect(fs.existsSync(path.join(dataDir, 'runs', '1111111111111111111111111111111111111111.json'))).toBe(true);
    } finally {
      fs.rmSync(tmp, { recursive: true, force: true });
    }
  });

  test('writeSite writes bench-live.json when latest.json exists and removes it when missing', () => {
    const tmp = makeTmpDir();
    try {
      const dataDir = path.join(tmp, 'data');
      const docsDir = path.join(tmp, 'docs');
      const outPath = path.join(docsDir, '.vitepress/theme/bench-live.json');

      writeJson(path.join(dataDir, 'latest.json'), { schema: 'pyro-bench-results/1', meta: { shortSha: 'abc123456' } });
      expect(writeSite(dataDir, docsDir)).toBe(true);
      expect(fs.existsSync(outPath)).toBe(true);
      expect(JSON.parse(fs.readFileSync(outPath, 'utf8')).meta.shortSha).toBe('abc123456');

      expect(writeSite(null, docsDir)).toBe(false);
      expect(fs.existsSync(outPath)).toBe(false);
    } finally {
      fs.rmSync(tmp, { recursive: true, force: true });
    }
  });
});
