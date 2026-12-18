// Stateful background daemon for Pyro's native agent CLI (`pyro open`,
// `pyro snapshot`, `pyro click`, ...). One daemon per named session keeps a
// `createBrowserTools()` instance alive across CLI invocations over loopback
// HTTP with a per-session bearer token stored in a 0600 session file.
import { spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createBrowserTools, type BrowserToolsOptions } from '../agent/index.js';
import type { ToolResult } from '../agent/content.js';

export type SessionRecord = {
  session: string;
  pid: number;
  port: number;
  token: string;
  startedAt: string;
  outputDir: string;
};

export type DaemonRequest =
  | { type: 'ping' }
  | { type: 'status' }
  | { type: 'tool'; name: string; input: Record<string, unknown> }
  | { type: 'close' };

export type DaemonResponse =
  | { ok: true; status?: { session: string; pid: number; startedAt: string; tabs: { index: number; url: string; title: string; current: boolean }[] }; result?: ToolResult }
  | { ok: false; error: string };

const DEFAULT_IDLE_MS = 30 * 60 * 1000;

export function sessionName(raw?: string): string {
  const name = (raw ?? process.env.PYRO_SESSION ?? 'default').trim();
  if (!/^[A-Za-z0-9_.-]{1,64}$/.test(name)) {
    throw new Error(`invalid session name ${JSON.stringify(name)} (use letters, digits, "_", "-", ".")`);
  }
  return name;
}

export function sessionsDir(): string {
  if (process.env.PYRO_SESSION_DIR) return path.resolve(process.env.PYRO_SESSION_DIR);
  const uid = typeof process.getuid === 'function' ? process.getuid() : 'user';
  return path.join(os.tmpdir(), `pyro-sessions-${uid}`);
}

export function sessionFile(name: string): string {
  return path.join(sessionsDir(), `${name}.json`);
}

function ensureSessionsDir(): string {
  const dir = sessionsDir();
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  return dir;
}

export function readSession(name: string): SessionRecord | undefined {
  try {
    const raw = fs.readFileSync(sessionFile(name), 'utf8');
    const parsed = JSON.parse(raw) as SessionRecord;
    if (typeof parsed.port === 'number' && typeof parsed.token === 'string' && typeof parsed.pid === 'number') {
      return parsed;
    }
  } catch {
    // Missing or unreadable session file.
  }
  return undefined;
}

export function removeSessionFile(name: string, expectedPid?: number): void {
  const file = sessionFile(name);
  try {
    if (expectedPid !== undefined) {
      const current = readSession(name);
      if (current && current.pid !== expectedPid) return;
    }
    fs.unlinkSync(file);
  } catch {
    // Already removed.
  }
}

export function listSessionNames(): string[] {
  try {
    return fs
      .readdirSync(sessionsDir())
      .filter((f) => f.endsWith('.json'))
      .map((f) => f.slice(0, -5))
      .sort();
  } catch {
    return [];
  }
}

export async function sendRequest(record: SessionRecord, req: DaemonRequest, timeoutMs = 120_000): Promise<DaemonResponse> {
  const body = JSON.stringify(req);
  return new Promise<DaemonResponse>((resolve, reject) => {
    const httpReq = http.request(
      {
        host: '127.0.0.1',
        port: record.port,
        path: '/rpc',
        method: 'POST',
        headers: {
          'content-type': 'application/json',
          'content-length': Buffer.byteLength(body),
          authorization: `Bearer ${record.token}`,
        },
        timeout: timeoutMs,
      },
      (res) => {
        const chunks: Buffer[] = [];
        res.on('data', (chunk: Buffer) => chunks.push(chunk));
        res.on('end', () => {
          const text = Buffer.concat(chunks).toString('utf8');
          try {
            resolve(JSON.parse(text) as DaemonResponse);
          } catch {
            reject(new Error(`invalid daemon response (${res.statusCode}): ${text.slice(0, 200)}`));
          }
        });
      },
    );
    httpReq.on('timeout', () => {
      httpReq.destroy(new Error(`session ${record.session} timed out after ${timeoutMs} ms`));
    });
    httpReq.on('error', reject);
    httpReq.end(body);
  });
}

export async function isAlive(record: SessionRecord): Promise<boolean> {
  try {
    const res = await sendRequest(record, { type: 'ping' }, 2000);
    return res.ok;
  } catch {
    return false;
  }
}

/** Ensures a daemon is running for `name`, starting one in the background if needed. */
export async function ensureDaemon(
  name: string,
  options: BrowserToolsOptions,
  idleTimeoutMs?: number,
): Promise<SessionRecord> {
  const existing = readSession(name);
  if (existing && (await isAlive(existing))) return existing;
  if (existing) removeSessionFile(name, existing.pid);

  ensureSessionsDir();
  const dir = path.dirname(fileURLToPath(import.meta.url));
  // When bundled flat into dist/index-*.js, cli.js sits in the same dir; in dev/test under Bun, it is ../cli.ts.
  const candidates = [path.resolve(dir, 'cli.js'), path.resolve(dir, '../cli.js'), path.resolve(dir, '../cli.ts')];
  const entry = candidates.find((c) => fs.existsSync(c)) ?? candidates[0];
  const payload = Buffer.from(JSON.stringify({ session: name, options, idleTimeoutMs })).toString('base64url');
  const logFile = path.join(sessionsDir(), `${name}.start.log`);
  const logFd = fs.openSync(logFile, 'w', 0o600);
  const child = spawn(process.execPath, [entry, '__agent-daemon', payload], {
    detached: true,
    stdio: ['ignore', 'ignore', logFd],
    env: { ...process.env },
  });
  fs.closeSync(logFd);

  const readLog = () => {
    try { return fs.readFileSync(logFile, 'utf8').trim().slice(0, 4000); } catch { return ''; }
  };

  let exited: number | null = null;
  let spawnErr: Error | undefined;
  child.once('error', (e) => { spawnErr = e; });
  child.once('exit', (code) => { exited = code ?? 1; });

  const deadline = Date.now() + 15_000;
  while (Date.now() < deadline) {
    if (spawnErr) throw new Error(`failed to start session daemon: ${spawnErr.message}`);
    if (exited !== null) {
      const stderr = readLog();
      throw new Error(`session daemon exited with code ${exited}${stderr ? `: ${stderr}` : ''}`);
    }
    const rec = readSession(name);
    if (rec && rec.pid === child.pid && (await isAlive(rec))) {
      try { fs.unlinkSync(logFile); } catch { /* ignore */ }
      child.unref();
      return rec;
    }
    await new Promise((r) => setTimeout(r, 40));
  }
  try { child.kill('SIGTERM'); } catch { /* ignore */ }
  const stderr = readLog();
  throw new Error(`timed out starting session ${name}${stderr ? `: ${stderr}` : ''}`);
}

/** Runs the background daemon process (`pyro __agent-daemon <base64url>`). */
export async function runDaemon(payloadBase64: string): Promise<number> {
  const { session, options, idleTimeoutMs } = JSON.parse(
    Buffer.from(payloadBase64, 'base64url').toString('utf8'),
  ) as { session: string; options: BrowserToolsOptions; idleTimeoutMs?: number };

  ensureSessionsDir();
  const outputDir = options.outputDir ?? path.join(sessionsDir(), `${session}-output`);
  fs.mkdirSync(outputDir, { recursive: true, mode: 0o700 });
  const browser = createBrowserTools({ ...options, outputDir });
  const token = randomBytes(24).toString('hex');
  const startedAt = new Date().toISOString();
  const idleMs = idleTimeoutMs ?? (Number(process.env.PYRO_IDLE_TIMEOUT_MS) || DEFAULT_IDLE_MS);

  let closing = false;
  let idleTimer: ReturnType<typeof setTimeout> | undefined;

  const server = http.createServer((req, res) => {
    const reply = (status: number, body: DaemonResponse) => {
      const json = JSON.stringify(body);
      res.writeHead(status, { 'content-type': 'application/json', 'content-length': Buffer.byteLength(json) });
      res.end(json);
    };

    if (req.method !== 'POST' || req.url !== '/rpc') {
      reply(404, { ok: false, error: 'not found' });
      return;
    }
    if (req.headers.authorization !== `Bearer ${token}`) {
      reply(403, { ok: false, error: 'unauthorized' });
      return;
    }

    const chunks: Buffer[] = [];
    req.on('data', (chunk: Buffer) => chunks.push(chunk));
    req.on('end', () => {
      void (async () => {
        bumpIdle();
        let rpc: DaemonRequest;
        try {
          rpc = JSON.parse(Buffer.concat(chunks).toString('utf8')) as DaemonRequest;
        } catch {
          reply(400, { ok: false, error: 'invalid JSON' });
          return;
        }
        try {
          if (rpc.type === 'ping') {
            reply(200, { ok: true });
            return;
          }
          if (rpc.type === 'status') {
            const tabs = browser.session.tabs.map((t, index) => ({
              index,
              url: t.page.url(),
              title: '',
              current: t === browser.session.current,
            }));
            reply(200, { ok: true, status: { session, pid: process.pid, startedAt, tabs } });
            return;
          }
          if (rpc.type === 'tool') {
            const result = await browser.execute(rpc.name, rpc.input);
            bumpIdle();
            reply(200, { ok: true, result });
            return;
          }
          if (rpc.type === 'close') {
            reply(200, { ok: true });
            void shutdown();
            return;
          }
          reply(400, { ok: false, error: 'unknown request type' });
        } catch (e) {
          reply(500, { ok: false, error: e instanceof Error ? e.message : String(e) });
        }
      })();
    });
  });

  const shutdown = async () => {
    if (closing) return;
    closing = true;
    if (idleTimer) clearTimeout(idleTimer);
    removeSessionFile(session, process.pid);
    try { await browser.close(); } catch { /* ignore */ }
    await new Promise<void>((resolve) => server.close(() => resolve()));
    process.exit(0);
  };

  const bumpIdle = () => {
    if (idleTimer) clearTimeout(idleTimer);
    if (idleMs > 0) {
      idleTimer = setTimeout(() => { void shutdown(); }, idleMs);
      idleTimer.unref();
    }
  };

  process.on('SIGTERM', () => { void shutdown(); });
  process.on('SIGINT', () => { void shutdown(); });

  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => resolve());
  });

  const addr = server.address();
  if (!addr || typeof addr === 'string') {
    throw new Error('daemon failed to bind loopback port');
  }
  const record: SessionRecord = {
    session,
    pid: process.pid,
    port: addr.port,
    token,
    startedAt,
    outputDir,
  };
  const tmpFile = `${sessionFile(session)}.${process.pid}.tmp`;
  fs.writeFileSync(tmpFile, JSON.stringify(record), { mode: 0o600 });
  fs.renameSync(tmpFile, sessionFile(session));
  bumpIdle();

  // Keep running until shutdown().
  await new Promise<void>(() => {});
  return 0;
}
