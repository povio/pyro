import assert from 'node:assert/strict';
import test from 'node:test';
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { PLATFORMS, pinsFor } from './platforms.mjs';
import { checkTarballs } from './check-tarballs.mjs';

/** Packs a fake package: `manifest` plus `files` ({ path: mode }). */
function pack(out, filename, manifest, files = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'pyro-tarball-'));
  try {
    mkdirSync(join(dir, 'package'));
    writeFileSync(join(dir, 'package/package.json'), JSON.stringify(manifest));
    for (const [path, mode] of Object.entries(files)) {
      mkdirSync(join(dir, 'package', path, '..'), { recursive: true });
      writeFileSync(join(dir, 'package', path), 'x');
      chmodSync(join(dir, 'package', path), mode);
    }
    execFileSync('tar', ['-czf', join(out, filename), '-C', dir, 'package']);
  } finally { rmSync(dir, { recursive: true, force: true }); }
}

const icu = prefix => ({ [`${prefix}lib/libicuuc.so.74`]: 0o644, [`${prefix}lib/libicui18n.so.74`]: 0o644, [`${prefix}lib/libicudata.so.74`]: 0o644 });

/** The whole package as released today: every browser under native/. */
function bundled(version, { main = {}, pyroMode = 0o755, skip = () => false } = {}) {
  const out = mkdtempSync(join(tmpdir(), 'pyro-tarballs-'));
  const files = { 'dist/cli.js': 0o755 };
  for (const p of PLATFORMS) {
    if (skip(p)) continue;
    files[`native/${p.id}/pyro`] = pyroMode;
    if (p.os === 'linux') Object.assign(files, icu(`native/${p.id}/`));
  }
  pack(out, `povio-pyro-${version}.tgz`, { name: '@povio/pyro', version, ...main }, files);
  return out;
}

/** The four platform tarballs; `thin` adds the JavaScript-only @povio/pyro. */
function platforms(version, { thin, platform = () => ({}), pyroMode = 0o755 } = {}) {
  const out = mkdtempSync(join(tmpdir(), 'pyro-tarballs-'));
  if (thin) pack(out, `povio-pyro-${version}.tgz`, { name: '@povio/pyro', version, optionalDependencies: pinsFor(version), ...thin }, { 'dist/cli.js': 0o755 });
  for (const p of PLATFORMS) {
    pack(out, `povio-pyro-${p.id}-${version}.tgz`, { name: p.name, version, os: [p.os], cpu: [p.cpu], ...(p.libc ? { libc: [p.libc] } : {}), ...platform(p) }, { pyro: pyroMode, ...(p.os === 'linux' ? icu('') : {}) });
  }
  return out;
}

const cleanup = (out, run) => { try { run(); } finally { rmSync(out, { recursive: true, force: true }); } };

test('bundled: one tarball with the four browsers under native/ and no optionalDependencies passes', () => {
  const out = bundled('1.2.3');
  cleanup(out, () => assert.deepEqual(checkTarballs(out).checked, ['povio-pyro-1.2.3.tgz']));
});

test('bundled: a missing or non-executable browser, missing ICU, optionalDependencies or a second tarball fails', () => {
  const cases = [
    [{ skip: p => p.id === 'darwin-x64' }, /native\/darwin-x64\/pyro is missing/],
    [{ pyroMode: 0o644 }, /not executable/],
    [{ main: { optionalDependencies: pinsFor('1.2.3') } }, /must not have optionalDependencies/],
  ];
  for (const [options, message] of cases) {
    const out = bundled('1.2.3', options);
    cleanup(out, () => assert.throws(() => checkTarballs(out), message));
  }
  const extra = bundled('1.2.3');
  cleanup(extra, () => {
    pack(extra, 'povio-pyro-linux-x64-1.2.3.tgz', { name: '@povio/pyro-linux-x64', version: '1.2.3' });
    assert.throws(() => checkTarballs(extra), /unexpected tarballs/);
  });
});

test('bundled: ICU libraries beside the Linux browsers are required', () => {
  const out = mkdtempSync(join(tmpdir(), 'pyro-tarballs-'));
  const files = { 'dist/cli.js': 0o755 };
  for (const p of PLATFORMS) files[`native/${p.id}/pyro`] = 0o755;
  pack(out, 'povio-pyro-1.2.3.tgz', { name: '@povio/pyro', version: '1.2.3' }, files);
  cleanup(out, () => assert.throws(() => checkTarballs(out), /native\/linux-arm64\/lib\/libicuuc/));
});

test('platform: the thin package and four platform tarballs at one version pass', () => {
  const out = platforms('1.2.3', { thin: {} });
  cleanup(out, () => assert.equal(checkTarballs(out, { layout: 'platform' }).checked.length, 5));
});

test('platform: a platform package at another version, a loose or missing pin, native/ in the thin package, a non-executable browser fail', () => {
  const cases = [
    [{ platform: p => (p.id === 'linux-x64' ? { version: '1.2.4' } : {}) }, /linux-x64-1\.2\.3\.tgz is at 1\.2\.4/],
    [{ thin: { optionalDependencies: { ...pinsFor('1.2.3'), '@povio/pyro-linux-x64': '^1.2.3' } } }, /not exactly the four platform packages/],
    [{ thin: { optionalDependencies: undefined } }, /not exactly the four platform packages/],
    [{ pyroMode: 0o644 }, /not executable/],
    [{ platform: p => (p.id === 'linux-arm64' ? { libc: undefined } : {}) }, /libc is undefined/],
    [{ platform: p => (p.id === 'darwin-x64' ? { cpu: ['arm64'] } : {}) }, /os\/cpu/],
  ];
  for (const [options, message] of cases) {
    const out = platforms('1.2.3', { thin: {}, ...options });
    cleanup(out, () => assert.throws(() => checkTarballs(out, { layout: 'platform' }), message));
  }
  const withNative = mkdtempSync(join(tmpdir(), 'pyro-tarballs-'));
  pack(withNative, 'povio-pyro-1.2.3.tgz', { name: '@povio/pyro', version: '1.2.3', optionalDependencies: pinsFor('1.2.3') }, { 'dist/cli.js': 0o755, 'native/darwin-arm64/pyro': 0o755 });
  cleanup(withNative, () => assert.throws(() => checkTarballs(withNative, { layout: 'platform' }), /ships native\//));
});

test('platform: a missing platform tarball fails unless --only leaves it out; a whole package is not a thin one', () => {
  const out = platforms('1.2.3', { thin: {} });
  cleanup(out, () => {
    rmSync(join(out, 'povio-pyro-darwin-x64-1.2.3.tgz'));
    assert.throws(() => checkTarballs(out, { layout: 'platform' }), /missing povio-pyro-darwin-x64-1\.2\.3\.tgz/);
    assert.equal(checkTarballs(out, { layout: 'platform', only: ['darwin-arm64', 'linux-arm64', 'linux-x64'] }).checked.length, 4);
  });
  const whole = bundled('1.2.3');
  cleanup(whole, () => assert.throws(() => checkTarballs(whole, { layout: 'platform' }), /ships native\/|not exactly/));
});

test('platforms: just the four platform tarballs (the additive job) at one version', () => {
  const out = platforms('1.2.3');
  cleanup(out, () => {
    const result = checkTarballs(out, { layout: 'platforms', version: '1.2.3' });
    assert.equal(result.checked.length, 4);
    assert.equal(result.version, '1.2.3');
    assert.throws(() => checkTarballs(out, { layout: 'platforms', version: '1.2.4' }), /missing povio-pyro-darwin-arm64-1\.2\.4/);
    pack(out, 'povio-pyro-1.2.3.tgz', { name: '@povio/pyro', version: '1.2.3' });
    assert.throws(() => checkTarballs(out, { layout: 'platforms', version: '1.2.3' }), /unexpected tarballs/);
  });
});

test('an unknown layout is refused', () => {
  const out = bundled('1.2.3');
  cleanup(out, () => assert.throws(() => checkTarballs(out, { layout: 'fat' }), /unknown layout/));
});
