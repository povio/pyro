// Prepack of the thin `@povio/pyro` package (JavaScript only; the browsers are in
// the platform packages, scripts/npm/pack-packages.mjs). Refuses to pack when the
// five manifests disagree on the version or the pins.
import { chmodSync, copyFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { checkManifests } from './platforms.mjs';

const root = new URL('../../', import.meta.url);
const pkg = new URL('packages/pyro/', root);
checkManifests(fileURLToPath(root));
for (const name of ['LICENSE', 'NOTICE']) copyFileSync(new URL(name, root), new URL(name, pkg));
chmodSync(new URL('dist/cli.js', pkg), 0o755);
