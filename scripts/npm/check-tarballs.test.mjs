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

function set(version, { thin = {}, platform = () => ({}), pyroMode = 0o755 } = {}) {
  const out = mkdtempSync(join(tmpdir(), 'pyro-tarballs-'));
  pack(out, `povio-pyro-${version}.tgz`, { name: '@povio/pyro', version, optionalDependencies: pinsFor(version), ...thin }, { 'dist/cli.js': 0o755 });
  for (const p of PLATFORMS) {
    const icu = p.os === 'linux' ? { 'lib/libicuuc.so.74': 0o644, 'lib/libicui18n.so.74': 0o644, 'lib/libicudata.so.74': 0o644 } : {};
    pack(out, `povio-pyro-${p.id}-${version}.tgz`, { name: p.name, version, os: [p.os], cpu: [p.cpu], ...(p.libc ? { libc: [p.libc] } : {}), ...platform(p) }, { pyro: pyroMode, ...icu });
  }
  return out;
}

test('a consistent set of five tarballs passes', () => {
  const out = set('1.2.3');
  try { assert.equal(checkTarballs(out).checked.length, 5); } finally { rmSync(out, { recursive: true, force: true }); }
});

test('a platform package at another version, a loose pin, a missing pin or a non-executable browser fails', () => {
  const cases = [
    [{ platform: p => (p.id === 'linux-x64' ? { version: '1.2.4' } : {}) }, /linux-x64-1\.2\.3\.tgz is at 1\.2\.4/],
    [{ thin: { optionalDependencies: { ...pinsFor('1.2.3'), '@povio/pyro-linux-x64': '^1.2.3' } } }, /not exactly the four platform packages/],
    [{ thin: { optionalDependencies: undefined } }, /not exactly the four platform packages/],
    [{ pyroMode: 0o644 }, /not executable/],
    [{ platform: p => (p.id === 'linux-arm64' ? { libc: undefined } : {}) }, /libc is undefined/],
    [{ platform: p => (p.id === 'darwin-x64' ? { cpu: ['arm64'] } : {}) }, /os\/cpu/],
  ];
  for (const [options, message] of cases) {
    const out = set('1.2.3', options);
    try { assert.throws(() => checkTarballs(out), message); } finally { rmSync(out, { recursive: true, force: true }); }
  }
});

test('a missing platform tarball fails unless --only leaves it out', () => {
  const out = set('1.2.3');
  try {
    rmSync(join(out, 'povio-pyro-darwin-x64-1.2.3.tgz'));
    assert.throws(() => checkTarballs(out), /missing povio-pyro-darwin-x64-1\.2\.3\.tgz/);
    assert.equal(checkTarballs(out, { only: ['darwin-arm64', 'linux-arm64', 'linux-x64'] }).checked.length, 4);
  } finally { rmSync(out, { recursive: true, force: true }); }
});
