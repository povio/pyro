import assert from 'node:assert/strict';
import test from 'node:test';
import { cpSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';
import { PLATFORMS, readJson, thinManifest } from './platforms.mjs';
import { checkBrowser, checkLayout, packPlatforms } from './pack-packages.mjs';
import { writeThinManifest } from './thin-manifest.mjs';
import { checkSizes } from './check-sizes.mjs';
import { checkTarballs } from './check-tarballs.mjs';

const repo = fileURLToPath(new URL('../../', import.meta.url));

function elf(machine) {
  const header = Buffer.alloc(64);
  header.writeUInt32BE(0x7f454c46, 0);
  header[4] = 2; header[5] = 1;
  header.writeUInt16LE(machine, 18);
  return Buffer.concat([header, Buffer.from('$ORIGIN/lib\0')]);
}
function macho(cpu) {
  const header = Buffer.alloc(32);
  header.writeUInt32LE(0xfeedfacf, 0);
  header.writeUInt32LE(cpu, 4);
  return header;
}
const browser = platform => (platform.format === 'macho' ? macho(platform.machine) : elf(platform.machine));

/** A scratch checkout: the committed manifests, LICENSE and NOTICE, and the built files of the package. */
function checkout() {
  const root = mkdtempSync(join(tmpdir(), 'pyro-checkout-'));
  mkdirSync(join(root, 'packages/pyro/dist'), { recursive: true });
  mkdirSync(join(root, 'packages/pyro/src'));
  cpSync(join(repo, 'packages/pyro/package.json'), join(root, 'packages/pyro/package.json'));
  for (const file of ['README.md', 'LLM.md', 'AGENTS.md']) writeFileSync(join(root, 'packages/pyro', file), file);
  writeFileSync(join(root, 'packages/pyro/dist/cli.js'), '#!/usr/bin/env node\n');
  writeFileSync(join(root, 'packages/pyro/src/index.ts'), '');
  for (const name of ['LICENSE', 'NOTICE']) writeFileSync(join(root, name), name);
  for (const platform of PLATFORMS) cpSync(join(repo, platform.dir), join(root, platform.dir), { recursive: true, filter: source => !/\/(pyro|lib|LICENSE|NOTICE)$/.test(source) });
  return root;
}

/** The directory the build jobs' artifacts are merged into: <id>/pyro (and lib/ for Linux). */
function native() {
  const dir = mkdtempSync(join(tmpdir(), 'pyro-native-'));
  for (const platform of PLATFORMS) {
    mkdirSync(join(dir, platform.id));
    writeFileSync(join(dir, platform.id, 'pyro'), browser(platform));
    if (platform.os === 'linux') {
      mkdirSync(join(dir, platform.id, 'lib'));
      for (const name of ['libicuuc.so.74', 'libicui18n.so.74', 'libicudata.so.74']) writeFileSync(join(dir, platform.id, 'lib', name), '');
    }
  }
  return dir;
}

test('browser checks reject the wrong format or CPU and a Linux browser without its ICU', () => {
  const dir = mkdtempSync(join(tmpdir(), 'pyro-browser-'));
  try {
    const [darwinArm64, darwinX64, linuxArm64, linuxX64] = PLATFORMS;
    const file = join(dir, 'pyro');
    writeFileSync(file, macho(darwinArm64.machine));
    checkBrowser(darwinArm64, file);
    assert.throws(() => checkBrowser(darwinX64, file), /Mach-O/);
    assert.throws(() => checkBrowser(linuxX64, file), /ELF/);
    writeFileSync(file, elf(62));
    checkBrowser(linuxX64, file);
    assert.throws(() => checkBrowser(linuxArm64, file), /ELF/);
    assert.throws(() => checkBrowser(darwinArm64, file), /Mach-O/);
    assert.throws(() => checkBrowser(linuxX64, join(dir, 'missing')), /Missing/);
    assert.throws(() => checkLayout(linuxX64, dir), /libicuuc/);
    mkdirSync(join(dir, 'lib'));
    for (const name of ['libicuuc.so.74', 'libicui18n.so.74', 'libicudata.so.74']) writeFileSync(join(dir, 'lib', name), '');
    checkLayout(linuxX64, dir);
    writeFileSync(file, elf(62).subarray(0, 64));
    assert.throws(() => checkLayout(linuxX64, dir), /rpath/);
    writeFileSync(join(dir, 'lib', 'libJavaScriptCore.so'), '');
    assert.throws(() => checkLayout(linuxX64, dir), /Stale/);
    const mac = mkdtempSync(join(tmpdir(), 'pyro-browser-'));
    try {
      checkLayout(darwinArm64, mac);
      mkdirSync(join(mac, 'lib'));
      writeFileSync(join(mac, 'lib', 'libJavaScriptCore.dylib'), '');
      assert.throws(() => checkLayout(darwinArm64, mac), /Stale/);
    } finally { rmSync(mac, { recursive: true, force: true }); }
  } finally { rmSync(dir, { recursive: true, force: true }); }
});

test('--only is a local-run option: a CI pack needs all four platforms', () => {
  assert.throws(() => packPlatforms({ native: '/nonexistent', out: tmpdir(), only: ['darwin-arm64'], ci: true }), /local runs/);
  assert.throws(() => packPlatforms({ native: '/nonexistent', out: tmpdir(), only: ['plan9-x64'] }), /Unknown platform/);
  assert.throws(() => packPlatforms({ native: '/nonexistent', out: tmpdir() }), /Missing/);
});

test('the four platform packages are packed with an executable browser, its ICU on Linux, and notices', () => {
  const root = checkout();
  const dir = native();
  const out = mkdtempSync(join(tmpdir(), 'pyro-out-'));
  try {
    const tarballs = packPlatforms({ native: dir, out, root });
    assert.deepEqual(tarballs.map(file => file.slice(out.length + 1)), PLATFORMS.map(platform => `povio-pyro-${platform.id}-${readJson(join(root, platform.dir, 'package.json')).version}.tgz`));
    const version = readJson(join(root, 'packages/pyro/package.json')).version;
    const result = checkTarballs(out, { layout: 'platforms', version });
    assert.equal(result.checked.length, 4);
    const listing = execFileSync('tar', ['-tzf', join(out, `povio-pyro-linux-x64-${version}.tgz`)], { encoding: 'utf8' });
    for (const path of ['package/pyro', 'package/lib/libicuuc.so.74', 'package/LICENSE', 'package/NOTICE', 'package/package.json']) assert.ok(listing.includes(path), path);
    // A stale JavaScriptCore library is refused before anything is packed.
    mkdirSync(join(dir, 'darwin-arm64/lib'));
    writeFileSync(join(dir, 'darwin-arm64/lib/libJavaScriptCore.dylib'), '');
    assert.throws(() => packPlatforms({ native: dir, out, root }), /Stale/);
  } finally { for (const path of [root, dir, out]) rmSync(path, { recursive: true, force: true }); }
});

test('a checkout whose platform manifests disagree with the main version packs nothing', () => {
  const root = checkout();
  const dir = native();
  const out = mkdtempSync(join(tmpdir(), 'pyro-out-'));
  try {
    const path = join(root, PLATFORMS[0].dir, 'package.json');
    writeFileSync(path, JSON.stringify({ ...readJson(path), version: '9.9.9' }));
    assert.throws(() => packPlatforms({ native: dir, out, root }), /is at 9\.9\.9/);
    assert.deepEqual(readdirSync(out), []);
  } finally { for (const path of [root, dir, out]) rmSync(path, { recursive: true, force: true }); }
});

test('the platform layout: the thin manifest is written into the CI checkout only, and its tarball plus the four pass together', () => {
  const root = checkout();
  const dir = native();
  const out = mkdtempSync(join(tmpdir(), 'pyro-out-'));
  const all = mkdtempSync(join(tmpdir(), 'pyro-all-'));
  try {
    const manifestPath = join(root, 'packages/pyro/package.json');
    const bundledText = readFileSync(manifestPath, 'utf8');
    const { version, manifest } = writeThinManifest(root);
    // The repository's own manifest is the bundled one and is never touched by this.
    assert.equal(readFileSync(join(repo, 'packages/pyro/package.json'), 'utf8'), bundledText);
    assert.deepEqual(JSON.parse(readFileSync(manifestPath, 'utf8')), thinManifest(JSON.parse(bundledText)));
    assert.equal(manifest.files.includes('native'), false);
    // npm pack of the thin manifest leaves native/ (staged in the checkout, as in the package job) out.
    mkdirSync(join(root, 'packages/pyro/native/darwin-arm64'), { recursive: true });
    writeFileSync(join(root, 'packages/pyro/native/darwin-arm64/pyro'), 'fixture');
    const packed = JSON.parse(execFileSync('npm', ['pack', '--json', '--ignore-scripts', '--pack-destination', all], { cwd: join(root, 'packages/pyro'), encoding: 'utf8' }));
    assert.equal(packed[0].files.some(file => file.path.startsWith('native/')), false);
    // The platform tarballs are packed in the platform layout (the manifest is thin now).
    packPlatforms({ native: dir, out, root });
    for (const file of readdirSync(out)) cpSync(join(out, file), join(all, file));
    assert.equal(checkTarballs(all, { layout: 'platform' }).version, version);
  } finally { for (const path of [root, dir, out, all]) rmSync(path, { recursive: true, force: true }); }
});

test('size budgets: the whole package has the 185 MiB ceiling only; platform and thin packages have their own', () => {
  const dir = mkdtempSync(join(tmpdir(), 'pyro-sizes-'));
  try {
    writeFileSync(join(dir, 'povio-pyro-1.0.0.tgz'), Buffer.alloc(10 * 1024 * 1024));
    assert.equal(checkSizes(dir, 'bundled').length, 1);
    assert.throws(() => checkSizes(dir, 'thin'), /exceeds its 4194304 byte budget/);
    assert.throws(() => checkSizes(dir, 'platforms'), /expected 4 tarballs/);
    assert.throws(() => checkSizes(dir, 'five'), /unknown layout/);
    rmSync(join(dir, 'povio-pyro-1.0.0.tgz'));
    for (const platform of PLATFORMS) writeFileSync(join(dir, `povio-pyro-${platform.id}-1.0.0.tgz`), Buffer.alloc(1024));
    assert.equal(checkSizes(dir, 'platforms').length, 4);
    writeFileSync(join(dir, 'povio-pyro-darwin-x64-1.0.0.tgz'), Buffer.alloc(51 * 1024 * 1024));
    assert.throws(() => checkSizes(dir, 'platforms'), /darwin-x64-1\.0\.0\.tgz exceeds its 52428800 byte budget/);
  } finally { rmSync(dir, { recursive: true, force: true }); }
});
