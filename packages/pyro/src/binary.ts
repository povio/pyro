import { readFileSync, statSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const isFile = (path: string) => statSync(path, { throwIfNoEntry: false })?.isFile() === true;

function version(manifest: string): string | undefined {
  try {
    return JSON.parse(readFileSync(manifest, 'utf8')).version;
  } catch {
    return undefined;
  }
}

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
 *
 * Order: PYRO_BIN; the browser beside a release archive's client; the browser
 * bundled in this package (`native/<platform>-<arch>/pyro`); the platform package
 * (`@povio/pyro-<platform>-<arch>`, an optional dependency of the thin layout);
 * then an error.
 *
 * The bundled browser comes before the platform package on purpose. While the
 * package is published whole (stage 1 of docs/RELEASING.md), a platform package
 * of some other version can sit in node_modules (an old release's, hoisted from
 * another dependency): it must not shadow the browser of this exact version.
 * Once the package is thin (stage 2) it has no native/, so the platform package
 * is what is found; the reverse risk, a stale native/ shadowing a newer platform
 * package, does not arise in an install because the thin package's tarball
 * replaces the whole directory, and the platform package it finds is the one its
 * exact-version pin installed. A platform package whose version is not this
 * package's is refused here too (an install that skipped the pin), not launched.
 */
export function resolveBinary({
  platform = process.platform as string,
  arch = process.arch as string,
  root = fileURLToPath(new URL('../', import.meta.url)),
  env = process.env,
  from = import.meta.url,
}: { platform?: string; arch?: string; root?: string; env?: NodeJS.ProcessEnv; from?: string } = {}): string {
  if (env.PYRO_BIN) return env.PYRO_BIN;
  const exe = platform === 'win32' ? 'pyro.exe' : 'pyro';
  // A release archive unpacks the client beside the browser it ships (the
  // standard or the fork build); that one wins over the package's own.
  const sibling = join(root, '..', exe);
  if (isFile(sibling)) return sibling;
  const bundled = join(root, 'native', `${platform}-${arch}`, exe);
  if (isFile(bundled)) return bundled;
  const supported =
    (['darwin', 'linux'].includes(platform) && ['arm64', 'x64'].includes(arch)) ||
    (platform === 'win32' && arch === 'x64');
  if (!supported) {
    throw new Error(`Pyro has no bundled browser for ${platform}-${arch}. The browser supports macOS 14+ and Linux (glibc 2.39+) on arm64 and x64, and Windows on x64 (stable releases only). Use Pyro.connect() for a remote browser, or set PYRO_BIN.`);
  }
  const name = `@povio/pyro-${platform}-${arch}`;
  // The platform package keeps the layout of native/<platform>-<arch>/: `pyro` (or `pyro.exe` on Windows), and on Linux `lib/` beside it.
  const packageDir = platformPackageDir(name, from);
  if (packageDir) {
    const packaged = join(packageDir, exe);
    if (!isFile(packaged)) {
      throw new Error(`${name} is installed (${packageDir}) but holds no browser (missing ${packaged}). Reinstall it at the same version as @povio/pyro, or set PYRO_BIN to a built browser.`);
    }
    const own = version(join(root, 'package.json'));
    const theirs = version(join(packageDir, 'package.json'));
    if (own && theirs && own !== theirs) {
      throw new Error(`${name}@${theirs} is installed, but @povio/pyro is ${own}: they must be the same version. Reinstall both (delete node_modules and run the install again), or set PYRO_BIN to a built browser.`);
    }
    return packaged;
  }
  // The first sentence is what the package has always said; the rest is for the platform layout, where the
  // browser is an optional dependency that an install can have skipped.
  throw new Error([
    `Missing bundled browser: ${bundled}. Reinstall @povio/pyro or set PYRO_BIN to a built browser.`,
    `The platform package ${name} is not installed either. In the platform layout @povio/pyro has no browser of its own: it is an optional dependency, and npm, pnpm, yarn and bun install only the one that matches the machine they run on. Usual causes:`,
    `  - the install used --omit=optional, --no-optional or --ignore-optional (or NPM_CONFIG_OPTIONAL=false);`,
    `  - the lockfile or node_modules was created on another platform (a macOS lockfile used on Linux, or node_modules copied between Docker stages or machines);`,
    `  - the platform is unsupported: the browser needs macOS 14+ or Linux with glibc 2.39+ (not musl/Alpine) on arm64 or x64, or Windows x64 on stable releases (Windows binaries are not built for RCs);`,
    `  - the package was installed from a checkout, which has no browser.`,
    `Fix: reinstall on the machine that runs Pyro without omitting optional dependencies (e.g. delete node_modules and run npm install), or install for the target explicitly (npm install --os=${platform} --cpu=${arch}${platform === 'linux' ? ' --libc=glibc' : ''}), or set PYRO_BIN to a built browser, or use Pyro.connect() for a remote one.`,
  ].join('\n'));
}
