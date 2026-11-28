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
- assembles, signs and checks the three archives (`scripts/release/assemble.sh`);
- tests the client against the extracted ARM64 browsers;
- publishes the five npm packages (the four platform packages first, `@povio/pyro` last) and
  creates the GitHub release with all six assets and generated notes, then
  downloads them and verifies the checksums.

A release candidate tag makes a GitHub prerelease and publishes to npm `next`.
Linux release executables have debug information removed from staged copies
before bundle tests; build outputs and runtime symbols are retained. Published
Linux binaries therefore do not include source-line debug information. The npm
release is five packages: `@povio/pyro` (JavaScript only, about 0.5 MB) and
`@povio/pyro-darwin-arm64`, `-darwin-x64`, `-linux-arm64`, `-linux-x64`, each
holding one browser in the layout the monolithic package had under
`native/<platform>-<arch>/` (`pyro`, and on Linux `lib/` with the ICU libraries
beside it, found through the binary's `$ORIGIN/lib` rpath). `@povio/pyro` lists the four as
`optionalDependencies` at exactly its own version, and its client resolves the
browser from the installed one (`packages/pyro/src/binary.ts`). The registry takes a package in one
base64-encoded request and has a size limit: it accepted 195,675,050 bytes
(0.0.50-rc.6) and rejected 204,910,000 bytes with `413 Payload Too Large`
(0.0.50-rc.8). Every tarball must stay under the workflow's 185 MiB ceiling, and
each package has a budget of its own in the `package` job (measured sizes, gzip -9:
darwin-arm64 40.1 MB, darwin-x64 35.2 MB, linux-arm64 55.3 MB, linux-x64 58.0 MB,
thin 0.55 MB). The four browsers have no
symbol table (macOS copies are signed again with the JIT entitlement), and every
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

The `@povio/pyro-darwin-arm64` browser is the fork build, with the patched
JavaScriptCore linked into it (the PGO build of the `fork` job, as before); the
Linux packages carry the PGO Linux builds; the `@povio/pyro-darwin-x64` browser is the standard build. Every release archive's client therefore carries the fork browser, but
launches the browser of its own archive first.
`lp-m1` has no Rosetta 2, so the cross-compiled Intel browser first runs in the
npm smoke test, on GitHub's `macos-15-intel` runner (the one macOS job left on a
hosted runner).

The rest of this document is what those scripts do, and the manual procedure
for a release built outside CI.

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

Use `scripts/pack-test-client.sh OUT_DIR` once; the client is the thin
`@povio/pyro` package, which needs no staged browser (the archive's own browser
sits beside it and is found first). Unpack that exact resulting TGZ as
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
