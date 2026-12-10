// WPT's own server (`wpt serve`, Python) for run.mjs --server wptserve, and the forward proxy that lets the browser
// reach its hosts without /etc/hosts: README "wptserve".
//
// wptserve serves every origin a test names (web-platform.test, www/www1/www2 and the IDN subdomains, the
// not-web-platform.test alternate host; http, https with WPT's test certificates, ws, wss) and runs the Python
// handlers, substitutions and pipes. It binds 127.0.0.1 (`server_host`), so it needs no hosts file, and the browser
// reaches the names through proxy(): every context gets it as its proxyServer, and it connects whatever host a request
// names to 127.0.0.1 on the same port (wptrunner gives Chrome the same mapping as --host-resolver-rules).
// testharnessreport.js is ours (window.report), as wptrunner serves its own, by a file alias.
//
// Needs Python 3.9+ with tools/serve/requirements.txt (WPT_PYTHON=/path/to/python; default: the venv
// fetch-wpt.sh --venv made in the checkout, else python3).
import { spawn, spawnSync } from 'node:child_process';
import crypto from 'node:crypto';
import dgram from 'node:dgram';
import fs from 'node:fs';
import http from 'node:http';
import https from 'node:https';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { pipeline } from 'node:stream';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
export const BROWSER_HOST = 'web-platform.test';

const openServer = () => new Promise((resolve, reject) => {
  const s = net.createServer();
  s.once('error', reject);
  s.listen(0, '127.0.0.1', () => resolve(s));
});

// A free UDP port (WebTransport over HTTP/3 is QUIC).
const freeUdpPort = () => new Promise((resolve, reject) => {
  const s = dgram.createSocket('udp4');
  s.once('error', reject);
  s.bind(0, '127.0.0.1', () => { const { port } = s.address(); s.close(() => resolve(port)); });
});

// Whether this interpreter has aioquic (tools/webtransport/requirements.txt), which wptserve's WebTransport server
// needs. Without it the server is not started (wptserve would only log that it failed) and the pages that connect fail.
function hasAioquic(py) {
  return spawnSync(py, ['-c', 'import aioquic'], { stdio: 'ignore' }).status === 0;
}

export function pythonFor(wpt) {
  if (process.env.WPT_PYTHON) return process.env.WPT_PYTHON;
  const venv = path.join(wpt, '.git', 'pyro-venv', 'bin', 'python');
  return fs.existsSync(venv) ? venv : 'python3';
}

// What `lsof` lists for listening TCP sockets with -F pn (`p<pid>` lines, then `n<addr>:<port>` lines): the ports.
export function listeningPorts(lsofOutput) {
  const ports = new Set();
  for (const line of lsofOutput.split('\n')) {
    const m = line.match(/^n.*:(\d+)$/);
    if (m) ports.add(Number(m[1]));
  }
  return ports;
}
// The TCP ports processes of the process group `pgid` listen on (wptserve starts one process per server).
function ownedPorts(pgid) {
  const r = spawnSync('lsof', ['-nP', '-a', '-g', String(pgid), '-iTCP', '-sTCP:LISTEN', '-F', 'pn'], { encoding: 'utf8' });
  // No lsof: unknown (null); the token check still proves the http and https servers are this run's.
  return r.error ? null : listeningPorts(r.stdout ?? '');
}

// The UDP ports processes of the process group `pgid` hold (the WebTransport server).
function ownedUdpPorts(pgid) {
  const r = spawnSync('lsof', ['-nP', '-a', '-g', String(pgid), '-iUDP', '-F', 'pn'], { encoding: 'utf8' });
  return r.error ? null : listeningPorts(r.stdout ?? '');
}

// GET `pathname` from 127.0.0.1:`port` as `host` (https: WPT's test certificate, not checked). Resolves the body, or
// null on any failure or a status other than 200.
function fetchLocal(port, host, pathname, { tls = false, timeout = 5000 } = {}) {
  return new Promise((resolve) => {
    const req = (tls ? https : http).get({ host: '127.0.0.1', port, path: pathname, headers: { host: `${host}:${port}` }, servername: tls ? host : undefined, rejectUnauthorized: false, agent: false }, (res) => {
      let body = '';
      res.setEncoding('utf8');
      res.on('data', (d) => { body += d; });
      res.on('end', () => resolve(res.statusCode === 200 ? body : null));
      res.on('error', () => resolve(null));
    });
    req.on('error', () => resolve(null));
    req.setTimeout(timeout, () => { req.destroy(); resolve(null); });
  });
}

const PORT_NAMES = ['http', 'http2', 'https', 'https2', 'httpLocal', 'httpPublic', 'httpsLocal', 'httpsPublic', 'ws', 'wss', 'h2'];

// Allocates distinct free TCP ports for all PORT_NAMES (holding all temporary sockets open simultaneously so the OS
// cannot reuse an ephemeral port across probes) plus a free UDP port for WebTransport. Preserves any ports in `first`.
export async function allocatePorts(first = null) {
  const ports = first ? { ...first } : {};
  const used = new Set(PORT_NAMES.map((k) => ports[k]).filter((p) => p != null));
  const servers = [];
  try {
    for (const k of PORT_NAMES) {
      if (ports[k] != null) continue;
      for (;;) {
        const s = await openServer();
        servers.push(s);
        const { port } = s.address();
        if (!used.has(port)) {
          used.add(port);
          ports[k] = port;
          break;
        }
      }
    }
  } finally {
    await Promise.all(servers.map((s) => new Promise((r) => s.close(() => r()))));
  }
  ports.wt ??= await freeUdpPort();
  return ports;
}

export function readLogTail(logFile, maxLines = 60) {
  try {
    const lines = fs.readFileSync(logFile, 'utf8').split(/\r?\n/).filter(Boolean);
    return lines.slice(-maxLines).join('\n');
  } catch {
    return '';
  }
}

// Starts wptserve on free ports. Resolves { ports, base, stop, alive, onExit, logFile } once it is serving: its
// http and https servers answer this run's token (a file only this run's config aliases, so a listener of another
// run, which may have taken a port between the probe and Python's bind, cannot pass), and every port is listened on
// by its own process group. A clash (a port taken, the server exiting) starts again on new ports, up to 3 times.
// The server's process group dies with the runner: stop() on any exit of the runner, and a watchdog process that
// ends the group once the runner's pid is gone (a runner killed with SIGKILL, a cancelled CI job).
// `options.ports` (tests): the ports of the first attempt.
export async function startWptserve(wpt, { log = process.stderr, ports: first = null } = {}) {
  let lastError;
  for (let attempt = 0; attempt < 3; attempt++) {
    const ports = await allocatePorts(attempt === 0 ? first : null);
    try { return await startOnce(wpt, ports, log); } catch (e) {
      lastError = e;
      log.write?.(`wptserve: ${e.message}; starting again on new ports\n`);
    }
  }
  throw lastError;
}

async function startOnce(wpt, ports, log) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'pyro-wptserve-'));
  const token = crypto.randomBytes(16).toString('hex');
  const tokenPath = `/pyro-run-${token}/token.txt`;
  fs.mkdirSync(path.join(dir, 'token'));
  fs.writeFileSync(path.join(dir, 'token', 'token.txt'), token);
  const py = pythonFor(wpt);
  // WebTransport over HTTP/3 (`webtransport-h3`): one UDP port, and the server only with its flag.
  const webtransport = hasAioquic(py);
  const config = {
    browser_host: BROWSER_HOST,
    server_host: '127.0.0.1',
    check_subdomains: false,
    ports: {
      http: [ports.http, ports.http2], https: [ports.https, ports.https2],
      'http-local': [ports.httpLocal], 'http-public': [ports.httpPublic],
      'https-local': [ports.httpsLocal], 'https-public': [ports.httpsPublic],
      // Exactly one h2 port: wptserve starts its HTTP/2 server (TLS, ALPN h2, RFC 8441 websockets) for it, and
      // `{{ports[h2][0]}}` (websockets/constants.sub.js) substitutes to it.
      ws: [ports.ws], wss: [ports.wss], h2: [ports.h2], 'webtransport-h3': webtransport ? [ports.wt] : [], dns: [],
    },
    aliases: [
      { 'url-path': '/resources/testharnessreport.js', 'local-dir': HERE },
      // testdriver's vendor half (testdriver-vendor.js, testdriver.mjs), as wptrunner serves Chrome's.
      { 'url-path': '/resources/testdriver-vendor.js', 'local-dir': HERE },
      // This run's token: readiness and liveness ask for it (see startWptserve).
      { 'url-path': `/pyro-run-${token}/`, 'local-dir': path.join(dir, 'token') },
    ],
  };
  const cfg = path.join(dir, 'config.json');
  fs.writeFileSync(cfg, JSON.stringify(config));
  // Without the venv wptserve still starts on python3, but a handler that imports its requirements fails.
  if (py === 'python3') log.write?.(`wptserve: no venv in ${wpt} and no WPT_PYTHON; using python3 (handlers that need tools/serve/requirements.txt fail: bench/wpt/fetch-wpt.sh --venv ${wpt})\n`);
  // `wpt serve` would make its own venv; the server needs only its requirements, so run serve.py's entry directly.
  const child = spawn(py, [path.join(wpt, 'wpt'), '--venv', path.dirname(path.dirname(py)), '--skip-venv-setup',
    'serve', '--config', cfg, ...(webtransport ? ['--webtransport-h3'] : [])], { cwd: wpt, stdio: ['ignore', 'pipe', 'pipe'], detached: true });
  const out = fs.createWriteStream(path.join(dir, 'serve.log'));
  child.stdout.pipe(out); child.stderr.pipe(out);
  let exited = null, stopped = false;
  const exitListeners = [];
  child.once('exit', (code) => { exited = code ?? 'signal'; if (!stopped) for (const f of exitListeners) f(exited); });
  function stop() {
    stopped = true;
    // serve.py starts a process per server: kill the group.
    try { process.kill(-child.pid, 'SIGTERM'); } catch {}
  }
  process.once('exit', stop);
  // The watchdog: a shell that ends the server's group once this runner is gone, or exits with the group.
  spawn('/bin/sh', ['-c', `while kill -0 ${process.pid} 2>/dev/null && kill -0 -${child.pid} 2>/dev/null; do sleep 2; done; kill -TERM -${child.pid} 2>/dev/null`],
    { stdio: 'ignore', detached: true }).unref();
  const logFile = path.join(dir, 'serve.log');
  const base = `http://${BROWSER_HOST}:${ports.http}`;
  const deadline = Date.now() + 60000;
  for (;;) {
    if (exited !== null) {
      const tail = readLogTail(logFile);
      throw new Error(`wptserve exited (${exited}); log: ${logFile}${tail ? `\n${tail}` : ''}`);
    }
    const ok = (await fetchLocal(ports.http, BROWSER_HOST, tokenPath, { timeout: 2000 })) === token
      && (await fetchLocal(ports.https, BROWSER_HOST, tokenPath, { tls: true, timeout: 2000 })) === token;
    if (ok) {
      const owned = ownedPorts(child.pid);
      const foreign = owned ? PORT_NAMES.filter((k) => !owned.has(ports[k])) : [];
      // The WebTransport server starts after the others: its UDP port is held once it listens.
      const udp = webtransport ? ownedUdpPorts(child.pid) : null;
      if (udp && !udp.has(ports.wt)) foreign.push(`webtransport ${ports.wt}`);
      if (!foreign.length) break;
      // Each server is a process of its own and some start later; a port another process holds stays foreign.
      if (Date.now() > deadline - 50000) { stop(); throw new Error(`ports not held by this wptserve: ${foreign.map((k) => (ports[k] ? `${k} ${ports[k]}` : k)).join(', ')}; log: ${logFile}`); }
    }
    if (Date.now() > deadline) { stop(); throw new Error(`wptserve did not answer this run's token in 60 s; log: ${logFile}`); }
    await new Promise((r) => setTimeout(r, 250));
  }
  log.write?.(`wptserve on ${base} (log ${logFile})\n`);
  return {
    ports, base, stop, logFile, pid: child.pid,
    // Whether this run's server still answers (its token, over http).
    alive: async () => exited === null && (await fetchLocal(ports.http, BROWSER_HOST, tokenPath)) === token,
    // `f(code)` when the server exits without stop().
    onExit: (f) => { if (exited !== null && !stopped) f(exited); else exitListeners.push(f); },
  };
}

// A raw TCP forward proxy (absolute-URI HTTP requests, WebSocket upgrades, and CONNECT tunnels) that sends every
// request to 127.0.0.1 on the port it names: the browser's host mapping. Resolves { port, close }.
// Every request and response byte (header case, control characters, `.asis` bare-LF heads, duplicate Content-Length,
// unknown methods, 0x00 header bytes) reaches wptserve and the browser verbatim, and each browser TCP connection maps
// 1:1 to an upstream TCP connection so connection-pool and 421-retry tests observe the browser's real connections.
//
// `defaultHttps`: wptserve's https port, which a tunnel to the default https port (443) reaches. A test that needs
// what wptrunner gives Chrome with `<meta name=pac content=/fedcm/support/proxy.sub.pac>` (FedCM's well-known file is
// at the default port of the identity provider's site: https://<site>/.well-known/web-identity) gets it for every page.
export function startProxy({ defaultHttps, https2 } = {}) {
  const server = net.createServer((sock) => {
    let mode = 'head'; // 'head' | 'body' | 'chunk-size' | 'chunk-data' | 'chunk-crlf' | 'chunk-trailer' | 'tunnel'
    let buf = Buffer.alloc(0);
    let remaining = 0;
    let up = null;
    let upPort = null;
    let upGotData = false;
    let asisPending = false;
    let asisSeen = Buffer.alloc(0);

    const destroyAll = () => { if (up) up.destroy(); sock.destroy(); };
    sock.on('error', destroyAll);
    sock.on('close', () => { if (up) up.destroy(); });

    const connectUpstream = (port) => {
      if (up && upPort === port && !up.destroyed && up.writable) return up;
      if (up) {
        const old = up;
        up = null;
        old.removeAllListeners();
        old.on('error', () => {});
        old.destroy();
      }
      upPort = port;
      upGotData = false;
      const conn = net.connect(port, '127.0.0.1');
      up = conn;
      conn.on('data', (c) => {
        if (conn !== up) return;
        upGotData = true;
        if (asisPending) {
          asisSeen = Buffer.concat([asisSeen, c]);
          if (/\r?\n\r?\n/.test(asisSeen.latin1Slice(0, Math.min(asisSeen.length, 65536)))) {
            asisPending = false;
            if (sock.writable) sock.write(asisSeen);
            asisSeen = Buffer.alloc(0);
          }
          return;
        }
        if (sock.writable) sock.write(c);
      });
      conn.on('end', () => {
        if (conn !== up) return;
        if (asisPending && asisSeen.length && sock.writable) {
          asisPending = false;
          sock.write(Buffer.concat([asisSeen, Buffer.from(asisSeen[asisSeen.length - 1] === 0x0a ? '\n' : '\r\n\r\n')]));
          asisSeen = Buffer.alloc(0);
        }
        sock.end();
      });
      conn.on('error', () => {
        if (conn !== up) return;
        if (!upGotData && sock.writable) {
          sock.end('HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\nconnection: close\r\n\r\n');
        } else {
          sock.destroy();
        }
      });
      return conn;
    };

    const startConnect = (target) => {
      const colon = target.lastIndexOf(':');
      const asked = colon > 0 ? (Number(target.slice(colon + 1)) || 443) : 443;
      // The default https port reaches wptserve only for the test server's own host names, which is what wptrunner's
      // FedCM PAC is for (the well-known file of web-platform.test). Any other host at 443 stays unreachable, as it is
      // for a page without that PAC: a page that points a script or frame at https://example.test/ must get a network
      // error, not wptserve's 404 body (WPT trusted-types/HTMLElement-generic).
      const host = (colon > 0 ? target.slice(0, colon) : target).toLowerCase();
      const ours = /(^|\.)(not-)?web-platform\.test$/.test(host);
      const port = asked === 443 && defaultHttps && ours ? defaultHttps : asked === 8444 && https2 && ours ? https2 : asked;
      mode = 'tunnel';
      sock.removeListener('data', onData);
      let open = false;
      const conn = net.connect(port, '127.0.0.1', () => {
        open = true;
        if (!sock.writable) { conn.destroy(); return; }
        sock.write('HTTP/1.1 200 Connection Established\r\n\r\n');
        if (buf.length) { conn.write(buf); buf = Buffer.alloc(0); }
        conn.pipe(sock);
        sock.pipe(conn);
      });
      up = conn;
      conn.on('error', () => {
        if (!open && sock.writable) sock.end('HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\n\r\n');
        else destroyAll();
      });
    };

    const onData = (chunk) => {
      buf = buf.length ? Buffer.concat([buf, chunk]) : chunk;
      for (;;) {
        if (mode === 'tunnel') {
          if (buf.length && up && up.writable) { up.write(buf); buf = Buffer.alloc(0); }
          return;
        }
        if (mode === 'head') {
          const end = buf.indexOf('\r\n\r\n');
          if (end < 0) return;
          const headStr = buf.latin1Slice(0, end);
          buf = buf.subarray(end + 4);
          const firstNl = headStr.indexOf('\r\n');
          const reqLine = firstNl < 0 ? headStr : headStr.slice(0, firstNl);
          const m = /^([!#$%&'*+.^_`|~0-9A-Za-z-]+) (\S+) (HTTP\/\d+\.\d+)$/.exec(reqLine);
          if (!m) {
            if (sock.writable) sock.end('HTTP/1.1 400 Bad Request\r\nconnection: close\r\ncontent-length: 0\r\n\r\n');
            else sock.destroy();
            return;
          }
          const [, method, target, version] = m;
          if (method === 'CONNECT') { startConnect(target); return; }

          const rawLines = firstNl < 0 ? [] : headStr.slice(firstNl + 2).split('\r\n');
          let hostHdr = '';
          let isUpgrade = false;
          let isChunked = false;
          let contentLength = 0;
          const outLines = [];
          for (const line of rawLines) {
            const c = line.indexOf(':');
            if (c <= 0) { outLines.push(line); continue; }
            const name = line.slice(0, c);
            const lower = name.toLowerCase();
            if (lower === 'proxy-connection' || lower === 'proxy-authorization') continue;
            const rest = line.slice(c + 1);
            const trimmed = rest.trim();
            if (lower === 'host') hostHdr = trimmed;
            else if (lower === 'upgrade') isUpgrade = true;
            else if (lower === 'transfer-encoding' && /chunked/i.test(trimmed)) isChunked = true;
            else if (lower === 'content-length') { const n = Number(trimmed); if (Number.isFinite(n) && n > 0) contentLength = n; }
            outLines.push(rest.length === 0 ? `${name}: ` : line);
          }

          let u;
          try {
            u = target.startsWith('/') ? new URL(target, `http://${hostHdr || 'localhost'}`) : new URL(target);
          } catch {
            if (sock.writable) sock.end('HTTP/1.1 400 Bad Request\r\nconnection: close\r\ncontent-length: 0\r\n\r\n');
            else sock.destroy();
            return;
          }
          const port = Number(u.port) || 80;
          const originTarget = u.pathname + u.search;
          asisPending = u.pathname.endsWith('.asis');
          asisSeen = Buffer.alloc(0);

          const conn = connectUpstream(port);
          const rewritten = `${method} ${originTarget} ${version}\r\n${outLines.join('\r\n')}\r\n\r\n`;
          conn.write(Buffer.from(rewritten, 'latin1'));

          if (isUpgrade) {
            mode = 'tunnel';
            sock.removeListener('data', onData);
            if (buf.length) { conn.write(buf); buf = Buffer.alloc(0); }
            sock.pipe(conn);
            return;
          }
          if (isChunked) {
            mode = 'chunk-size';
            continue;
          }
          if (contentLength > 0) {
            remaining = contentLength;
            mode = 'body';
            continue;
          }
          continue;
        }
        if (mode === 'body') {
          if (!buf.length) return;
          const take = Math.min(buf.length, remaining);
          if (up && up.writable) up.write(buf.subarray(0, take));
          buf = buf.subarray(take);
          remaining -= take;
          if (remaining === 0) mode = 'head';
          continue;
        }
        if (mode === 'chunk-size') {
          const nl = buf.indexOf('\r\n');
          if (nl < 0) return;
          const line = buf.latin1Slice(0, nl);
          const size = parseInt(line.split(';')[0].trim(), 16);
          if (up && up.writable) up.write(buf.subarray(0, nl + 2));
          buf = buf.subarray(nl + 2);
          if (!Number.isFinite(size) || size === 0) {
            mode = 'chunk-trailer';
          } else {
            remaining = size;
            mode = 'chunk-data';
          }
          continue;
        }
        if (mode === 'chunk-data') {
          if (!buf.length) return;
          const take = Math.min(buf.length, remaining);
          if (up && up.writable) up.write(buf.subarray(0, take));
          buf = buf.subarray(take);
          remaining -= take;
          if (remaining === 0) mode = 'chunk-crlf';
          continue;
        }
        if (mode === 'chunk-crlf') {
          if (buf.length < 2) return;
          if (up && up.writable) up.write(buf.subarray(0, 2));
          buf = buf.subarray(2);
          mode = 'chunk-size';
          continue;
        }
        if (mode === 'chunk-trailer') {
          const nl = buf.indexOf('\r\n');
          if (nl < 0) return;
          if (up && up.writable) up.write(buf.subarray(0, nl + 2));
          buf = buf.subarray(nl + 2);
          if (nl === 0) mode = 'head';
          continue;
        }
      }
    };

    sock.on('data', onData);
  });
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve({ port: server.address().port, close: () => server.close() })));
}
