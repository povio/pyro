// Checks the packed tarballs themselves, the artifact that is smoked and published:
//
//   node scripts/npm/check-tarballs.mjs DIR [--only darwin-arm64,...]
//
// DIR holds the thin package's tarball and the platform tarballs. Fails unless every
// tarball's package.json has the expected name, all share one version, the thin package
// pins exactly the four platform packages at that version and ships no native/, and each
// platform tarball holds an executable `pyro` (plus, for Linux, its ICU libraries in lib/)
// and the os/cpu/libc restrictions. `--only` is for local runs; CI checks all five.
import { execFileSync } from 'node:child_process';
import { readdirSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { MAIN_PACKAGE, PLATFORMS, pinsFor } from './platforms.mjs';

const tar = (...args) => execFileSync('tar', args, { encoding: 'utf8', maxBuffer: 1 << 28 });

export function checkTarballs(dir, { only } = {}) {
  const problems = [];
  const files = readdirSync(dir).filter(name => name.endsWith('.tgz'));
  const read = file => JSON.parse(tar('-xOzf', join(dir, file), 'package/package.json'));
  const thinFiles = files.filter(name => /^povio-pyro-\d/.test(name));
  if (thinFiles.length !== 1) throw new Error(`expected one thin tarball (povio-pyro-VERSION.tgz) in ${dir}, found ${thinFiles.length}`);
  const thin = read(thinFiles[0]);
  if (thin.name !== MAIN_PACKAGE) problems.push(`${thinFiles[0]} is ${thin.name}`);
  const listing = tar('-tzf', join(dir, thinFiles[0])).split('\n');
  if (listing.some(path => path.startsWith('package/native/'))) problems.push(`${thinFiles[0]} ships native/`);
  if (!listing.includes('package/dist/cli.js')) problems.push(`${thinFiles[0]} has no dist/cli.js`);
  if (JSON.stringify(thin.optionalDependencies) !== JSON.stringify(pinsFor(thin.version))) {
    problems.push(`${thinFiles[0]}: optionalDependencies ${JSON.stringify(thin.optionalDependencies)} are not exactly the four platform packages at ${thin.version}`);
  }
  const checked = [thinFiles[0]];
  for (const platform of PLATFORMS.filter(platform => !only || only.includes(platform.id))) {
    const file = `povio-pyro-${platform.id}-${thin.version}.tgz`;
    if (!files.includes(file)) { problems.push(`missing ${file}`); continue; }
    checked.push(file);
    const pkg = read(file);
    if (pkg.name !== platform.name) problems.push(`${file} is ${pkg.name}, not ${platform.name}`);
    if (pkg.version !== thin.version) problems.push(`${file} is at ${pkg.version}, the thin package at ${thin.version}`);
    if (JSON.stringify(pkg.os) !== JSON.stringify([platform.os]) || JSON.stringify(pkg.cpu) !== JSON.stringify([platform.cpu])) problems.push(`${file}: os/cpu are ${JSON.stringify(pkg.os)}/${JSON.stringify(pkg.cpu)}`);
    if (JSON.stringify(pkg.libc) !== JSON.stringify(platform.libc ? [platform.libc] : undefined)) problems.push(`${file}: libc is ${JSON.stringify(pkg.libc)}`);
    const long = tar('-tvzf', join(dir, file)).split('\n').filter(Boolean);
    const entry = long.find(line => line.endsWith(' package/pyro'));
    if (!entry || entry[3] !== 'x') problems.push(`${file}: package/pyro is missing or not executable (${entry ?? 'absent'})`);
    if (platform.os === 'linux') {
      for (const part of ['uc', 'i18n', 'data']) {
        if (!long.some(line => new RegExp(` package/lib/libicu${part}\\.so\\.\\d+`).test(line))) problems.push(`${file}: no lib/libicu${part}.so.*`);
      }
    }
  }
  const extra = files.filter(name => !checked.includes(name) && !(only && PLATFORMS.some(platform => name.startsWith(`povio-pyro-${platform.id}-`))));
  if (extra.length) problems.push(`unexpected tarballs: ${extra.join(', ')}`);
  if (problems.length) throw new Error(`Tarball check failed:\n  ${problems.join('\n  ')}`);
  return { version: thin.version, checked };
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [dir, flag, list] = process.argv.slice(2);
  if (!dir || (flag && (flag !== '--only' || !list))) throw new Error('Usage: node scripts/npm/check-tarballs.mjs DIR [--only darwin-arm64,...]');
  const { version, checked } = checkTarballs(resolve(dir), { only: list?.split(',') });
  console.log(`${checked.length} tarballs at ${version}: ${checked.join(', ')}`);
}
