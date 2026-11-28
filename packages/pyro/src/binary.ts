import { statSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const isFile = (path: string) => statSync(path, { throwIfNoEntry: false })?.isFile() === true;

/** The directory of the installed `@povio/pyro-<platform>-<arch>` package, or undefined when it is not installed. */
function platformPackageDir(name: string, from: string): string | undefined {
  try {
    return dirname(createRequire(from).resolve(`${name}/package.json`));
  } catch {
    return undefined;
  }
}

/**
 * Shared by the CLI and launch(); never fall back to our own CLI on PATH.
 * Order: PYRO_BIN, the browser beside a release archive's client, the platform
 * package (an optional dependency of this one), then a `native/<platform>-<arch>/`
 * directory in this package (a monolithic development build).
 */
export function resolveBinary({
  platform = process.platform as string,
  arch = process.arch as string,
  root = fileURLToPath(new URL('../', import.meta.url)),
  env = process.env,
  from = import.meta.url,
}: { platform?: string; arch?: string; root?: string; env?: NodeJS.ProcessEnv; from?: string } = {}): string {
  if (env.PYRO_BIN) return env.PYRO_BIN;
  // A release archive unpacks the client beside the browser it ships (the
  // standard or the fork build); that one wins over the package's own.
  const sibling = join(root, '..', 'pyro');
  if (isFile(sibling)) return sibling;
  const supported = ['darwin', 'linux'].includes(platform) && ['arm64', 'x64'].includes(arch);
  const name = `@povio/pyro-${platform}-${arch}`;
  // The platform package keeps the layout of native/<platform>-<arch>/: `pyro`, and on Linux `lib/` beside it.
  const packageDir = supported ? platformPackageDir(name, from) : undefined;
  if (packageDir && isFile(join(packageDir, 'pyro'))) return join(packageDir, 'pyro');
  const bundled = join(root, 'native', `${platform}-${arch}`, 'pyro');
  if (isFile(bundled)) return bundled;
  if (!supported) {
    throw new Error(`Pyro has no bundled browser for ${platform}-${arch}. The browser supports macOS 14+ and Linux (glibc 2.39+) on arm64 and x64. Use Pyro.connect() for a remote browser, or set PYRO_BIN.`);
  }
  if (packageDir) {
    throw new Error(`${name} is installed (${packageDir}) but holds no browser (missing ${join(packageDir, 'pyro')}). Reinstall it at the same version as @povio/pyro, or set PYRO_BIN to a built browser.`);
  }
  throw new Error([
    `Pyro's browser for ${platform}-${arch} is missing: the package ${name} is not installed.`,
    `It is an optional dependency of @povio/pyro, and npm, pnpm, yarn and bun install only the one that matches the machine they run on. Usual causes:`,
    `  - the install used --omit=optional, --no-optional or --ignore-optional (or NPM_CONFIG_OPTIONAL=false);`,
    `  - the lockfile or node_modules was created on another platform (a macOS lockfile used on Linux, or node_modules copied between Docker stages or machines);`,
    `  - the platform is unsupported: the browser needs macOS 14+ or Linux with glibc 2.39+ (not musl/Alpine) on arm64 or x64.`,
    `Fix: reinstall on the machine that runs Pyro without omitting optional dependencies (e.g. delete node_modules and run npm install), or install for the target explicitly (npm install --os=${platform} --cpu=${arch}${platform === 'linux' ? ' --libc=glibc' : ''}), or set PYRO_BIN to a built browser, or use Pyro.connect() for a remote one.`,
  ].join('\n'));
}
