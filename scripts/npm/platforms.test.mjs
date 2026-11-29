import assert from 'node:assert/strict';
import test from 'node:test';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';
import { MAIN_MANIFEST, PLATFORMS, checkManifests, pinsFor, readJson, thinManifest } from './platforms.mjs';

const repo = fileURLToPath(new URL('../../', import.meta.url));

function fixture(main) {
  const root = mkdtempSync(join(tmpdir(), 'pyro-manifests-'));
  mkdirSync(join(root, 'packages/pyro'), { recursive: true });
  writeFileSync(join(root, MAIN_MANIFEST), JSON.stringify({ name: '@povio/pyro', version: '0.0.1', files: ['dist', 'native', 'LICENSE'], ...main }));
  for (const platform of PLATFORMS) {
    mkdirSync(join(root, platform.dir), { recursive: true });
    writeFileSync(join(root, platform.dir, 'package.json'), JSON.stringify({ name: platform.name, version: '0.0.1', os: [platform.os], cpu: [platform.cpu], ...(platform.libc ? { libc: [platform.libc] } : {}) }));
  }
  return root;
}

test('the checked-in manifests are the bundled layout and agree with the platform manifests', () => {
  const main = readJson(join(repo, MAIN_MANIFEST));
  assert.ok(main.files.includes('native'));
  assert.equal(main.optionalDependencies, undefined);
  assert.equal(checkManifests(repo), main.version);
  // ...and the thin manifest made from them is a valid platform layout, with the bundled one untouched.
  assert.equal(checkManifests(repo, { layout: 'platform', main: thinManifest(main) }), main.version);
  assert.ok(main.files.includes('native'));
});

test('thinManifest drops native/ and pins the four platform packages at exactly the version, changing nothing else', () => {
  const main = { name: '@povio/pyro', version: '3.4.5', exports: './x.js', files: ['dist', 'native', 'LICENSE'] };
  const thin = thinManifest(main);
  assert.deepEqual(thin, { name: '@povio/pyro', version: '3.4.5', exports: './x.js', files: ['dist', 'LICENSE'], optionalDependencies: pinsFor('3.4.5') });
  assert.deepEqual(main.files, ['dist', 'native', 'LICENSE']);
  assert.deepEqual(Object.keys(thin.optionalDependencies), PLATFORMS.map(platform => platform.name));
  assert.throws(() => thinManifest({ files: [] }), /no version/);
});

test('the bundled layout must ship native/ and have no pins; the thin layout the reverse', () => {
  const root = fixture();
  try {
    assert.equal(checkManifests(root), '0.0.1');
    const main = readJson(join(root, MAIN_MANIFEST));
    assert.throws(() => checkManifests(root, { main: { ...main, optionalDependencies: pinsFor('0.0.1') } }), /no optionalDependencies/);
    assert.throws(() => checkManifests(root, { main: { ...main, files: ['dist'] } }), /must ship native/);
    assert.throws(() => checkManifests(root, { layout: 'platform' }), /no optionalDependencies/);
    assert.throws(() => checkManifests(root, { layout: 'platform', main: { ...thinManifest(main), files: ['dist', 'native'] } }), /ships native/);
    assert.throws(() => checkManifests(root, { layout: 'platform', main: { ...thinManifest(main), optionalDependencies: { ...pinsFor('0.0.1'), '@povio/pyro-linux-x64': '^0.0.1' } } }), /pins @povio\/pyro-linux-x64@\^0\.0\.1/);
    const { '@povio/pyro-darwin-x64': _, ...fewer } = pinsFor('0.0.1');
    assert.throws(() => checkManifests(root, { layout: 'platform', main: { ...thinManifest(main), optionalDependencies: fewer } }), /must be exactly/);
    assert.throws(() => checkManifests(root, { layout: 'nope' }), /unknown layout/);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test('both layouts need every platform manifest to agree on the version and the os/cpu/libc restrictions', () => {
  const root = fixture();
  try {
    const path = join(root, PLATFORMS[2].dir, 'package.json');
    const platform = readJson(path);
    for (const layout of ['bundled', 'platform']) {
      const main = layout === 'platform' ? thinManifest(readJson(join(root, MAIN_MANIFEST))) : undefined;
      writeFileSync(path, JSON.stringify({ ...platform, version: '0.0.2' }));
      assert.throws(() => checkManifests(root, { layout, main }), /pyro-linux-arm64 is at 0\.0\.2 but @povio\/pyro is at 0\.0\.1/);
      writeFileSync(path, JSON.stringify({ ...platform, libc: undefined }));
      assert.throws(() => checkManifests(root, { layout, main }), /libc must be \["glibc"\]/);
      writeFileSync(path, JSON.stringify({ ...platform, cpu: ['x64'] }));
      assert.throws(() => checkManifests(root, { layout, main }), /cpu must be \["arm64"\]/);
      writeFileSync(path, JSON.stringify(platform));
      assert.equal(checkManifests(root, { layout, main }), '0.0.1');
    }
    rmSync(path);
    assert.throws(() => checkManifests(root), /missing packages\/pyro-platforms\/linux-arm64\/package.json/);
  } finally { rmSync(root, { recursive: true, force: true }); }
});
