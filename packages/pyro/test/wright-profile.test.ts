// `use.pyroProfile`: tests start from a fork of a profile prepared on a running `pyro serve --fork`.
import { expect, test } from 'bun:test';
import { join } from 'node:path';
import { Pyro, evaluate } from '../src/index';

const bin = process.env.PYRO_BIN ?? join(import.meta.dir, '../../../target/test-fast/pyro');
const spec = join(import.meta.dir, 'wright-profile/profile.pw.ts');

function app() {
  const hits = { home: 0, other: 0 };
  const server = Bun.serve({
    port: 0,
    fetch(req) {
      const path = new URL(req.url).pathname;
      if (path === '/api/data') return Response.json({ n: 1 });
      if (path === '/other') {
        hits.other++;
        return new Response('<h1>Other</h1>', { headers: { 'content-type': 'text/html' } });
      }
      hits.home++;
      return new Response('<h1>Home</h1>', { headers: { 'content-type': 'text/html' } });
    },
  });
  return { hits, server, url: `http://127.0.0.1:${server.port}` };
}

async function run(env: Record<string, string>, file = spec) {
  const proc = Bun.spawn(['bun', 'test', file], { env: { ...process.env, NO_COLOR: '1', PYRO_BIN: bin, ...env }, stdout: 'pipe', stderr: 'pipe' });
  const [out, err, code] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text(), proc.exited]);
  return { code, out: out + err };
}

test('tests start from a fork of the profile: the app loads once, the viewport is the test\'s', async () => {
  const site = app();
  const launcher = await Pyro.launch({ bin, args: ['--fork'] });
  try {
    const { profileId } = await launcher.cdp.send('Pyro.registerPreparedPage', {
      url: `${site.url}/`,
      viewport: { width: 1280, height: 900 },
      setup: [evaluate('window.signedIn = true; localStorage.setItem("token", "t-1")').toStep()],
    });
    for (let i = 0; i < 400; i++) {
      const s = await launcher.cdp.send('Pyro.preparedProfileStatus', { profileId });
      if (s.state === 'ready') break;
      if (s.state === 'failed') throw new Error(s.error);
      await Bun.sleep(10);
    }
    const loads = site.hits.home;
    expect(loads).toBe(1);
    const r = await run({ PYRO_WS: launcher.wsEndpoint, PYRO_PROFILE: String(profileId), APP_URL: site.url });
    expect(r.out).toContain('7 pass');
    expect(r.code).toBe(0);
    // Seven tests, and the app's document was still requested once, by the profile's boot.
    expect(site.hits.home).toBe(1);
  } finally {
    launcher.close();
    site.server.stop(true);
  }
}, 60000);

test('pyroProfile without a server says what it needs', async () => {
  const site = app();
  try {
    const r = await run({ PYRO_PROFILE: '1', APP_URL: site.url, PYRO_WS: '' });
    expect(r.code).not.toBe(0);
    expect(r.out).toContain('pyroProfile needs a running `pyro serve --fork`');
  } finally {
    site.server.stop(true);
  }
}, 60000);
