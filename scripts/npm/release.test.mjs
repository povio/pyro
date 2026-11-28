import assert from 'node:assert/strict';
import test from 'node:test';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { execFileSync } from 'node:child_process';
import { releaseInfo, stampRelease } from './release.mjs';
import { PLATFORMS, checkManifests, pinsFor } from './platforms.mjs';
import { checkBrowser, checkLayout, packPlatforms } from './pack-packages.mjs';

test('stable versions go to latest; release candidates go to next', () => {
  assert.deepEqual(releaseInfo('v0.0.17'), { version: '0.0.17', distTag: 'latest' });
  for (const version of ['0.0.18-rc', '0.0.18-rc.0', '0.0.18-rc.12']) {
    assert.deepEqual(releaseInfo(`v${version}`), { version, distTag: 'next' });
  }
});

test('malformed tags and other prereleases cannot publish to latest', () => {
  for (const tag of ['0.0.17', 'v01.0.0', 'v1.2', 'v1.2.3-beta.1', 'v1.2.3-rc.01', 'v1.2.3+build', 'v1.2.3\n']) {
    assert.throws(() => releaseInfo(tag));
  }
});

function fixture() {
  const root = mkdtempSync(join(tmpdir(), 'pyro-release-'));
  mkdirSync(join(root, 'packages/pyro'), { recursive: true });
  mkdirSync(join(root, 'crates/browser/src'), { recursive: true });
  mkdirSync(join(root, 'vendor/dependency/src'), { recursive: true });
  writeFileSync(join(root, 'packages/pyro/package.json'), JSON.stringify({ name: '@povio/pyro', version: '0.0.1', exports: './dist/index.js', optionalDependencies: pinsFor('0.0.1') }));
  for (const platform of PLATFORMS) {
    mkdirSync(join(root, platform.dir), { recursive: true });
    writeFileSync(join(root, platform.dir, 'package.json'), JSON.stringify({ name: platform.name, version: '0.0.1', os: [platform.os], cpu: [platform.cpu], ...(platform.libc ? { libc: [platform.libc] } : {}) }));
  }
  writeFileSync(join(root, 'Cargo.toml'), '[workspace]\nmembers = ["crates/*"]\nexclude = ["vendor/dependency"]\nresolver = "2"\n\n[workspace.package]\nversion = "0.0.2" # development version\nedition = "2021"\n\n[workspace.dependencies]\nexample-dependency = { path = "vendor/dependency", version = "0.0.2" }\n');
  writeFileSync(join(root, 'crates/browser/Cargo.toml'), '[package]\nname = "browser"\nversion.workspace = true\nedition.workspace = true\n\n[dependencies]\nexample-dependency.workspace = true\n');
  writeFileSync(join(root, 'vendor/dependency/Cargo.toml'), '[package]\nname = "example-dependency"\nversion = "0.0.2"\nedition = "2021"\n');
  writeFileSync(join(root, 'crates/browser/src/lib.rs'), '');
  writeFileSync(join(root, 'vendor/dependency/src/lib.rs'), '');
  return root;
}

for (const version of ['1.2.3', '2.0.0-rc.4']) {
  test(`stamps ${version} and updates the workspace lock without changing dependencies`, () => {
    const root = fixture();
    const cargo = args => execFileSync('cargo', args, { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
    try {
      cargo(['generate-lockfile', '--offline']);
      const before = readFileSync(join(root, 'Cargo.lock'), 'utf8');
      stampRelease(`v${version}`, root);
      const pkg = JSON.parse(readFileSync(join(root, 'packages/pyro/package.json'), 'utf8'));
      assert.equal(pkg.version, version);
      assert.equal(pkg.exports, './dist/index.js');
      assert.deepEqual(pkg.optionalDependencies, pinsFor(version));
      for (const platform of PLATFORMS) {
        const platformPkg = JSON.parse(readFileSync(join(root, platform.dir, 'package.json'), 'utf8'));
        assert.equal(platformPkg.version, version);
        assert.deepEqual(platformPkg.os, [platform.os]);
      }
      assert.equal(checkManifests(root), version);
      const manifest = readFileSync(join(root, 'Cargo.toml'), 'utf8');
      assert.ok(manifest.includes(`version = "${version}" # development version`));
      assert.ok(manifest.includes('version = "0.0.2" }'));
      cargo(['update', '--workspace', '--offline']);
      const lock = readFileSync(join(root, 'Cargo.lock'), 'utf8');
      assert.equal(lock, before.replace('name = "browser"\nversion = "0.0.2"', `name = "browser"\nversion = "${version}"`));
      const metadata = JSON.parse(cargo(['metadata', '--locked', '--offline', '--format-version', '1']));
      assert.equal(metadata.packages.find(pkg => pkg.name === 'browser').version, version);
      stampRelease(`v${version}`, root);
      assert.equal(readFileSync(join(root, 'Cargo.toml'), 'utf8'), manifest);
    } finally { rmSync(root, { recursive: true, force: true }); }
  });
}

test('invalid tags or missing workspace version fail before changing manifests', () => {
  const root = fixture();
  try {
    const packagePath = join(root, 'packages/pyro/package.json');
    const cargoPath = join(root, 'Cargo.toml');
    const pkg = readFileSync(packagePath, 'utf8');
    const cargo = readFileSync(cargoPath, 'utf8');
    assert.throws(() => stampRelease('v1.0.0-beta.1', root));
    assert.equal(readFileSync(packagePath, 'utf8'), pkg);
    assert.equal(readFileSync(cargoPath, 'utf8'), cargo);
    writeFileSync(cargoPath, '[workspace]\nmembers = []\n');
    assert.throws(() => stampRelease('v1.0.0', root), /exactly one version/);
    assert.equal(readFileSync(packagePath, 'utf8'), pkg);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('packaging fails when the five manifests disagree on the version or the pins', () => {
  const root = fixture();
  try {
    assert.equal(checkManifests(root), '0.0.1');
    const mainPath = join(root, 'packages/pyro/package.json');
    const main = JSON.parse(readFileSync(mainPath, 'utf8'));
    const platformPath = join(root, PLATFORMS[2].dir, 'package.json');
    const platform = JSON.parse(readFileSync(platformPath, 'utf8'));
    // A platform package left at another version.
    writeFileSync(platformPath, JSON.stringify({ ...platform, version: '0.0.2' }));
    assert.throws(() => checkManifests(root), /pyro-linux-arm64 is at 0\.0\.2 but @povio\/pyro is at 0\.0\.1/);
    writeFileSync(platformPath, JSON.stringify(platform));
    // A pin that is a range, or for another version.
    writeFileSync(mainPath, JSON.stringify({ ...main, optionalDependencies: { ...main.optionalDependencies, '@povio/pyro-linux-x64': '^0.0.1' } }));
    assert.throws(() => checkManifests(root), /pins @povio\/pyro-linux-x64@\^0\.0\.1/);
    // A missing pin, no pins at all, and a shipped native/.
    const { '@povio/pyro-darwin-x64': _, ...fewer } = main.optionalDependencies;
    writeFileSync(mainPath, JSON.stringify({ ...main, optionalDependencies: fewer }));
    assert.throws(() => checkManifests(root), /must be exactly/);
    writeFileSync(mainPath, JSON.stringify({ ...main, optionalDependencies: undefined }));
    assert.throws(() => checkManifests(root), /no optionalDependencies/);
    writeFileSync(mainPath, JSON.stringify({ ...main, files: ['dist', 'native'] }));
    assert.throws(() => checkManifests(root), /ships native/);
    writeFileSync(mainPath, JSON.stringify(main));
    // Missing os/cpu/libc restrictions.
    writeFileSync(platformPath, JSON.stringify({ ...platform, libc: undefined }));
    assert.throws(() => checkManifests(root), /libc must be \["glibc"\]/);
    writeFileSync(platformPath, JSON.stringify({ ...platform, cpu: ['x64'] }));
    assert.throws(() => checkManifests(root), /cpu must be \["arm64"\]/);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('stamping updates all five manifests or none', () => {
  const root = fixture();
  try {
    rmSync(join(root, PLATFORMS[3].dir, 'package.json'));
    const before = readFileSync(join(root, 'packages/pyro/package.json'), 'utf8');
    assert.throws(() => stampRelease('v1.0.0', root));
    assert.equal(readFileSync(join(root, 'packages/pyro/package.json'), 'utf8'), before);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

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
    writeFileSync(file, Buffer.concat([elf(62).subarray(0, 64)]));
    assert.throws(() => checkLayout(linuxX64, dir), /rpath/);
    writeFileSync(join(dir, 'lib', 'libJavaScriptCore.so'), '');
    assert.throws(() => checkLayout(linuxX64, dir), /Stale/);
    // macOS needs no lib/; a leftover shared JavaScriptCore is refused.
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
