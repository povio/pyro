// Compressed-size budgets of packed npm tarballs.
//
//   node scripts/npm/check-sizes.mjs DIR [--layout bundled|thin|platforms]
//
//   bundled   (default) the one whole @povio/pyro tarball: the 185 MiB ceiling only, as always.
//   thin      the one thin @povio/pyro tarball (platform layout): 4 MiB.
//   platforms the four platform tarballs, each against its own budget.
//
// npm sends a tarball base64-encoded in one request: the registry accepted 195,675,050 bytes
// (0.0.50-rc.6) and rejected 204,910,000 bytes with 413 Payload Too Large (0.0.50-rc.8). The 185 MiB
// ceiling, under the largest size known to be accepted, applies to every tarball. The platform
// packages are far smaller; measured with gzip -9 on 0.0.17: darwin-arm64 40.1 MB, darwin-x64
// 35.2 MB, linux-arm64 55.3 MB, linux-x64 58.0 MB, the thin package 0.55 MB. Their budgets leave
// about 40% above that, so a package that grows by a third fails here, not at the registry.
import { readdirSync, realpathSync, statSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const MiB = 1024 * 1024;
export const CEILING = 185 * MiB;
export const BUDGETS = { 'darwin-arm64': 56, 'darwin-x64': 50, 'linux-arm64': 78, 'linux-x64': 82 };
export const THIN_BUDGET = 4;
const EXPECTED = { bundled: 1, thin: 1, platforms: 4 };

export function checkSizes(dir, layout = 'bundled') {
  if (!(layout in EXPECTED)) throw new Error(`unknown layout ${layout}`);
  const files = readdirSync(dir).filter(file => file.endsWith('.tgz'));
  if (files.length !== EXPECTED[layout]) throw new Error(`expected ${EXPECTED[layout]} tarballs (${layout}), found ${files.length}: ${files}`);
  const lines = [];
  for (const file of files) {
    const size = statSync(join(dir, file)).size;
    const platform = Object.keys(BUDGETS).find(name => file.startsWith(`povio-pyro-${name}-`));
    const budget = layout === 'bundled' ? CEILING : (platform ? BUDGETS[platform] : THIN_BUDGET) * MiB;
    lines.push(`${file}: ${size} compressed bytes (budget ${budget})`);
    if (size > CEILING) throw new Error(`${file} exceeds the 185 MiB release budget`);
    if (size > budget) throw new Error(`${file} exceeds its ${budget} byte budget`);
  }
  return lines;
}

if (process.argv[1] && realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))) {
  const [dir, flag, layout] = process.argv.slice(2);
  if (!dir || (flag && (flag !== '--layout' || !layout))) throw new Error('Usage: node scripts/npm/check-sizes.mjs DIR [--layout bundled|thin|platforms]');
  console.log(checkSizes(resolve(dir), layout).join('\n'));
}
