import { execFile } from 'node:child_process';
import { writeFile } from 'node:fs/promises';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';

const execFileAsync = promisify(execFile);
const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PYRO_BIN = path.resolve(__dirname, '../../target/release/pyro');
const AGENT_BROWSER_BIN = path.resolve(__dirname, 'node_modules/.bin/agent-browser');
const CHROME_BIN = `${process.env.HOME}/Library/Caches/ms-playwright/chromium_headless_shell-1217/chrome-headless-shell-mac-arm64/chrome-headless-shell`;
const OUT_PATH = process.argv.includes('--out')
  ? path.resolve(process.argv[process.argv.indexOf('--out') + 1])
  : null;

const HTML = `<!doctype html>
<html>
<head><title>Agent Bench</title></head>
<body>
  <h1>Agent Form</h1>
  <label for="name">Name</label>
  <input id="name" type="text" placeholder="Your name" />
  <button id="go" type="button" onclick="document.getElementById('status').textContent='Clicked ' + (document.getElementById('name').value || 'ok')">Submit</button>
  <div id="status" role="status">idle</div>
</body>
</html>`;

function median(arr) {
  const s = [...arr].sort((a, b) => a - b);
  return Number((s.length % 2 ? s[(s.length - 1) >> 1] : (s[s.length / 2 - 1] + s[s.length / 2]) / 2).toFixed(2));
}

async function runCli(bin, args, env = {}) {
  const t0 = performance.now();
  const { stdout } = await execFileAsync(bin, args, {
    env: { ...process.env, ...env },
    timeout: 20000,
  });
  return { ms: performance.now() - t0, stdout };
}

function extractButtonRef(snapshotText) {
  const m = snapshotText.match(/@e\d+/g);
  // Find line with button "Submit"
  for (const line of snapshotText.split('\n')) {
    if (/button/i.test(line) && /Submit/i.test(line)) {
      const ref = line.match(/@e\d+|ref=(e\d+)/);
      if (ref) return ref[1] ? `@${ref[1]}` : ref[0];
    }
  }
  return m?.[m.length - 1] ?? '@e2';
}

const server = http.createServer((req, res) => {
  res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
  res.end(HTML);
});
await new Promise((r) => server.listen(0, '127.0.0.1', r));
const { port } = server.address();
const url = `http://127.0.0.1:${port}/`;

async function benchTool(name, bin, extraFlags = [], env = {}) {
  const openTimes = [];
  const snapTimes = [];
  const clickTimes = [];
  const closeTimes = [];
  const coldTotalTimes = [];

  for (let i = 0; i < 3; i++) {
    const sess = `bench_${name}_${Date.now()}_${i}`;
    const sessArgs = ['--session', sess, ...extraFlags];
    const tAll = performance.now();
    const rOpen = await runCli(bin, [...sessArgs, 'open', url], env);
    const rSnap = await runCli(bin, [...sessArgs, 'snapshot', '-i'], env);
    const ref = extractButtonRef(rSnap.stdout);
    const rClick = await runCli(bin, [...sessArgs, 'click', ref], env);
    const rClose = await runCli(bin, [...sessArgs, 'close'], env);
    coldTotalTimes.push(performance.now() - tAll);
    openTimes.push(rOpen.ms);
    snapTimes.push(rSnap.ms);
    clickTimes.push(rClick.ms);
    closeTimes.push(rClose.ms);
  }

  // Warm loop inside one open session
  const warmSess = `bench_${name}_warm_${Date.now()}`;
  const warmArgs = ['--session', warmSess, ...extraFlags];
  await runCli(bin, [...warmArgs, 'open', url], env);
  const warmSnap = [];
  const warmClick = [];
  const r0 = await runCli(bin, [...warmArgs, 'snapshot', '-i'], env);
  const warmRef = extractButtonRef(r0.stdout);
  for (let i = 0; i < 5; i++) {
    warmSnap.push((await runCli(bin, [...warmArgs, 'snapshot', '-i'], env)).ms);
    warmClick.push((await runCli(bin, [...warmArgs, 'click', warmRef], env)).ms);
  }
  await runCli(bin, [...warmArgs, 'close'], env);

  return {
    tool: name,
    coldTotalMs: median(coldTotalTimes),
    openMs: median(openTimes),
    snapshotColdMs: median(snapTimes),
    clickColdMs: median(clickTimes),
    closeMs: median(closeTimes),
    snapshotWarmMs: median(warmSnap),
    clickWarmMs: median(warmClick),
  };
}

try {
  const results = [];
  results.push(await benchTool('pyro-cli', PYRO_BIN));
  results.push(await benchTool('agent-browser', AGENT_BROWSER_BIN, ['--executable-path', CHROME_BIN]));
  console.table(results);
  if (OUT_PATH) {
    await writeFile(OUT_PATH, JSON.stringify({ results }, null, 2));
  }
} finally {
  server.close();
}
