// The npm packages of a release. `@povio/pyro` is published whole today (its tarball
// holds the four browsers under native/); the optional thin layout publishes it as
// JavaScript only, with the four browsers in one package per platform. Shared by
// release.mjs (stamping), pack-thin.mjs, pack-packages.mjs and check-tarballs.mjs.
import { readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';

export const MAIN_PACKAGE = '@povio/pyro';

/** `machine` is the Mach-O cpu type or the ELF e_machine; `dir` holds the committed manifest, where the browser is staged. */
export const PLATFORMS = [
  { id: 'darwin-arm64', os: 'darwin', cpu: 'arm64', format: 'macho', machine: 0x0100000c },
  { id: 'darwin-x64', os: 'darwin', cpu: 'x64', format: 'macho', machine: 0x01000007 },
  { id: 'linux-arm64', os: 'linux', cpu: 'arm64', format: 'elf', machine: 183, libc: 'glibc' },
  { id: 'linux-x64', os: 'linux', cpu: 'x64', format: 'elf', machine: 62, libc: 'glibc' },
].map(platform => ({ ...platform, name: `${MAIN_PACKAGE}-${platform.id}`, dir: `packages/pyro-platforms/${platform.id}` }));

export const MAIN_MANIFEST = 'packages/pyro/package.json';

export const LAYOUTS = ['bundled', 'platform'];

export function readJson(path) {
  return JSON.parse(readFileSync(path, 'utf8'));
}

/** The optionalDependencies of the thin package: every platform package at exactly `version`. */
export function pinsFor(version) {
  return Object.fromEntries(PLATFORMS.map(platform => [platform.name, version]));
}

/**
 * The manifest of the thin package, made from the checked-in (bundled) one: no native/ in
 * `files`, and the four platform packages as optionalDependencies at exactly its version.
 */
export function thinManifest(main) {
  if (!main.version) throw new Error('the manifest has no version');
  return { ...main, files: main.files.filter(file => file !== 'native'), optionalDependencies: pinsFor(main.version) };
}

/**
 * Throws unless the main manifest has the shape of `layout` (bundled: native/ in `files`, no
 * optionalDependencies; platform: no native/, exact pins on the four platform packages) and
 * each platform manifest names its package, restricts os, cpu and (Linux) libc, and is at the
 * main package's version. `main` defaults to the checked-in manifest. Returns the version.
 */
export function checkManifests(root, { layout = 'bundled', main = readJson(join(root, MAIN_MANIFEST)) } = {}) {
  if (!LAYOUTS.includes(layout)) throw new Error(`unknown layout ${layout}; expected ${LAYOUTS.join(' or ')}`);
  const problems = [];
  if (main.name !== MAIN_PACKAGE) problems.push(`${MAIN_MANIFEST} is named ${main.name}, not ${MAIN_PACKAGE}`);
  const pins = main.optionalDependencies;
  if (layout === 'bundled') {
    if (!main.files?.includes('native')) problems.push(`the bundled ${MAIN_MANIFEST} must ship native/`);
    if (pins !== undefined) problems.push(`the bundled ${MAIN_MANIFEST} must have no optionalDependencies (the thin manifest is made at pack time)`);
  } else {
    if (main.files?.includes('native')) problems.push(`the thin ${MAIN_MANIFEST} ships native/: the browsers belong in the platform packages`);
    if (pins === undefined) {
      problems.push(`the thin ${MAIN_MANIFEST} has no optionalDependencies on the platform packages`);
    } else {
      const want = Object.keys(pinsFor(main.version)).sort().join(',');
      if (Object.keys(pins).sort().join(',') !== want) problems.push(`optionalDependencies of ${MAIN_PACKAGE} must be exactly: ${want}`);
      for (const [name, pin] of Object.entries(pins)) {
        if (pin !== main.version) problems.push(`${MAIN_PACKAGE}@${main.version} pins ${name}@${pin}: pins must equal the package's own version`);
      }
    }
  }
  for (const platform of PLATFORMS) {
    const path = join(root, platform.dir, 'package.json');
    if (!statSync(path, { throwIfNoEntry: false })?.isFile()) { problems.push(`missing ${platform.dir}/package.json`); continue; }
    const pkg = readJson(path);
    if (pkg.name !== platform.name) problems.push(`${platform.dir}/package.json is named ${pkg.name}, not ${platform.name}`);
    if (pkg.version !== main.version) problems.push(`${platform.name} is at ${pkg.version} but ${MAIN_PACKAGE} is at ${main.version}`);
    if (JSON.stringify(pkg.os) !== JSON.stringify([platform.os])) problems.push(`${platform.name}: os must be ["${platform.os}"]`);
    if (JSON.stringify(pkg.cpu) !== JSON.stringify([platform.cpu])) problems.push(`${platform.name}: cpu must be ["${platform.cpu}"]`);
    if (JSON.stringify(pkg.libc) !== JSON.stringify(platform.libc ? [platform.libc] : undefined)) problems.push(`${platform.name}: libc must be ${platform.libc ? `["${platform.libc}"]` : 'absent'}`);
    if (pkg.optionalDependencies || pkg.dependencies) problems.push(`${platform.name} must have no dependencies`);
  }
  if (problems.length) throw new Error(`Package manifests disagree:\n  ${problems.join('\n  ')}`);
  return main.version;
}
