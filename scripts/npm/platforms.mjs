// The npm packages a release publishes: the thin `@povio/pyro` (JavaScript only)
// and one package per platform carrying that platform's browser. Shared by
// release.mjs (stamping), prepare-package.mjs (prepack of the thin package)
// and pack-packages.mjs (the platform tarballs).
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

export function readJson(path) {
  return JSON.parse(readFileSync(path, 'utf8'));
}

/** The optionalDependencies of the thin package: every platform package at exactly `version`. */
export function pinsFor(version) {
  return Object.fromEntries(PLATFORMS.map(platform => [platform.name, version]));
}

/**
 * Throws unless the thin package and the four platform packages agree on one version,
 * the thin package pins exactly the four platform packages at that version, and each
 * platform manifest names its package and restricts os, cpu and (Linux) libc.
 */
export function checkManifests(root) {
  const main = readJson(join(root, MAIN_MANIFEST));
  const problems = [];
  if (main.name !== MAIN_PACKAGE) problems.push(`${MAIN_MANIFEST} is named ${main.name}, not ${MAIN_PACKAGE}`);
  if (main.files?.includes('native')) problems.push(`${MAIN_MANIFEST} ships native/: the browsers belong in the platform packages`);
  const pins = main.optionalDependencies;
  if (pins === undefined) {
    problems.push(`${MAIN_MANIFEST} has no optionalDependencies on the platform packages`);
  } else {
    const want = Object.keys(pinsFor(main.version)).sort().join(',');
    if (Object.keys(pins).sort().join(',') !== want) problems.push(`optionalDependencies of ${MAIN_PACKAGE} must be exactly: ${want}`);
    for (const [name, pin] of Object.entries(pins)) {
      if (pin !== main.version) problems.push(`${MAIN_PACKAGE}@${main.version} pins ${name}@${pin}: pins must equal the package's own version`);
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
