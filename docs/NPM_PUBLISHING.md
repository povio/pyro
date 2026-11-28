# Publishing @povio/pyro

Five public npm packages, all at the same version:

| Package | Contents | Restrictions |
| --- | --- | --- |
| `@povio/pyro` | the testing API and the `pyro` CLI launcher (JavaScript only), source in `packages/pyro` | none; `optionalDependencies` on the four below at exactly its version |
| `@povio/pyro-darwin-arm64` | `pyro` (fork build, patched JavaScriptCore linked in) | `os: darwin`, `cpu: arm64` |
| `@povio/pyro-darwin-x64` | `pyro` (system JavaScriptCore, no fork mode) | `os: darwin`, `cpu: x64` |
| `@povio/pyro-linux-arm64` | `pyro` (fork build) and `lib/` (ICU) | `os: linux`, `cpu: arm64`, `libc: glibc` |
| `@povio/pyro-linux-x64` | `pyro` (fork build) and `lib/` (ICU) | `os: linux`, `cpu: x64`, `libc: glibc` |

The platform packages' manifests are in `packages/pyro-platforms/<platform>-<arch>/`; the browsers are
staged into them at pack time (`scripts/npm/pack-packages.mjs`), never committed. The layout inside
each is the one `native/<platform>-<arch>/` had in the monolithic package: the Linux browser finds its
ICU libraries through an `$ORIGIN/lib` rpath, so `pyro` and `lib/` must stay together.
The browsers require macOS 14 or newer, or Linux with glibc 2.39+ (Ubuntu 24.04,
Debian 13, Fedora 40 or newer) on x64 or arm64. Remote CDP connections can be used from
other operating systems; `@povio/pyro` deliberately has no `os` restriction.

The client resolves the browser as `PYRO_BIN`, then the release-archive sibling, then the
installed platform package (`createRequire(import.meta.url).resolve('@povio/pyro-<platform>-<arch>/package.json')`),
then a `native/<platform>-<arch>/pyro` inside `@povio/pyro` (a hand-staged development build; release
packages have none). Without a browser it says which package is missing and why (an optional
dependency skipped by `--omit=optional`, a lockfile from another platform, an unsupported platform).

Both browsers have rendering enabled. The **arm64 browser is the fork-capable
build**: the patched JavaScriptCore is linked into it (a static archive,
`scripts/jsc/build.sh`), so fork mode (`--fork`) and the patched engine's fast
paths work out of the box with no library beside it. The Intel browser uses
**system JavaScriptCore** (the patched library is built for arm64 only), so it
has no fork mode. Packing refuses a `lib/libJavaScriptCore.*` left by a
build that still shipped the library. No install-time scripts or downloads run.

## One-time npm setup

An npm account with publish rights to the `@povio` scope is required, and the four platform
names must exist before trusted publishing can be configured for them (npm only lets a trusted
publisher be attached to a package that exists).

1. **Create the four names.** An org owner with 2FA publishes, once per package, a placeholder
   `0.0.0` of `@povio/pyro-darwin-arm64`, `@povio/pyro-darwin-x64`, `@povio/pyro-linux-arm64` and
   `@povio/pyro-linux-x64`: a directory with a `package.json` (the name, `"version": "0.0.0"`,
   `"description": "Placeholder; the real packages are published by CI"`, the same `license`,
   `repository` and `os`/`cpu`/`libc` fields as `packages/pyro-platforms/<platform>/package.json`) and a README
   saying that it is a placeholder, no binary. `npm publish --access public --tag placeholder`
   (a non-`latest` tag, so that `latest` is never `0.0.0`; without `--tag` npm sets `latest`).
   `@povio/pyro` itself already exists.
2. **Trusted publishing, per package** (all five), in the package's settings on npmjs.com:
   - Provider: GitHub Actions
   - Organization/user: `povio`
   - Repository: `pyro`
   - Workflow filename: `publish-npm.yml`
   - Environment: leave blank (the workflow does not use a GitHub Environment)
3. Check each package: access **public**, and in "Publishing access" the strictest setting that
   still allows trusted publishing (require 2FA and disallow tokens is fine: the OIDC publish needs
   no token). Leave `NPM_TOKEN` unset (see below).

The workflow is `.github/workflows/publish-npm.yml`; it publishes only after testing the exact
packed tarballs on Linux x64, Linux arm64 and macOS arm64 with Node 22 and Bun
(`scripts/npm/smoke-install.sh`: the thin package plus the platform package, installed from
the tarballs; the thin package alone must fail with the error that names its platform package),
and verifying that the client imports on Linux. The darwin-x64 package has no runner that can
execute it; its tarball's contents are checked (`scripts/npm/check-tarballs.mjs`).

Alternatively, bootstrapping through GitHub Actions is supported by adding a
repository secret named `NPM_TOKEN` with a granular npm token permitted to
create/publish these packages and bypass 2FA. It is exposed only to the publish
step; remove it after switching to trusted publishing.

The publish job has `id-token: write` and uses Node 24
and npm 11 for OIDC publishing. npm automatically adds provenance for trusted
publishing from a public repository. See
[npm trusted publishing](https://docs.npmjs.com/trusted-publishers/).

Commit and push the workflow before the next release tag. The first automated
release must use a new version (a placeholder `0.0.0` does not count).
Configure the trusted publishers when ready for that release: npm requires the
first successful publication within two days of configuration, or the
configuration expires and must be recreated.

### Publishing by hand

A manual release needs all five tarballs. Build the four browsers, stage them as
`DIR/<platform>-<arch>/pyro` (Linux: with `lib/`), then from the repository root:

```sh
node scripts/npm/release.mjs vX.Y.Z --write     # stamps all five manifests and the pins
(cd packages/pyro && bun install --frozen-lockfile && npm pack --pack-destination ../../out)
node scripts/npm/pack-packages.mjs --native DIR --out out
node scripts/npm/check-tarballs.mjs out
cd out
for p in darwin-arm64 darwin-x64 linux-arm64 linux-x64; do npm publish ./povio-pyro-$p-X.Y.Z.tgz --access public --tag latest; done
npm publish ./povio-pyro-X.Y.Z.tgz --access public --tag latest      # last
```

For an RC version, use `--tag next`.

## Release tags

| Git tag | npm version | npm dist-tag |
| --- | --- | --- |
| `v0.0.18` | `0.0.18` | `latest` |
| `v0.0.18-rc.1` | `0.0.18-rc.1` | `next` |
| `v0.0.18-rc` | `0.0.18-rc` | `next` |

Tags must include `v`. Other prerelease labels, build metadata and malformed tags
fail validation before any browser build or publication. Publishing a stable
version does not move `next`; that tag continues pointing at the last RC.

The Git tag is the source of truth. **No version edits are needed** in
`package.json`, `Cargo.toml`, or `Cargo.lock` before a GitHub release.
Commit and push the code you want to release, then create and push the tag:

```sh
git tag v0.0.18-rc.1
git push origin v0.0.18-rc.1
```

Pushing the tag starts the publishing workflow. CI writes the version (without
the leading `v`, including any RC suffix) into the npm manifest and Cargo
workspace manifest, then runs `cargo update --workspace` to refresh workspace
versions in `Cargo.lock` while preserving locked external dependencies. All
five package manifests and the thin package's pins are stamped; the native builds and npm packaging
use the same generated manifests. Native builds
still run with `--locked`, and the browser's reported version is checked against
the tag. These version edits stay in CI; they are not committed back to the branch.

Use a new version for each publication: npm versions cannot be reused.
If a job fails before publication, re-run the failed workflow jobs after fixing
external configuration, or create a new version/tag for source changes.

The publish step publishes the four platform packages first and `@povio/pyro` last, so a
thin package on the registry always finds its platform packages. For each package it tries
`npm publish` up to four times and succeeds once the version is on the registry, so re-running it
after a partial failure is safe: a package whose version already exists is skipped, not an error.
A transient Sigstore failure (npm `TLOG_CREATE_ENTRY_ERROR`, 409 "an equivalent
entry already exists in the transparency log": a provenance record that timed
out on the client after Rekor stored it) happens before the upload and is
retried with a new signature. v0.0.45 failed that way with no retry: its GitHub
release has every asset, but npm never got 0.0.45.

## Local package checks

Local `npm publish` uses the version in the local manifest; it does not infer a
Git tag. To prepare a different version locally without editing manifests by
hand, run from the repository root **before rebuilding the native binaries**:

```sh
node scripts/npm/release.mjs v0.0.18-rc.1 --write
cargo update --workspace
```

Without `--write`, the release script only validates the tag and prints its
version and npm dist-tag. It does not change any files.

```sh
cd packages/pyro
bun install --frozen-lockfile
bun run build
bun run test:package
```

To pack locally without all four browsers, build the browser of this machine (for example
`PYRO_JSC=system cargo build --locked --release -p pyro --features render`), put it at
`DIR/darwin-arm64/pyro` (macOS keeps its ad hoc signature and JIT entitlement: do not strip or
re-sign it), and pack just that platform. `--only` is refused when `CI` is set, so it cannot weaken
a release:

```sh
(cd packages/pyro && npm pack --pack-destination ../../out)          # the thin package
node scripts/npm/pack-packages.mjs --native DIR --out out --only darwin-arm64
node scripts/npm/check-tarballs.mjs out --only darwin-arm64
scripts/npm/smoke-install.sh out                                      # install and smoke this machine's pair
```

`prepack` of the thin package builds JavaScript and declarations, checks that the five manifests
agree on the version and the pins, and copies the root `LICENSE` and `NOTICE`. `pack-packages.mjs`
verifies each browser's format and CPU (Mach-O or ELF), the ICU libraries and rpath of the Linux
ones, sets executable permissions and packs. The generated native files, `dist/`, copied notices
and tarballs are ignored by git. Tarballs are named `povio-pyro-<version>.tgz` and
`povio-pyro-<platform>-<arch>-<version>.tgz`.

`scripts/pack-test-client.sh OUT_DIR [ARCHIVE_DIR]` packs the thin client and can additionally unpack it
into a release archive's `pyro-client/` directory.

The workflow's `npm-package` artifact holds the exact five tarballs that the smoke tests install and
the publish job publishes. To test one manually, run `scripts/npm/smoke-install.sh` on the unpacked
artifact directory, or install the thin tarball and your platform's tarball into a clean project
with `npm install --ignore-scripts /absolute/path/thin.tgz /absolute/path/platform.tgz`.
