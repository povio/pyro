# Release packaging

## In CI (the normal way)

Push a tag `vX.Y.Z` (or `vX.Y.Z-rc.N`) on the commit to release. The
`publish-npm.yml` workflow then does everything below without local work:

- stamps the versions from the tag;
- builds the standard browsers and comparison workers for ARM64 and Intel (the
  macOS jobs run on the self-hosted Apple Silicon runner `lp-m1`; the Intel build
  is cross-compiled there);
- builds the fork variant against the patched JavaScriptCore (`jsc.yml`, which
  restores it from the Actions cache, or builds it on a miss);
- builds Linux x64 and arm64 against the Linux build of the same patched
  JavaScriptCore (`linux-build.yml`), bundles it with its ICU, and runs the
  client suite against each;
- exports the patched JavaScriptCore source (`scripts/release/jsc-source.sh`);
- checks every artifact the release job downloads against the `MANIFEST.sha256` (file names, sizes, sha256)
  its producing job wrote into it (`scripts/release/artifact-manifest.sh`), so a download that ends early fails
  there and names the file, not later in the assembly;
- assembles, signs and checks the three archives (`scripts/release/assemble.sh`);
- tests the client against the extracted ARM64 browsers;
- publishes the npm package and creates the GitHub release with all six assets
  and generated notes, then downloads them and verifies the checksums;
- afterwards, and only as a bonus, tries to publish the four
  `@povio/pyro-<platform>-<arch>` packages (see [npm layouts](#npm-layouts-bundled-and-platform)).
  That job cannot fail the release.

A release candidate tag makes a GitHub prerelease and publishes to npm `next`.
Linux release executables have debug information removed from staged copies
before bundle tests; build outputs and runtime symbols are retained. Published
Linux binaries therefore do not include source-line debug information. The
combined npm tarball must fit the workflow's 185 MiB compressed-size budget. The
registry takes the package in one base64-encoded request and has a size limit:
it accepted 195,675,050 bytes (0.0.50-rc.6) and rejected 204,910,000 bytes with
`413 Payload Too Large` (0.0.50-rc.8), so the budget stays under the largest
size known to be accepted. To fit, the npm package's four browsers have no
symbol table (macOS copies are signed again with the JIT entitlement), and the
tarball is recompressed with `zopfli --i5` (gzip format, about 3% smaller than `gzip -9`). Each build job smoke-runs its stripped
copy where the runner can execute it (`eval` in a page; on macOS also the
signature and the allow-jit entitlement), so a broken copy fails the release
before anything is published. The Intel macOS copy cannot run on `lp-m1` (no
Rosetta 2) and has no smoke leg since #387. Instead,
`scripts/release/same-code.py` checks that every section of each stripped macOS
copy is byte-for-byte the same as in the unstripped browser.

The release archives keep the symbols. Each npm browser is the same build as one
archive:

| npm platform | release archive with its symbols |
|---|---|
| darwin-arm64 | `pyro-rust-vX.Y.Z-macos-arm64-fork.tar.gz` |
| darwin-x64 | `pyro-rust-vX.Y.Z-macos-x64.tar.gz` |
| linux-arm64 | `pyro-rust-vX.Y.Z-linux-arm64.tar.gz` |
| linux-x64 | `pyro-rust-vX.Y.Z-linux-x64.tar.gz` |

A panic in an npm browser prints its message and source location (`file:line`)
but no usable backtrace: `RUST_BACKTRACE=1` shows no frames, and
`RUST_BACKTRACE=full` shows addresses without the executable's load address, so
they cannot be mapped to the archive's symbols offline
([#421](https://github.com/povio/pyro/issues/421)). To get a named backtrace,
reproduce with the archive's browser of the same version:

```sh
tar xzf pyro-rust-vX.Y.Z-macos-arm64-fork.tar.gz
PYRO_BIN="$PWD/pyro-rust-vX.Y.Z-macos-arm64-fork/pyro" RUST_BACKTRACE=1 npx pyro ...
```

A cold JavaScriptCore build takes about 7 minutes on a hosted runner (measured on
the first run). WPT calls the platform-specific JSC producers on `main` when their inputs change, so a tag normally
finds the build cached. macOS (`jsc.yml`) and each Linux architecture (`jsc-linux.yml`, via `linux-platform.yml`) are
independent: neither platform waits for the other's JSC build. Tags still build stamped release binaries and run all
package/archive checks; they do not reuse an unstamped CI browser.

The npm package's arm64 browser is the fork build, with the patched
JavaScriptCore linked into it; its Intel browser is the standard build. Every release archive's client therefore carries the fork browser, but
launches the browser of its own archive first.
`lp-m1` has no Rosetta 2, so the cross-compiled Intel browser first runs in the
npm smoke test, on GitHub's `macos-15-intel` runner (the one macOS job left on a
hosted runner).

The rest of this document is what those scripts do, and the manual procedure
for a release built outside CI.

## npm layouts: bundled and platform

`@povio/pyro` can be published in two layouts. The layout is chosen per release by the repository
variable `PYRO_NPM_LAYOUT` (Settings, Secrets and variables, Actions, Variables), read when the tag is pushed.
Unset, empty or any value other than `platform` means `bundled` (any other non-empty value also gives a
warning). There is deliberately no manual trigger or input: a dispatch would re-run a release.

| | `bundled` (the default, and what every release so far did) | `platform` (opt-in, stage 2) |
| --- | --- | --- |
| `@povio/pyro` | one package: the client and the four browsers under `native/<platform>-<arch>/` (about 183 MB) | the client only (about 0.5 MB); the four platform packages are `optionalDependencies` at exactly its version |
| `@povio/pyro-darwin-arm64`, `-darwin-x64`, `-linux-arm64`, `-linux-x64` | published after the release if they exist on npmjs.com; nothing depends on them | required: published before `@povio/pyro`, and a failure stops it |
| install | unchanged | the package manager installs the one platform package that matches the machine |

The platform packages hold the browser in the layout it has in `native/<platform>-<arch>/` (`pyro`, and on
Linux `lib/` with the ICU libraries beside it, found through the binary's `$ORIGIN/lib` rpath). Their manifests
are in `packages/pyro-platforms/<platform>-<arch>/` (`os`, `cpu` and, on Linux, `libc: glibc` restrict where
they install); the browsers are staged into them at pack time and never committed.

The checked-in `packages/pyro/package.json` is always the bundled manifest (`native` in `files`, no
`optionalDependencies`), so a local `npm pack` and every script behave as before. The thin manifest is made at
pack time by `scripts/npm/thin-manifest.mjs --write`, in the CI checkout of a `platform` release only.

### How the client finds its browser

`packages/pyro/src/binary.ts` tries, in order: `PYRO_BIN`; the `pyro` beside the client of a release archive;
the package's own `native/<platform>-<arch>/pyro` (bundled); the platform package
`@povio/pyro-<platform>-<arch>`; then an error that names both. Bundled comes first so that, in stage 1, an
old platform package lying in `node_modules` (an earlier release's, hoisted from another dependency) can never
shadow the browser that this exact `@povio/pyro` ships. In stage 2 the order has the reverse risk: a stale
`native/` directory would shadow a newer platform package. It cannot arise in an install, because installing
the thin tarball replaces the whole package directory, so there is no `native/`; the platform package it then
finds is the one its exact pin installed, and a platform package of another version than `@povio/pyro` is
refused with an error rather than launched.

### Stage 1: publish the platform packages beside the unchanged bundled package

No user impact: `@povio/pyro` is the same single tarball, packed, smoked and published by the same steps as
before. After `publish` succeeds, the job `platform-packages` (not required by any other job, and
`continue-on-error`) looks the four names up on npm. A name that does not exist yet gives
`::warning::@povio/pyro-<platform> does not exist on npmjs.com yet: it is skipped`, and if none exists the job
ends there with a second warning, having packed nothing. For the names that exist it packs, compresses and
checks the four tarballs (per-package size budgets, `scripts/npm/check-tarballs.mjs`) and publishes each one
on its own: a missing package, a 404, a 403 or a missing credential from npm (the trusted publisher not bound
yet) is a warning and a skip for that package; a version already on the registry is skipped; any other npm
failure is retried once and then also a warning and a skip, so this job never fails a package. (In stage 2 the
same script is strict: four attempts, then an error.)

The job cannot hold up a following release for long: the workflow's concurrency group (`publish-npm`, no
cancel-in-progress) makes a second tag's run wait until the running one has finished, `platform-packages`
included, so the job has its own 20-minute timeout. A run queued meanwhile simply starts when the job ends
(or times out, which `continue-on-error` absorbs); GitHub keeps only one pending run per group, so a third tag
pushed during the wait replaces a still-pending second one, as it already does today.

What the release manager sees until the npm owner has done the setup in
[NPM_PUBLISHING.md](NPM_PUBLISHING.md): a green workflow run whose `platform-packages` job carries warning
annotations ("does not exist on npmjs.com yet") and a step summary listing every package as skipped. The same
tag can be re-run later to publish them: published versions are skipped and the rest goes out.

### Stage 2: switch to the thin package

Do this in a later release, once stage 1 has published the platform packages of at least one release and an
install of them has been tried. Set `PYRO_NPM_LAYOUT=platform` before tagging. The workflow then:

1. makes the manifest thin in the `package` job and packs the thin tarball and the four platform tarballs
   (`npm-package` holds the thin one, `npm-platform-<platform>-<arch>` one platform package each);
2. smokes on each runner the thin tarball together with that runner's platform tarball, with Node and Bun,
   and then the thin tarball alone (`--omit=optional`), which must fail with the error naming the missing
   platform package. The darwin-x64 package has no runner (`lp-m1` has no Rosetta 2); `check-tarballs.mjs`
   checks its tarball;
3. in the `publish` job, **publishes the four platform packages first, strictly**: a package that does not
   exist, a publish npm refuses or one that keeps failing fails the job, and the thin `@povio/pyro` is then
   not published (a thin package without its platform packages would be broken for everyone). Only when all
   four are on the registry at this version does the existing step publish `@povio/pyro`. `platform-packages`
   is skipped in this mode: the same four packages are published by `publish`. A re-run after a failure skips
   what is already published;
4. attaches the thin tarball to the GitHub release instead of the whole one (`pyro-client/` in the archives
   needs no browser: the archive's own is found first). In stage 1 the release asset `povio-pyro-X.Y.Z.tgz` stays
   the whole package, as today; `paint-report.yml` takes the browser from it when it has one and from the macOS
   arm64 fork archive when it is thin.

Release notes for the first `platform` release must say:

- `npm install --omit=optional`, `--no-optional`, `NPM_CONFIG_OPTIONAL=false` and `pnpm install --no-optional`
  leave out the browser: Pyro then fails with an error naming the missing `@povio/pyro-<platform>-<arch>`;
- `node_modules` copied to another machine or Docker image of another OS or CPU (a macOS install copied into a
  Linux container, or an arm64 install into an x64 one) has the wrong browser: install on the target, or
  `npm install --os=linux --cpu=x64 --libc=glibc` (pnpm: `supportedArchitectures`);
- a lockfile created on another OS may lack the platform package for this machine: npm normally adds it,
  but an old npm or a pruned lockfile may not; regenerate the lockfile or install with `--force`;
- Alpine and other musl systems are not supported by the browser (glibc 2.39+), as before; in the platform
  layout the install simply gets no browser, where the bundled one installed a binary that could not run;
- `PYRO_BIN` and `Pyro.connect()` work as before. Anything that read `node_modules/@povio/pyro/native/`
  directly must look in `node_modules/@povio/pyro-<platform>-<arch>/` instead.

To go back, unset the variable: the next release is bundled again.

## Contents

Release assets contain a render-enabled `pyro`, the matching
`pyro-snapshot-compare`, and one identical `pyro` payload. For npm
releases, the [tag-triggered workflow](NPM_PUBLISHING.md#release-tags) sets all
versions automatically. For manual archive builds, run
`node scripts/npm/release.mjs vX.Y.Z --write` and `cargo update --workspace`
before building. Record the source commit,
input hashes and validation results; packaging alone is not functional testing.

Publish these six assets for a release version `X.Y.Z`:

- `pyro-rust-vX.Y.Z-macos-arm64.tar.gz`: system JavaScriptCore.
- `pyro-rust-vX.Y.Z-macos-x64.tar.gz`: system JavaScriptCore.
- `pyro-rust-vX.Y.Z-macos-arm64-fork.tar.gz`: patched JavaScriptCore, linked statically.
- `povio-pyro-X.Y.Z.tgz`: the same client included in all binary archives.
- `pyro-jsc-source-vX.Y.Z.tar.gz`: matching patched JavaScriptCore source.
- `SHA256SUMS.txt`: hashes of the five payload assets after signing and packing.

The standard builds use `PYRO_JSC=system`; the fork build uses the matching
`PYRO_JSC_DIR`. They are separate builds: source JSC selects a different module-loader
shim and timer integration, and is linked into the binary. Build the browser and comparison worker with
`--features render -p pyro -p pyro-render` from the repository directory so
its Cargo linker/signing configuration applies. Keep each completed build in a
separate staging location before building another variant.

Stage both standard macOS binaries in `packages/pyro/native/` as
described in [NPM_PUBLISHING.md](NPM_PUBLISHING.md), then use
`scripts/pack-test-client.sh OUT_DIR` once. Unpack that exact resulting TGZ as
`pyro-client/` beside the browser in every platform archive. Keep `LICENSE`
and `NOTICE` in each archive. Signing must affect staged copies, never the
original build outputs.

## Patched JavaScriptCore

The fork browser holds the patched JavaScriptCore: `scripts/jsc/build.sh` builds
one static archive (`lib/libJavaScriptCore.a`: JavaScriptCore, WTF, bmalloc) and
the build links it in, so the archive ships no library beside the browser (macOS;
Linux ships the ICU libraries the browser loads in `lib/`,
`scripts/release/bundle-icu-linux.sh`). The executables keep the signature and
`scripts/macos/jit.entitlements` the build's linker wrapper gave them. Verify
signatures and reject dynamic dependencies outside `/System` and `/usr/lib`.

JavaScriptCore is LGPL: a user who rebuilds it from the source asset relinks the
browser from this repository's source (AGPL, public) with `PYRO_JSC_DIR` pointing at
their build.

The fork archive includes upstream license/notices files under
`third-party/JavaScriptCore/` and a pointer to its matching source asset. Preserve
all upstream license headers and license files in the source asset. Include the
actual sparse WebKit source tree used for the build, including files introduced
by patches that Git may still classify as untracked. Exclude `.git` and generated
build directories, not source directories that happen to contain build tooling.
Also include `REVISION`, exact patches, the original build script and provenance.

The provided `webkit/` source is **already patched**. Rebuild it directly with the
same JSC-only CMake configuration; do not apply the patches again:

```sh
cmake -G Ninja -S webkit -B build \
  -DPORT=JSCOnly -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_OSX_DEPLOYMENT_TARGET=14.0 \
  -DENABLE_STATIC_JSC=ON -DDEVELOPER_MODE=OFF -DENABLE_TOOLS=OFF
pyro/scripts/jsc/archive.sh build out/lib/libJavaScriptCore.a
```

Use a real Ruby executable if the build environment's version-manager shim does
not work from the build directory. `archive.sh` builds the static libraries and
merges them, with the JIT subtarget's objects, into the one archive the browser
links (`PYRO_JSC_DIR=out`, with `inputs/` copied from a released build or from
`crates/pyro-jsc-sys/webkit`). The accompanying
`pyro/scripts/jsc/build.sh` can instead fetch a **fresh** upstream
checkout and apply the recorded inputs; do not point it at the supplied
already-patched tree.

## Validate before publishing

Extract archives into a fresh directory and inspect architecture, dependencies,
code signatures and JIT entitlements. Smoke the extracted ARM builds with the
matching SDK. The fork archive must report `fork: true`; standard archives report
`fork: false`. Exercise the bundled client's automatic binary discovery as well
as explicit `PYRO_BIN`, prepared-page retirement and screenshot capture
and comparison. Confirm the fork process loads its bundled library rather than a
build-cache path. Check the source archive includes its recorded revision,
patches, introduced files and notices.

Record Intel execution only if it actually ran; cross-compilation and dependency
checks are distinct evidence. Generate checksums last, upload only completed
payloads, then verify downloaded release assets against those checksums. Keep
release notes explicit about supported capabilities and validation limits.
