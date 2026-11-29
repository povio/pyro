// Turns packages/pyro/package.json into the thin manifest: no native/ in `files`, and the four
// platform packages as optionalDependencies pinned to exactly its own version. Only for
// PYRO_NPM_LAYOUT=platform, in the CI checkout of a release (after the version is stamped and
// `bun install --frozen-lockfile` has run: the lockfile does not know the pins). The manifest
// checked into git is the bundled one and stays so; nothing here runs in the default release.
//
//   node scripts/npm/thin-manifest.mjs [--write]
//
// Without --write it prints the thin manifest and changes nothing.
import { realpathSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { join, resolve } from 'node:path';
import { MAIN_MANIFEST, checkManifests, readJson, thinManifest } from './platforms.mjs';

const repo = fileURLToPath(new URL('../../', import.meta.url));

/** Rewrites `root`'s main manifest as the thin one (after checking the five manifests agree) and returns it. */
export function writeThinManifest(root = repo) {
  const bundledVersion = checkManifests(root);
  const thin = thinManifest(readJson(join(root, MAIN_MANIFEST)));
  checkManifests(root, { layout: 'platform', main: thin });
  writeFileSync(join(root, MAIN_MANIFEST), `${JSON.stringify(thin, null, 2)}\n`);
  return { version: bundledVersion, manifest: thin };
}

if (process.argv[1] && realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))) {
  const args = process.argv.slice(2);
  if (args.some(arg => arg !== '--write')) throw new Error('Usage: node scripts/npm/thin-manifest.mjs [--write]');
  if (args.includes('--write')) {
    const { version } = writeThinManifest();
    console.log(`${MAIN_MANIFEST} is now the thin manifest of ${version}`);
  } else {
    console.log(JSON.stringify(thinManifest(readJson(join(repo, MAIN_MANIFEST))), null, 2));
  }
}
