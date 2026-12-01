#!/usr/bin/env bash
# Builds pyro for Linux inside Docker (scripts/linux/Dockerfile).
#
#   scripts/linux/build.sh                 # patched JSC (cached) + release binary
#   scripts/linux/build.sh cargo test ...  # run any command in the container instead
#
# The JSC build, cargo registry and target dir live in named Docker volumes so
# reruns are incremental. PLATFORM picks the architecture (default: the host's,
# linux/arm64 on Apple silicon; linux/amd64 runs under emulation there and is slow).
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
platform="${PLATFORM:-}"
arch="${platform#linux/}"; arch="${arch:-native}"
image="pyro-linux-build:$arch"

toolchain="$(sed -n 's/^channel = "\(.*\)"/\1/p' "$root/rust-toolchain.toml")"
docker build ${platform:+--platform "$platform"} --build-arg "RUST_TOOLCHAIN=${toolchain:-stable}" -t "$image" "$root/scripts/linux"

cmd=("$@")
if [[ ${#cmd[@]} -eq 0 ]]; then
    # fontconfig inside the browser, as CI links it (scripts/linux/static-fontconfig.sh).
    cmd=(bash -c 'scripts/jsc/build.sh && eval "$(scripts/linux/static-fontconfig.sh /target/fontconfig-static)" && cargo build --release -p pyro')
fi

docker run --rm ${platform:+--platform "$platform"} \
    -v "$root":/src \
    -v "pyro-jsc-$arch":/root/.cache/pyro \
    -v "pyro-cargo-$arch":/opt/cargo/registry \
    -v "pyro-target-$arch":/target \
    -e CARGO_TARGET_DIR=/target \
    -e JOBS \
    "$image" "${cmd[@]}"
