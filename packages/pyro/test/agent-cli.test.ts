import { afterAll, beforeAll, describe, expect, test } from 'bun:test';
import { chmodSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { execFile } from 'node:child_process';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';
import { resolveBinary } from '../src/binary.js';

const execFileAsync = promisify(execFile);
const PKG_ROOT = path.resolve(import.meta.dir, '..');
const DIST_CLI = path.join(PKG_ROOT, 'dist', 'cli.js');

function findNativeBinary(): string | undefined {
  try {
    return resolveBinary();
  } catch {
    const exe = process.platform === 'win32' ? 'pyro.exe' : 'pyro';
    for (const profile of ['test-fast', 'release', 'debug']) {
      const candidate = path.resolve(PKG_ROOT, '../../target', profile, exe);
      if (existsSync(candidate)) return candidate;
    }
    return undefined;
  }
}

const nativeBin = findNativeBinary();

describe('dist/cli.js bundling and delegation', () => {
  let mockDir = '';
  let mockBin = '';

  beforeAll(async () => {
    rmSync(path.join(PKG_ROOT, 'dist'), { recursive: true, force: true });
    await execFileAsync(
      'bun',
      [
        'build',
        'src/index.ts',
        'src/cli.ts',
        'src/wright/test.ts',
        'src/wright/index.ts',
        'src/wright/cli.ts',
        'src/e2e/index.ts',
        'src/e2e/cli.ts',
        'src/agent/index.ts',
        '--root',
        'src',
        '--outdir',
        'dist',
        '--target',
        'node',
        '--format',
        'esm',
        '--external',
        'bun:test',
        '--external',
        '@povio/pyro',
        '--splitting',
      ],
      { cwd: PKG_ROOT },
    );

    mockDir = mkdtempSync(path.join(os.tmpdir(), 'pyro-dist-cli-test-'));
    mockBin = path.join(mockDir, 'pyro-mock');
    writeFileSync(
      mockBin,
      '#!/usr/bin/env node\nconsole.log(JSON.stringify(process.argv.slice(2)));\n',
    );
    chmodSync(mockBin, 0o755);
  });

  afterAll(() => {
    if (mockDir) rmSync(mockDir, { recursive: true, force: true });
  });

  test('dist/cli.js has no legacy .ts or agent-cli imports', () => {
    const bundled = readFileSync(DIST_CLI, 'utf8');
    expect(bundled).not.toMatch(/import\s*\([^)]*\.ts['"]\)/);
    expect(bundled).not.toContain('agent-cli');
    expect(bundled).not.toContain('AGENT_CLI_COMMANDS');
    expect(bundled).not.toContain('__agent-daemon');
  });

  test('agent commands delegate directly to resolveBinary() under node', async () => {
    const cases: string[][] = [
      ['open', 'https://example.com'],
      ['-s', 'work', '--json', 'snapshot', '-i'],
      ['click', '@e1'],
      ['profile', 'load', 'myprof'],
      ['profile', 'save', 'myprof'],
    ];

    for (const args of cases) {
      const { stdout } = await execFileAsync('node', [DIST_CLI, ...args], {
        env: { ...process.env, PYRO_BIN: mockBin },
      });
      expect(JSON.parse(stdout.trim())).toEqual(args);
    }
  });

  test('--help appends package commands without duplicate agent-cli help lines', async () => {
    const { stdout } = await execFileAsync('node', [DIST_CLI, '--help'], {
      env: { ...process.env, PYRO_BIN: mockBin },
    });
    expect(stdout).toContain('commands of the npm package:');
    expect(stdout).toContain('mcp [options]');
    expect(stdout).toContain('profile <command> [options]');
    expect(stdout).not.toContain('stateful CLI for AI agents (agent-browser UX)');
  });

  test('JS-only commands (mcp, profile) run under node without PYRO_BIN', async () => {
    const mcp = await execFileAsync('node', [DIST_CLI, 'mcp', '--help'], {
      env: { ...process.env, PYRO_BIN: '' },
    });
    expect(mcp.stdout).toContain('usage: pyro mcp');

    const profile = await execFileAsync('node', [DIST_CLI, 'profile', '--help'], {
      env: { ...process.env, PYRO_BIN: '' },
    });
    expect(profile.stdout).toContain('usage: pyro profile');
  });
});

describe('agent-cli stateful daemon end-to-end (native binary)', () => {
  let server: Server;
  let baseUrl = '';
  let sessionDir = '';
  const session = `test-${process.pid}`;

  const runCli = async (args: string[]) => {
    const env = {
      ...process.env,
      PYRO_BIN: nativeBin ?? '',
      PYRO_SESSION_DIR: sessionDir,
      PYRO_SESSION: session,
    };
    return execFileAsync('node', [DIST_CLI, ...args], { env, timeout: 60_000 });
  };

  beforeAll(async () => {
    if (!nativeBin) return;
    sessionDir = mkdtempSync(path.join(os.tmpdir(), 'pyro-agent-cli-test-'));
    server = createServer((_req, res) => {
      res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
      res.end(`<!doctype html>
        <html><head><title>Agent CLI Demo</title></head>
        <body>
          <h1>Hello Pyro</h1>
          <label for="name">Name</label>
          <input id="name" type="text" placeholder="Your name">
          <button id="go" onclick="document.getElementById('out').textContent = 'Hi ' + document.getElementById('name').value">Greet</button>
          <p id="out">waiting</p>
        </body></html>`);
    });
    await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
    baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  });

  afterAll(async () => {
    if (!nativeBin) return;
    try { await runCli(['close', '--all']); } catch { /* ignore */ }
    server.closeAllConnections();
    server.close();
    rmSync(sessionDir, { recursive: true, force: true });
  });

  test.skipIf(!nativeBin)(
    'open, snapshot -i, fill, click, get, js, pdf, screenshot, sessions, close',
    async () => {
      const opened = await runCli(['open', baseUrl]);
      expect(opened.stdout).toContain('Agent CLI Demo');

      const snap = await runCli(['snapshot', '-i']);
      const inputRef = /@(e\d+)\s+\[textbox\]/.exec(snap.stdout)?.[1];
      const buttonRef = /@(e\d+)\s+\[button\]\s+"Greet"/.exec(snap.stdout)?.[1];
      expect(inputRef).toBeTruthy();
      expect(buttonRef).toBeTruthy();
      expect(snap.stdout).not.toContain('heading "Hello Pyro"');

      await runCli(['fill', `@${inputRef}`, 'World']);
      await runCli(['click', `@${buttonRef}`]);

      const text = await runCli(['get', 'text']);
      expect(text.stdout).toContain('Hi World');

      const title = await runCli(['get', 'title']);
      expect(title.stdout.trim()).toBe('Agent CLI Demo');

      const url = await runCli(['get', 'url']);
      expect(url.stdout.trim()).toBe(`${baseUrl}/`);

      const jsRes = await runCli(['js', 'document.getElementById("out").textContent']);
      expect(jsRes.stdout).toContain('Hi World');

      const pdfPath = path.join(sessionDir, 'demo.pdf');
      const pdfRes = await runCli(['pdf', pdfPath]);
      expect(pdfRes.stdout.trim()).toBe(pdfPath);
      expect(readFileSync(pdfPath).subarray(0, 5).toString('ascii')).toBe('%PDF-');

      const pngPath = path.join(sessionDir, 'demo.png');
      const pngRes = await runCli(['screenshot', pngPath]);
      expect(pngRes.stdout.trim()).toBe(pngPath);
      expect(readFileSync(pngPath).subarray(1, 4).toString('ascii')).toBe('PNG');

      const sessions = await runCli(['sessions', '--json']);
      const parsedSessions = JSON.parse(sessions.stdout) as { ok: boolean; sessions: { session: string }[] };
      expect(parsedSessions.ok).toBe(true);
      expect(parsedSessions.sessions.some((s) => s.session === session)).toBe(true);

      const closed = await runCli(['close', '--json']);
      const parsedClosed = JSON.parse(closed.stdout) as { ok: boolean; closed: string[] };
      expect(parsedClosed.ok).toBe(true);
      expect(parsedClosed.closed).toContain(session);
    },
    60_000,
  );
});
