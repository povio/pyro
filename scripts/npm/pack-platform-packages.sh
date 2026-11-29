#!/usr/bin/env bash
# Packs the four platform packages from the build jobs' browsers, recompresses them with zopfli, and
# runs their size and tarball checks. One entry point for the release workflow's two users of it
# (the additive job after a bundled release, and the package job of a platform-layout release).
#
#   scripts/npm/pack-platform-packages.sh NATIVE_DIR OUT_DIR VERSION
#
# NATIVE_DIR holds <platform>-<arch>/pyro (Linux: with lib/), as the native-* artifacts merge.
set -euo pipefail
native="${1:?usage: $0 NATIVE_DIR OUT_DIR VERSION}"
out="${2:?usage: $0 NATIVE_DIR OUT_DIR VERSION}"
version="${3:?usage: $0 NATIVE_DIR OUT_DIR VERSION}"
here="$(cd "$(dirname "$0")" && pwd)"
mkdir -p "$out"
node "$here/pack-packages.mjs" --native "$native" --out "$out"
"$here/recompress.sh" "$out"
node "$here/check-sizes.mjs" "$out" --layout platforms
node "$here/check-tarballs.mjs" "$out" --layout platforms --version "$version"
