import assert from 'node:assert/strict';
import test from 'node:test';
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync, existsSync } from 'node:fs';
import { spawnSync, execFileSync } from 'node:child_process';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';
import { PLATFORMS } from './platforms.mjs';

const script = fileURLToPath(new URL('./publish-platform-packages.sh', import.meta.url));

/**
 * Runs the script against a fake `npm`. `registry` maps a package name to how the fake behaves:
 *   { exists, versions: ['1.0.0'], publish: 'ok' | 'e404' | 'e403' | 'transient' | 'transient-once' }
 * Returns the script's status, output and the list of `npm publish` calls.
 */
function run(mode, registry) {
  const dir = mkdtempSync(join(tmpdir(), 'pyro-publish-'));
  try {
    const tarballs = join(dir, 'tarballs');
    mkdirSync(tarballs);
    for (const platform of PLATFORMS) {
      const pack = join(dir, platform.id, 'package');
      mkdirSync(pack, { recursive: true });
      writeFileSync(join(pack, 'package.json'), JSON.stringify({ name: platform.name, version: '1.0.0' }));
      execFileSync('tar', ['-czf', join(tarballs, `povio-pyro-${platform.id}-1.0.0.tgz`), '-C', join(dir, platform.id), 'package']);
    }
    const bin = join(dir, 'bin');
    mkdirSync(bin);
    writeFileSync(join(dir, 'registry.json'), JSON.stringify(registry));
    writeFileSync(join(bin, 'npm'), `#!/usr/bin/env node
const fs = require('fs');
const state = '${join(dir, 'registry.json')}';
const registry = JSON.parse(fs.readFileSync(state, 'utf8'));
const [cmd, ...args] = process.argv.slice(2);
const log = line => fs.appendFileSync('${join(dir, 'calls.log')}', line + '\\n');
if (cmd === 'view') {
  const spec = args[0];
  const at = spec.lastIndexOf('@');
  const name = at > 0 ? spec.slice(0, at) : spec;
  const version = at > 0 ? spec.slice(at + 1) : undefined;
  const entry = registry[name] ?? {};
  if (!entry.exists) { console.error('npm error code E404\\nnpm error 404 Not Found - GET https://registry.npmjs.org/' + name); process.exit(1); }
  if (entry.view === 'down') { console.error('npm error code ECONNRESET'); process.exit(1); }
  if (version && !(entry.versions ?? []).includes(version)) process.exit(0);
  console.log(version ?? name);
} else if (cmd === 'publish') {
  const tarball = args[0];
  const name = Object.keys(registry).find(key => tarball.includes(key.replace('@povio/', '')));
  const entry = registry[name];
  log('publish ' + name);
  const calls = fs.readFileSync('${join(dir, 'calls.log')}', 'utf8').split('\\n').filter(line => line === 'publish ' + name).length;
  if (entry.publish === 'e404') { console.error('npm error code E404\\nnpm error 404 Not Found - PUT https://registry.npmjs.org/' + name); process.exit(1); }
  if (entry.publish === 'e403') { console.error('npm error code E403\\nnpm error 403 Forbidden - PUT: trusted publisher not configured'); process.exit(1); }
  if (entry.publish === 'transient' || (entry.publish === 'transient-once' && calls === 1)) { console.error('npm error code E500\\nnpm error 500 Internal Server Error'); process.exit(1); }
  entry.versions = [...(entry.versions ?? []), '1.0.0'];
  fs.writeFileSync(state, JSON.stringify(registry));
}
`);
    chmodSync(join(bin, 'npm'), 0o755);
    const result = spawnSync('bash', [script, tarballs, mode], {
      encoding: 'utf8',
      cwd: dir,
      env: { ...process.env, PATH: `${bin}:${process.env.PATH}`, VERSION: '1.0.0', DIST_TAG: 'latest', NPM_PUBLISH_SLEEP: '0', GITHUB_STEP_SUMMARY: join(dir, 'summary.md') },
    });
    const calls = existsSync(join(dir, 'calls.log')) ? readFileSync(join(dir, 'calls.log'), 'utf8').split('\n').filter(Boolean) : [];
    return { status: result.status, output: result.stdout + result.stderr, calls, summary: existsSync(join(dir, 'summary.md')) ? readFileSync(join(dir, 'summary.md'), 'utf8') : '' };
  } finally { rmSync(dir, { recursive: true, force: true }); }
}

const all = override => Object.fromEntries(PLATFORMS.map(platform => [platform.name, { exists: true, publish: 'ok', ...(override[platform.id] ?? {}) }]));

test('optional: packages that exist are published', () => {
  const { status, calls, output } = run('optional', all({}));
  assert.equal(status, 0, output);
  assert.equal(calls.length, 4);
  assert.ok(!output.includes('::warning::'));
});

test('optional: packages that do not exist yet are skipped with a warning, no publish is attempted, exit 0', () => {
  const { status, calls, output, summary } = run('optional', all(Object.fromEntries(PLATFORMS.map(platform => [platform.id, { exists: false }]))));
  assert.equal(status, 0, output);
  assert.deepEqual(calls, []);
  assert.equal(output.match(/::warning::@povio\/pyro-[a-z0-9-]+@1\.0\.0 not published \(skipped\): the package does not exist/g).length, 4);
  assert.ok(!output.includes('::error::'));
  assert.match(summary, /skipped: @povio\/pyro-darwin-arm64/);
});

test('optional: a publish answered with 404 or 403 (no trusted publisher bound) is a per-package warning; the others still publish', () => {
  const { status, calls, output } = run('optional', all({ 'darwin-arm64': { publish: 'e404' }, 'linux-arm64': { publish: 'e403' } }));
  assert.equal(status, 0, output);
  assert.equal(calls.filter(call => call.includes('darwin-arm64') || call.includes('linux-arm64')).length, 2, 'one attempt each, no retries of a refusal');
  assert.ok(calls.includes('publish @povio/pyro-darwin-x64') && calls.includes('publish @povio/pyro-linux-x64'));
  assert.match(output, /::warning::@povio\/pyro-darwin-arm64@1\.0\.0 not published \(skipped\): npm refused the publish/);
  assert.match(output, /::warning::@povio\/pyro-linux-arm64@1\.0\.0 not published \(skipped\): npm refused the publish/);
  assert.ok(!output.includes('::error::'));
});

test('optional and strict: a version already on the registry is skipped without a publish', () => {
  for (const mode of ['optional', 'strict']) {
    const { status, calls, output } = run(mode, all(Object.fromEntries(PLATFORMS.map(platform => [platform.id, { versions: ['1.0.0'] }]))));
    assert.equal(status, 0, output);
    assert.deepEqual(calls, []);
    assert.match(output, /@povio\/pyro-linux-x64@1\.0\.0 is on the registry/);
  }
});

test('optional: a transient failure is retried once; one that never recovers is a warning and a skip, exit 0', () => {
  const once = run('optional', all({ 'linux-x64': { publish: 'transient-once' } }));
  assert.equal(once.status, 0, once.output);
  assert.equal(once.calls.filter(call => call.includes('linux-x64')).length, 2);
  const never = run('optional', all({ 'linux-x64': { publish: 'transient' } }));
  assert.equal(never.status, 0, never.output);
  assert.equal(never.calls.filter(call => call.includes('linux-x64')).length, 2);
  assert.match(never.output, /::warning::@povio\/pyro-linux-x64@1\.0\.0 not published \(skipped\)/);
  assert.ok(!never.output.includes('::error::'));
});

test('strict: a transient failure is retried; one that never recovers is an error after four attempts', () => {
  const once = run('strict', all({ 'linux-x64': { publish: 'transient-once' } }));
  assert.equal(once.status, 0, once.output);
  const never = run('strict', all({ 'linux-x64': { publish: 'transient' } }));
  assert.equal(never.status, 1);
  assert.equal(never.calls.filter(call => call.includes('linux-x64')).length, 4);
  assert.match(never.output, /::error::@povio\/pyro-linux-x64@1\.0\.0 was not published/);
});

test('strict: a missing package, a refused publish or a failed one is an error and exit 1; the others are still published', () => {
  for (const [override, message] of [
    [{ 'darwin-x64': { exists: false } }, /::error::@povio\/pyro-darwin-x64@1\.0\.0 is not on the registry/],
    [{ 'darwin-x64': { publish: 'e403' } }, /::error::@povio\/pyro-darwin-x64@1\.0\.0 is not on the registry/],
    [{ 'darwin-x64': { publish: 'transient' } }, /::error::@povio\/pyro-darwin-x64@1\.0\.0 was not published/],
  ]) {
    const { status, output, calls } = run('strict', all(override));
    assert.equal(status, 1, output);
    assert.match(output, message);
    assert.ok(calls.includes('publish @povio/pyro-linux-x64'));
  }
});

test('a registry lookup that fails for another reason than 404 does not make the package "missing"', () => {
  const { status, calls, output } = run('optional', all({ 'linux-x64': { view: 'down', publish: 'ok' } }));
  assert.equal(status, 0, output);
  assert.ok(calls.includes('publish @povio/pyro-linux-x64'));
});
