import { afterAll, beforeAll, describe, expect, test } from 'bun:test';
import { execFile } from 'node:child_process';
import fs from 'node:fs';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';
import { filterInteractiveSnapshot, normalizeRef, parseCliArgs, wrapJsExpression } from '../src/agent-cli/cli.js';

const execFileAsync = promisify(execFile);
const CLI = path.resolve(import.meta.dir, '../src/cli.ts');

describe('agent-cli unit helpers', () => {
  test('normalizeRef strips optional @ prefix', () => {
    expect(normalizeRef('@e12')).toBe('e12');
    expect(normalizeRef('e12')).toBe('e12');
    expect(normalizeRef('  @e3  ')).toBe('e3');
  });

  test('filterInteractiveSnapshot keeps headers and [ref=eN] lines', () => {
    const sample = [
      'Page: https://example.com/',
      '```yaml',
      '- heading "Example" [level=1]',
      '  - link "More info" [ref=e1]',
      '- paragraph: hello',
      '- button "Save" [ref=e2]',
      '```',
    ].join('\n');
    expect(filterInteractiveSnapshot(sample)).toBe(
      [
        'Page: https://example.com/',
        '```yaml',
        '  - link "More info" [ref=e1]',
        '- button "Save" [ref=e2]',
        '```',
      ].join('\n'),
    );
  });

  test('wrapJsExpression wraps bare expressions and preserves functions', () => {
    expect(wrapJsExpression('document.title', false)).toBe('() => (document.title)');
    expect(wrapJsExpression('element.value', true)).toBe('(element) => (element.value)');
    expect(wrapJsExpression('() => 1 + 1', false)).toBe('() => 1 + 1');
    expect(wrapJsExpression('async () => 42', false)).toBe('async () => 42');
  });

  test('parseCliArgs supports global flags before or after command', () => {
    const a = parseCliArgs(['-s', 'work', '--json', 'click', '@e4', '--double']);
    expect(a.command).toBe('click');
    expect(a.positionals).toEqual(['@e4']);
    expect(a.globalValues.get('session')).toBe('work');
    expect(a.globalFlags.has('json')).toBe(true);
    expect(a.cmdFlags.has('double')).toBe(true);

    const b = parseCliArgs(['snapshot', '-i', '--session=s2']);
    expect(b.command).toBe('snapshot');
    expect(b.cmdFlags.has('interactive')).toBe(true);
    expect(b.globalValues.get('session')).toBe('s2');
  });
});

describe('agent-cli stateful daemon end-to-end', () => {
  let server: Server;
  let baseUrl = '';
  let sessionDir = '';
  const session = `test-${process.pid}`;

  const runCli = async (args: string[]) => {
    const env = { ...process.env, PYRO_SESSION_DIR: sessionDir, PYRO_SESSION: session };
    return execFileAsync(process.execPath, [CLI, ...args], { env, timeout: 60_000 });
  };

  beforeAll(async () => {
    sessionDir = fs.mkdtempSync(path.join(os.tmpdir(), 'pyro-agent-cli-test-'));
    server = createServer((req, res) => {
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
    try { await runCli(['close', '--all']); } catch { /* ignore */ }
    server.closeAllConnections();
    server.close();
    fs.rmSync(sessionDir, { recursive: true, force: true });
  });

  test('open, snapshot -i, fill, click, get, js, pdf, screenshot, sessions, close', async () => {
    const opened = await runCli(['open', baseUrl]);
    expect(opened.stdout).toContain('Agent CLI Demo');

    const snap = await runCli(['snapshot', '-i']);
    const inputRef = /textbox.*\[ref=(e\d+)\]/.exec(snap.stdout)?.[1];
    const buttonRef = /button "Greet".*\[ref=(e\d+)\]/.exec(snap.stdout)?.[1];
    expect(inputRef).toBeTruthy();
    expect(buttonRef).toBeTruthy();
    // Interactive filter omits non-ref heading lines.
    expect(snap.stdout).not.toContain('heading "Hello Pyro"');

    // Stateful fill + click using @eN syntax.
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
    expect(fs.readFileSync(pdfPath).subarray(0, 5).toString('ascii')).toBe('%PDF-');

    const pngPath = path.join(sessionDir, 'demo.png');
    const pngRes = await runCli(['screenshot', pngPath]);
    expect(pngRes.stdout.trim()).toBe(pngPath);
    expect(fs.readFileSync(pngPath).subarray(1, 4).toString('ascii')).toBe('PNG');

    const sessions = await runCli(['sessions', '--json']);
    const parsedSessions = JSON.parse(sessions.stdout) as { ok: boolean; sessions: { session: string }[] };
    expect(parsedSessions.ok).toBe(true);
    expect(parsedSessions.sessions.some((s) => s.session === session)).toBe(true);

    const closed = await runCli(['close', '--json']);
    const parsedClosed = JSON.parse(closed.stdout) as { ok: boolean; closed: string[] };
    expect(parsedClosed.ok).toBe(true);
    expect(parsedClosed.closed).toContain(session);
  }, 60_000);
});
