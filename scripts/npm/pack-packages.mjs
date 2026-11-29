// Stages each platform's browser into its package directory and packs the platform
// tarballs (the thin package is packed by pack-thin.mjs, the whole one by `npm pack` in packages/pyro).
//
//   node scripts/npm/pack-packages.mjs --native DIR --out DIR [--only darwin-arm64,...]
//
// DIR holds what the build jobs upload: DIR/<platform>-<arch>/pyro, and for Linux
// DIR/linux-<arch>/lib/ (the ICU libraries the browser loads through its $ORIGIN/lib
// rpath: the same layout the package shipped as native/<platform>-<arch>/). Every
// platform is required. `--only` packs a subset for a local run and is refused in CI.
import { chmodSync, copyFileSync, cpSync, mkdirSync, readFileSync, readdirSync, realpathSync, rmSync, statSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { join, resolve } from 'node:path';
import { MAIN_MANIFEST, PLATFORMS, checkManifests, readJson } from './platforms.mjs';

const repo = fileURLToPath(new URL('../../', import.meta.url));

/** Throws unless `file` is an executable of the platform's format and CPU (and, for Linux, finds its libraries beside it). */
export function checkBrowser(platform, file) {
  if (!statSync(file, { throwIfNoEntry: false })?.isFile()) throw new Error(`Missing ${file}. Build all four browsers before packing (see docs/NPM_PUBLISHING.md).`);
  const header = readFileSync(file).subarray(0, 20);
  if (platform.format === 'macho') {
    if (header.length < 8 || header.readUInt32LE(0) !== 0xfeedfacf || header.readUInt32LE(4) !== platform.machine) {
      throw new Error(`Expected a macOS ${platform.cpu} Mach-O executable: ${file}`);
    }
  } else if (header.length < 20 || header.readUInt32BE(0) !== 0x7f454c46 || header[4] !== 2 || header[5] !== 1 || header.readUInt16LE(18) !== platform.machine) {
    // ELF magic, 64-bit, little-endian, then e_machine at offset 18.
    throw new Error(`Expected a Linux ${platform.cpu} ELF file: ${file}`);
  }
}

/** The same checks the monolithic package made: no stale shared JavaScriptCore, ICU beside the Linux browsers. */
export function checkLayout(platform, dir) {
  const stale = platform.os === 'darwin' ? join(dir, 'lib/libJavaScriptCore.dylib') : join(dir, 'lib/libJavaScriptCore.so');
  if (statSync(stale, { throwIfNoEntry: false })) {
    throw new Error(`Stale ${stale}: the ${platform.id} browser links JavaScriptCore statically. Remove it and stage the current build (see docs/NPM_PUBLISHING.md).`);
  }
  if (platform.os === 'linux') {
    const lib = join(dir, 'lib');
    const icu = statSync(lib, { throwIfNoEntry: false })?.isDirectory() ? readdirSync(lib).filter(name => /^libicu(uc|i18n|data)\.so\.\d+/.test(name)) : [];
    for (const part of ['uc', 'i18n', 'data']) {
      if (!icu.some(name => name.startsWith(`libicu${part}.so.`))) throw new Error(`Missing libicu${part}.so.* in ${lib}: the Linux browser loads its ICU from lib/ beside it (scripts/release/bundle-icu-linux.sh).`);
    }
    if (!readFileSync(join(dir, 'pyro')).includes('$ORIGIN/lib')) throw new Error(`${join(dir, 'pyro')} has no $ORIGIN/lib rpath: it would not find the ICU libraries in lib/.`);
  }
}

export function packPlatforms({ native, out, only, ci = false, npm = 'npm', root = repo }) {
  const wanted = only ?? PLATFORMS.map(platform => platform.id);
  if (only && ci) throw new Error('--only is for local runs; a release packs all four platforms.');
  const unknown = wanted.filter(id => !PLATFORMS.some(platform => platform.id === id));
  if (unknown.length || wanted.length === 0) throw new Error(`Unknown platform ${unknown.join(', ')}; expected: ${PLATFORMS.map(platform => platform.id).join(', ')}`);
  // The checkout holds the bundled manifest (stage 1) or, in the platform layout, the thin one made by thin-manifest.mjs.
  checkManifests(root, { layout: readJson(join(root, MAIN_MANIFEST)).optionalDependencies ? 'platform' : 'bundled' });
  mkdirSync(out, { recursive: true });
  const tarballs = [];
  for (const platform of PLATFORMS.filter(platform => wanted.includes(platform.id))) {
    const source = join(native, platform.id);
    const target = join(root, platform.dir);
    checkBrowser(platform, join(source, 'pyro'));
    checkLayout(platform, source);
    // Start from the committed manifest and README only.
    rmSync(join(target, 'pyro'), { force: true });
    rmSync(join(target, 'lib'), { recursive: true, force: true });
    copyFileSync(join(source, 'pyro'), join(target, 'pyro'));
    // GitHub artifact downloads do not retain executable permissions.
    chmodSync(join(target, 'pyro'), 0o755);
    if (platform.os === 'linux') cpSync(join(source, 'lib'), join(target, 'lib'), { recursive: true });
    for (const name of ['LICENSE', 'NOTICE']) copyFileSync(join(root, name), join(target, name));
    const result = execFileSync(npm, ['pack', '--json', '--pack-destination', out], { cwd: target, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] });
    const [{ filename, files }] = JSON.parse(result);
    if (!files.some(file => file.path === 'pyro' && (file.mode & 0o111))) throw new Error(`${filename}: the browser is missing or not executable`);
    tarballs.push(join(out, filename));
  }
  return tarballs;
}

if (process.argv[1] && realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))) {
  const args = process.argv.slice(2);
  const option = name => {
    const index = args.indexOf(name);
    return index < 0 ? undefined : args[index + 1];
  };
  const native = option('--native');
  const out = option('--out');
  if (!native || !out || args.length % 2) throw new Error('Usage: node scripts/npm/pack-packages.mjs --native DIR --out DIR [--only darwin-arm64,...]');
  const only = option('--only')?.split(',');
  for (const file of packPlatforms({ native: resolve(native), out: resolve(out), only, ci: Boolean(process.env.CI) })) console.log(file);
}
