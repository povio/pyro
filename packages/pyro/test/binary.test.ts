import { expect, test } from 'bun:test';
import { chmodSync, mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { resolveBinary } from '../src/binary';
import { Pyro } from '../src/index';

const PLATFORMS = [['darwin', 'arm64'], ['darwin', 'x64'], ['linux', 'arm64'], ['linux', 'x64']];

/** A project layout: <dir>/node_modules/@povio/pyro (the root) and, optionally, platform packages beside it. */
function project() {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), 'pyro-package-')));
  const root = join(dir, 'node_modules', '@povio', 'pyro');
  mkdirSync(join(root, 'dist'), { recursive: true });
  const from = join(root, 'dist', 'binary.js');
  const install = (platform: string, arch: string, { binary = true } = {}) => {
    const pkg = join(dir, 'node_modules', '@povio', `pyro-${platform}-${arch}`);
    mkdirSync(pkg, { recursive: true });
    writeFileSync(join(pkg, 'package.json'), JSON.stringify({ name: `@povio/pyro-${platform}-${arch}`, version: '1.0.0' }));
    if (binary) writeFileSync(join(pkg, 'pyro'), 'fixture');
    return join(pkg, 'pyro');
  };
  const legacy = (platform: string, arch: string) => {
    const bundled = join(root, 'native', `${platform}-${arch}`);
    mkdirSync(bundled, { recursive: true });
    writeFileSync(join(bundled, 'pyro'), 'fixture');
    return join(bundled, 'pyro');
  };
  return { dir, root, from, install, legacy };
}

test('resolves the platform package of each architecture and gives an explicit override precedence', () => {
  const p = project();
  try {
    for (const [platform, arch] of PLATFORMS) {
      const binary = p.install(platform, arch);
      expect(resolveBinary({ root: p.root, from: p.from, platform, arch, env: {} })).toBe(binary);
      expect(resolveBinary({ root: p.root, from: p.from, platform, arch, env: { PYRO_BIN: '/custom/browser' } })).toBe('/custom/browser');
    }
    expect(() => resolveBinary({ root: p.root, from: p.from, platform: 'win32', arch: 'x64', env: {} })).toThrow('connect()');
    expect(() => resolveBinary({ root: p.root, from: p.from, platform: 'darwin', arch: 'unknown', env: {} })).toThrow('no bundled browser');
  } finally { rmSync(p.dir, { recursive: true, force: true }); }
});

test('the platform package wins over a legacy native/ directory, which still works alone', () => {
  // Bun remembers a failed module lookup, so each state gets its own project.
  const legacyOnly = project();
  const both = project();
  try {
    const legacy = legacyOnly.legacy('linux', 'x64');
    expect(resolveBinary({ root: legacyOnly.root, from: legacyOnly.from, platform: 'linux', arch: 'x64', env: {} })).toBe(legacy);
    both.legacy('linux', 'x64');
    const packaged = both.install('linux', 'x64');
    both.install('darwin', 'arm64');
    expect(resolveBinary({ root: both.root, from: both.from, platform: 'linux', arch: 'x64', env: {} })).toBe(packaged);
  } finally {
    rmSync(legacyOnly.dir, { recursive: true, force: true });
    rmSync(both.dir, { recursive: true, force: true });
  }
});

test('an installed platform package with no browser falls back to native/, then names itself in the error', () => {
  const p = project();
  try {
    p.install('darwin', 'arm64', { binary: false });
    const legacy = p.legacy('darwin', 'arm64');
    expect(resolveBinary({ root: p.root, from: p.from, platform: 'darwin', arch: 'arm64', env: {} })).toBe(legacy);
    rmSync(join(p.root, 'native'), { recursive: true });
    expect(() => resolveBinary({ root: p.root, from: p.from, platform: 'darwin', arch: 'arm64', env: {} })).toThrow(/@povio\/pyro-darwin-arm64 is installed .* holds no browser/);
  } finally { rmSync(p.dir, { recursive: true, force: true }); }
});

test('a missing platform package gives an error that names it, the usual causes and the fix', () => {
  const p = project();
  try {
    let message = '';
    try { resolveBinary({ root: p.root, from: p.from, platform: 'linux', arch: 'arm64', env: {} }); } catch (error) { message = (error as Error).message; }
    expect(message).toContain('@povio/pyro-linux-arm64');
    expect(message).toContain('optional dependency');
    expect(message).toContain('--omit=optional');
    expect(message).toContain('--no-optional');
    expect(message).toContain('lockfile');
    expect(message).toContain('glibc 2.39');
    expect(message).toContain('npm install --os=linux --cpu=arm64 --libc=glibc');
    expect(message).toContain('PYRO_BIN');
    // Only another platform's package is installed: still the missing one that is named.
    p.install('darwin', 'arm64');
    expect(() => resolveBinary({ root: p.root, from: p.from, platform: 'linux', arch: 'arm64', env: {} })).toThrow('@povio/pyro-linux-arm64');
    expect(() => resolveBinary({ root: p.root, from: p.from, platform: 'darwin', arch: 'x64', env: {} })).toThrow(/--os=darwin --cpu=x64\b(?! --libc)/);
  } finally { rmSync(p.dir, { recursive: true, force: true }); }
});

test('a release archive client takes the browser beside it over the platform package and native/', () => {
  const archive = realpathSync(mkdtempSync(join(tmpdir(), 'pyro-archive-')));
  try {
    const root = join(archive, 'pyro-client');
    const bundledDir = join(root, 'native', 'darwin-arm64');
    mkdirSync(bundledDir, { recursive: true });
    writeFileSync(join(bundledDir, 'pyro'), 'fixture');
    const pkg = join(root, 'node_modules', '@povio', 'pyro-darwin-arm64');
    mkdirSync(pkg, { recursive: true });
    writeFileSync(join(pkg, 'package.json'), '{"name":"@povio/pyro-darwin-arm64","version":"1.0.0"}');
    writeFileSync(join(pkg, 'pyro'), 'fixture');
    const from = join(root, 'dist', 'binary.js');
    const beside = join(archive, 'pyro');
    writeFileSync(beside, 'fixture');
    expect(resolveBinary({ root, from, platform: 'darwin', arch: 'arm64', env: {} })).toBe(beside);
    expect(resolveBinary({ root, from, platform: 'darwin', arch: 'arm64', env: { PYRO_BIN: '/custom/browser' } })).toBe('/custom/browser');
    rmSync(beside);
    expect(resolveBinary({ root, from, platform: 'darwin', arch: 'arm64', env: {} })).toBe(join(pkg, 'pyro'));
    rmSync(pkg, { recursive: true });
    expect(resolveBinary({ root, from, platform: 'darwin', arch: 'arm64', env: {} })).toBe(join(bundledDir, 'pyro'));
    rmSync(join(root, 'native'), { recursive: true });
    expect(() => resolveBinary({ root, from, platform: 'darwin', arch: 'arm64', env: {} })).toThrow('@povio/pyro-darwin-arm64');
  } finally { rmSync(archive, { recursive: true, force: true }); }
});

test('CLI forwards arguments and exit status to the selected browser', () => {
  const root = mkdtempSync(join(tmpdir(), 'pyro-cli-'));
  try {
    const binary = join(root, 'browser');
    writeFileSync(binary, '#!/usr/bin/env node\nconsole.log(JSON.stringify(process.argv.slice(2))); process.exitCode = 7;\n');
    chmodSync(binary, 0o755);
    const result = spawnSync('node', [join(import.meta.dir, '../dist/cli.js'), 'eval', '-e', 'console.log("hello world")'], {
      encoding: 'utf8', env: { ...process.env, PYRO_BIN: binary },
    });
    expect(result.status).toBe(7);
    expect(JSON.parse(result.stdout)).toEqual(['eval', '-e', 'console.log("hello world")']);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('launch reports a missing override without an unhandled spawn error', async () => {
  await expect(Pyro.launch({ bin: '/missing/pyro-browser' })).rejects.toThrow('ENOENT');
});

test('CLI forwards termination to the browser', async () => {
  const root = mkdtempSync(join(tmpdir(), 'pyro-signal-'));
  const binary = join(root, 'browser');
  writeFileSync(binary, '#!/usr/bin/env node\nprocess.on("SIGTERM", () => process.exit(23)); setInterval(() => {}, 1000); console.log("ready");\n');
  chmodSync(binary, 0o755);
  const child = spawn('node', [join(import.meta.dir, '../dist/cli.js')], {
    env: { ...process.env, PYRO_BIN: binary }, stdio: ['ignore', 'pipe', 'pipe'],
  });
  try {
    await once(child.stdout!, 'data', { signal: AbortSignal.timeout(3000) });
    const exited = once(child, 'exit', { signal: AbortSignal.timeout(3000) });
    child.kill('SIGTERM');
    expect((await exited)[0]).toBe(23);
  } finally {
    if (child.exitCode === null) child.kill('SIGTERM');
    rmSync(root, { recursive: true, force: true });
  }
});
