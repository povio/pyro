// Checks packed tarballs, the artifact that is smoked and published:
//
//   node scripts/npm/check-tarballs.mjs DIR [--layout bundled|platform|platforms] [--only darwin-arm64,...] [--version X.Y.Z]
//
//   bundled    (default) DIR holds the one whole `@povio/pyro` tarball, as released today: its
//              native/<platform>-<arch>/pyro is an executable for each of the four platforms (Linux:
//              with ICU in lib/) and it has no optionalDependencies.
//   platform   DIR holds the thin `@povio/pyro` and the four platform tarballs: the thin one ships no
//              native/ and pins exactly the four platform packages at its version; each platform
//              tarball holds an executable `pyro` (Linux: ICU in lib/) and its os/cpu/libc restrictions.
//   platforms  DIR holds just the four platform tarballs (the additive stage-1 job), all at one
//              version (--version: that one).
//
// `--only` limits the platforms checked, for local runs; CI checks all four.
import { execFileSync } from 'node:child_process';
import { readdirSync, realpathSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { LAYOUTS, MAIN_PACKAGE, PLATFORMS, pinsFor } from './platforms.mjs';

const tar = (...args) => execFileSync('tar', args, { encoding: 'utf8', maxBuffer: 1 << 28 });
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const executable = (long, path) => {
  const entry = long.find(line => line.endsWith(` ${path}`));
  return entry?.[3] === 'x' ? undefined : `${path} is missing or not executable (${entry ?? 'absent'})`;
};
const icu = (long, prefix, label, problems) => {
  for (const part of ['uc', 'i18n', 'data']) {
    if (!long.some(line => new RegExp(` ${prefix}lib/libicu${part}\\.so\\.\\d+`).test(line))) problems.push(`${label}: no ${prefix}lib/libicu${part}.so.*`);
  }
};

export const LAYOUT_NAMES = [...LAYOUTS, 'platforms'];

export function checkTarballs(dir, { layout = 'bundled', only, version: wanted } = {}) {
  if (!LAYOUT_NAMES.includes(layout)) throw new Error(`unknown layout ${layout}; expected ${LAYOUT_NAMES.join(', ')}`);
  const problems = [];
  const files = readdirSync(dir).filter(name => name.endsWith('.tgz'));
  const read = file => JSON.parse(tar('-xOzf', join(dir, file), 'package/package.json'));
  const platforms = PLATFORMS.filter(platform => !only || only.includes(platform.id));
  const checked = [];
  let version = wanted;

  if (layout !== 'platforms') {
    const mainFiles = files.filter(name => /^povio-pyro-\d/.test(name));
    if (mainFiles.length !== 1) throw new Error(`expected one @povio/pyro tarball (povio-pyro-VERSION.tgz) in ${dir}, found ${mainFiles.length}`);
    const file = mainFiles[0];
    checked.push(file);
    const main = read(file);
    version = main.version;
    if (wanted && wanted !== version) problems.push(`${file} is at ${version}, not ${wanted}`);
    if (main.name !== MAIN_PACKAGE) problems.push(`${file} is ${main.name}`);
    const long = tar('-tvzf', join(dir, file)).split('\n').filter(Boolean);
    if (!long.some(line => line.endsWith(' package/dist/cli.js'))) problems.push(`${file} has no dist/cli.js`);
    const native = long.some(line => line.includes(' package/native/'));
    if (layout === 'bundled') {
      if (main.optionalDependencies) problems.push(`${file}: the whole package must not have optionalDependencies, has ${JSON.stringify(main.optionalDependencies)}`);
      for (const platform of platforms) {
        const problem = executable(long, `package/native/${platform.id}/pyro`);
        if (problem) problems.push(`${file}: ${problem}`);
        if (platform.os === 'linux') icu(long, `package/native/${platform.id}/`, file, problems);
      }
    } else {
      if (native) problems.push(`${file} ships native/`);
      if (!same(main.optionalDependencies, pinsFor(main.version))) {
        problems.push(`${file}: optionalDependencies ${JSON.stringify(main.optionalDependencies)} are not exactly the four platform packages at ${main.version}`);
      }
    }
  }

  if (layout !== 'bundled') {
    if (!version) {
      const found = files.map(name => /-(\d[^/]*)\.tgz$/.exec(name)?.[1]).filter(Boolean);
      version = found[0];
      if (!version) throw new Error(`no platform tarballs in ${dir}`);
    }
    for (const platform of platforms) {
      const file = `povio-pyro-${platform.id}-${version}.tgz`;
      if (!files.includes(file)) { problems.push(`missing ${file}`); continue; }
      checked.push(file);
      const pkg = read(file);
      if (pkg.name !== platform.name) problems.push(`${file} is ${pkg.name}, not ${platform.name}`);
      if (pkg.version !== version) problems.push(`${file} is at ${pkg.version}, not ${version}`);
      if (!same(pkg.os, [platform.os]) || !same(pkg.cpu, [platform.cpu])) problems.push(`${file}: os/cpu are ${JSON.stringify(pkg.os)}/${JSON.stringify(pkg.cpu)}`);
      if (!same(pkg.libc, platform.libc ? [platform.libc] : undefined)) problems.push(`${file}: libc is ${JSON.stringify(pkg.libc)}`);
      if (pkg.optionalDependencies || pkg.dependencies) problems.push(`${file} has dependencies`);
      const long = tar('-tvzf', join(dir, file)).split('\n').filter(Boolean);
      const problem = executable(long, 'package/pyro');
      if (problem) problems.push(`${file}: ${problem}`);
      if (platform.os === 'linux') icu(long, 'package/', file, problems);
    }
  }

  const extra = files.filter(name => !checked.includes(name) && !(only && PLATFORMS.some(platform => name.startsWith(`povio-pyro-${platform.id}-`))));
  if (extra.length) problems.push(`unexpected tarballs: ${extra.join(', ')}`);
  if (problems.length) throw new Error(`Tarball check failed (${layout}):\n  ${problems.join('\n  ')}`);
  return { version, checked };
}

if (process.argv[1] && realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))) {
  const args = process.argv.slice(2);
  const option = name => {
    const index = args.indexOf(name);
    return index < 0 ? undefined : args[index + 1];
  };
  const dir = args[0];
  const usage = 'Usage: node scripts/npm/check-tarballs.mjs DIR [--layout bundled|platform|platforms] [--only darwin-arm64,...] [--version X.Y.Z]';
  if (!dir || dir.startsWith('--') || args.length % 2 === 0 || args.slice(1).some((arg, index) => index % 2 === 0 && !['--layout', '--only', '--version'].includes(arg))) throw new Error(usage);
  const { version, checked } = checkTarballs(resolve(dir), { layout: option('--layout'), only: option('--only')?.split(','), version: option('--version') });
  console.log(`${checked.length} tarballs at ${version}: ${checked.join(', ')}`);
}
