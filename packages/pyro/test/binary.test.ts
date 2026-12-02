import { expect, test } from 'bun:test';
import { chmodSync, mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { resolveBinary } from '../src/binary';
import { Pyro } from '../src/index';

const PLATFORMS = [['darwin', 'arm64'], ['darwin', 'x64'], ['linux', 'arm64'], ['linux', 'x64']];

/**
 * A project: <dir>/node_modules/@povio/pyro (the root), with the browser it bundles in native/ (the
 * published layout today) and/or platform packages beside it (the optional thin layout).
 * Bun remembers a failed module lookup, so each resolution state gets its own project.
 */
function project({ version = '1.0.0' } = {}) {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), 'pyro-package-')));
  const root = join(dir, 'node_modules', '@povio', 'pyro');
  mkdirSync(join(root, 'dist'), { recursive: true });
  writeFileSync(join(root, 'package.json'), JSON.stringify({ name: '@povio/pyro', version }));
  const from = join(root, 'dist', 'binary.js');
  const install = (platform: string, arch: string, { binary = true, version: installed = version } = {}) => {
    const exe = platform === 'win32' ? 'pyro.exe' : 'pyro';
    const pkg = join(dir, 'node_modules', '@povio', `pyro-${platform}-${arch}`);
    mkdirSync(pkg, { recursive: true });
    writeFileSync(join(pkg, 'package.json'), JSON.stringify({ name: `@povio/pyro-${platform}-${arch}`, version: installed }));
    if (binary) writeFileSync(join(pkg, exe), 'fixture');
    return join(pkg, exe);
  };
  const bundle = (platform: string, arch: string) => {
    const exe = platform === 'win32' ? 'pyro.exe' : 'pyro';
    const bundled = join(root, 'native', `${platform}-${arch}`);
    mkdirSync(bundled, { recursive: true });
    writeFileSync(join(bundled, exe), 'fixture');
    return join(bundled, exe);
  };
  const resolve = (platform: string, arch: string, env: NodeJS.ProcessEnv = {}) => resolveBinary({ root, from, platform, arch, env });
  return { dir, root, from, install, bundle, resolve, clean: () => rmSync(dir, { recursive: true, force: true }) };
}

function message(run: () => unknown): string {
  try { run(); } catch (error) { return (error as Error).message; }
  throw new Error('expected an error');
}

test('the bundled browser of each architecture is resolved, and PYRO_BIN takes precedence (the layout published today)', () => {
  const p = project();
  try {
    for (const [platform, arch] of PLATFORMS) {
      const binary = p.bundle(platform, arch);
      expect(p.resolve(platform, arch)).toBe(binary);
      expect(p.resolve(platform, arch, { PYRO_BIN: '/custom/browser' })).toBe('/custom/browser');
    }
    expect(() => p.resolve('win32', 'arm64')).toThrow('connect()');
    expect(() => p.resolve('darwin', 'unknown')).toThrow('no bundled browser');
    // Windows x64 resolves pyro.exe from its platform package when installed.
    const winBin = p.install('win32', 'x64');
    expect(p.resolve('win32', 'x64')).toBe(winBin);
  } finally { p.clean(); }
});

test('the bundled browser wins over an installed platform package, which an old release may have left', () => {
  const p = project({ version: '2.0.0' });
  try {
    const bundled = p.bundle('linux', 'x64');
    p.install('linux', 'x64', { version: '1.0.0' });
    expect(p.resolve('linux', 'x64')).toBe(bundled);
    // Also when the platform package is of the same version.
  } finally { p.clean(); }
  const same = project();
  try {
    const bundled = same.bundle('darwin', 'arm64');
    same.install('darwin', 'arm64');
    expect(same.resolve('darwin', 'arm64')).toBe(bundled);
  } finally { same.clean(); }
});

test('with no bundled browser (the thin layout) the platform package of each architecture is resolved', () => {
  const p = project();
  try {
    for (const [platform, arch] of PLATFORMS) {
      const binary = p.install(platform, arch);
      expect(p.resolve(platform, arch)).toBe(binary);
      expect(p.resolve(platform, arch, { PYRO_BIN: '/custom/browser' })).toBe('/custom/browser');
    }
  } finally { p.clean(); }
});

test('a platform package of another version than @povio/pyro is refused, one without a browser names itself', () => {
  const mismatch = project({ version: '2.0.0' });
  const empty = project();
  try {
    mismatch.install('darwin', 'arm64', { version: '1.0.0' });
    const text = message(() => mismatch.resolve('darwin', 'arm64'));
    expect(text).toContain('@povio/pyro-darwin-arm64@1.0.0');
    expect(text).toContain('@povio/pyro is 2.0.0');
    empty.install('darwin', 'arm64', { binary: false });
    expect(message(() => empty.resolve('darwin', 'arm64'))).toMatch(/@povio\/pyro-darwin-arm64 is installed .* holds no browser/);
    // The bundled browser still wins over both.
    empty.bundle('darwin', 'arm64');
    expect(empty.resolve('darwin', 'arm64')).toBe(join(empty.root, 'native', 'darwin-arm64', 'pyro'));
  } finally { mismatch.clean(); empty.clean(); }
});

test('with neither, the error starts as it always has, then names the platform package, the usual causes and the fix', () => {
  const p = project();
  try {
    const text = message(() => p.resolve('linux', 'arm64'));
    // The sentence the package has always said, then the platform layout's.
    expect(text.split('\n')[0]).toBe(`Missing bundled browser: ${join(p.root, 'native', 'linux-arm64', 'pyro')}. Reinstall @povio/pyro or set PYRO_BIN to a built browser.`);
    expect(text).toContain('@povio/pyro-linux-arm64');
    expect(text).toContain('optional dependency');
    expect(text).toContain('--omit=optional');
    expect(text).toContain('--no-optional');
    expect(text).toContain('lockfile');
    expect(text).toContain('glibc 2.39');
    expect(text).toContain('npm install --os=linux --cpu=arm64 --libc=glibc');
    expect(text).toContain('PYRO_BIN');
    // Only another platform's package is installed: still the missing one that is named.
    p.install('darwin', 'arm64');
    expect(() => p.resolve('linux', 'arm64')).toThrow('@povio/pyro-linux-arm64');
    expect(() => p.resolve('darwin', 'x64')).toThrow(/--os=darwin --cpu=x64\b(?! --libc)/);
  } finally { p.clean(); }
});

test('a release archive client takes the browser beside it over its bundled one and the platform package', () => {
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
    expect(resolveBinary({ root, from, platform: 'darwin', arch: 'arm64', env: {} })).toBe(join(bundledDir, 'pyro'));
    rmSync(join(root, 'native'), { recursive: true });
    expect(resolveBinary({ root, from, platform: 'darwin', arch: 'arm64', env: {} })).toBe(join(pkg, 'pyro'));
    rmSync(pkg, { recursive: true });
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
