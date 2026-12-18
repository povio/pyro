#!/bin/sh
# Builds the Rust core, regenerates its Swift bindings and builds the app.
# Usage: ./build.sh [run [url]]   (the app's URL defaults to http://127.0.0.1:5301/)
set -eu
cd "$(dirname "$0")"
ROOT=$(cd ../.. && pwd)
PROFILE=${PROFILE:-test-fast}
(cd "$ROOT" && cargo build --profile "$PROFILE" -p pyro-studio)
OUT="$ROOT/target/$PROFILE"
GEN=$(mktemp -d)
"$OUT/uniffi-bindgen" generate --library "$OUT/libpyro_studio.dylib" --language swift --out-dir "$GEN"
cp "$GEN/pyro_studioFFI.h" Sources/pyro_studioFFI/include/
cp "$GEN/pyro_studioFFI.modulemap" Sources/pyro_studioFFI/include/module.modulemap
cp "$GEN/pyro_studio.swift" Sources/StudioMac/PyroStudio.generated.swift
rm -rf "$GEN"
PYRO_STUDIO_LIB="$OUT" swift build -c release
BIN=$(PYRO_STUDIO_LIB="$OUT" swift build -c release --show-bin-path)/StudioMac
# JavaScriptCore's JIT needs this entitlement in the process that hosts it.
codesign --force --sign - --entitlements "$ROOT/scripts/macos/jit.entitlements" "$BIN" 2>/dev/null || true
echo "built $BIN"
if [ "${1:-}" = run ]; then shift; exec "$BIN" "$@"; fi
