#!/usr/bin/env bash
# One command from a fresh Ubuntu 24.04 container (cloud dev sessions, throwaway VMs)
# to a working pyro, without the hours-long WebKit build.
#
#   scripts/linux/quick-setup.sh               # deps + patched JSC + Forge + build target/release/pyro
#   scripts/linux/quick-setup.sh --no-build    # everything except the build
#   scripts/linux/quick-setup.sh --prebuilt    # only download the latest release binary (seconds;
#                                              # the released code, not this checkout)
#
# Steps, each skipped when already done (re-running is cheap):
#   1. The Rust crates' system libraries (the --rust-only set of scripts/linux/setup.sh), only the missing ones.
#   2. The patched JavaScriptCore archive for this checkout's webkit/REVISION + patches, into the
#      cache crates/pyro-jsc-sys/build.rs reads. Taken from the newest `patched-jsc-linux-<arch>`
#      artifact of .github/workflows/jsc-linux.yml whose recorded inputs match the checkout. Artifact
#      downloads need GitHub authentication (`gh auth login` or GH_TOKEN) even on a public repository.
#      Without a match: run scripts/jsc/build.sh (hours, ~30 GB RAM).
#   3. Forge (scripts/setup-forge.sh), falling back to cargo where it cannot be installed.
#   4. `forge build --release -p pyro` (or cargo).
#
# Environment:
#   PYRO_JSC_CACHE        artifact root (default ${XDG_CACHE_HOME:-~/.cache}/pyro/jsc, as build.rs)
#   PYRO_PREBUILT_DIR     where --prebuilt unpacks (default ~/.local/share/pyro-prebuilt); it links
#                         ~/.local/bin/pyro to the binary
#   PYRO_ARTIFACT_SCAN    how many recent artifacts to try for a match (default 10)
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
build=true prebuilt=false
for arg in "$@"; do
    case "$arg" in
        --no-build) build=false ;;
        --prebuilt) prebuilt=true ;;
        -h|--help) sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
        *) echo "quick-setup.sh: unknown argument $arg" >&2; exit 2 ;;
    esac
done

[[ "$(uname -s)" == Linux ]] || { echo "quick-setup.sh: Linux only (macOS: README.md, Build)" >&2; exit 1; }
case "$(uname -m)" in
    x86_64|amd64) arch=x64 ;;
    aarch64|arm64) arch=arm64 ;;
    *) echo "quick-setup.sh: unsupported architecture $(uname -m)" >&2; exit 1 ;;
esac
sudo=(); [[ "$(id -u)" == 0 ]] || sudo=(sudo)
repo=povio/pyro
step() { printf '\n==> %s\n' "$*"; }
started=$SECONDS

if [[ "$prebuilt" == true ]]; then
    step "Latest release binary (linux-$arch)"
    dest="${PYRO_PREBUILT_DIR:-$HOME/.local/share/pyro-prebuilt}"
    tag="$(curl -fsSL "https://api.github.com/repos/$repo/releases?per_page=1" | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["tag_name"])')"
    tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
    curl -fsSL --retry 3 -o "$tmp/pyro.tgz" "https://github.com/$repo/releases/download/$tag/pyro-rust-$tag-linux-$arch.tar.gz"
    rm -rf "$dest"; mkdir -p "$dest" "$HOME/.local/bin"
    tar --warning=no-unknown-keyword -xzf "$tmp/pyro.tgz" -C "$dest" --strip-components=1
    ln -sf "$dest/pyro" "$HOME/.local/bin/pyro"
    version="$("$dest/pyro" version)"; echo "${version%%$'\n'*}"
    echo "Linked ~/.local/bin/pyro -> $dest/pyro ($((SECONDS - started)) s). Run: pyro serve --port 9222"
    exit 0
fi

step "System libraries"
pkgs=(build-essential nasm perl libicu-dev patchelf pkg-config git ca-certificates curl unzip lld
      libfontconfig-dev libfreetype-dev)
missing=()
for p in "${pkgs[@]}"; do dpkg -s "$p" >/dev/null 2>&1 || missing+=("$p"); done
if ((${#missing[@]})); then
    echo "installing: ${missing[*]}"
    "${sudo[@]}" apt-get update -qq
    "${sudo[@]}" env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends "${missing[@]}" >/dev/null
else
    echo "all present"
fi

step "Patched JavaScriptCore"
inputs="$root/crates/pyro-jsc-sys/webkit"
key="$(sh "$root/scripts/jsc/cache-key.sh")"
cache="${PYRO_JSC_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/pyro/jsc}"
out="$cache/$key"
same_inputs() {
    cmp -s "$inputs/REVISION" "$1/REVISION" && diff -rq "$inputs/patches" "$1/patches" >/dev/null
}
if [[ -f "$out/lib/libJavaScriptCore.a" ]] && same_inputs "$out/inputs"; then
    echo "cached: $out"
else
    command -v gh >/dev/null || { echo "quick-setup.sh: the gh CLI is needed to download the CI artifact" >&2; exit 1; }
    tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
    found=""
    while read -r id run branch; do
        [[ -n "$id" ]] || continue
        echo "trying artifact $id (run $run, $branch)"
        rm -rf "$tmp/x"; mkdir -p "$tmp/x"
        gh api "repos/$repo/actions/artifacts/$id/zip" > "$tmp/a.zip" || continue
        unzip -q -o "$tmp/a.zip" -d "$tmp/x" || continue
        if [[ -f "$tmp/x/lib/libJavaScriptCore.a" ]] && same_inputs "$tmp/x/inputs"; then found=$id; break; fi
        echo "  inputs differ from this checkout"
    done < <(gh api "repos/$repo/actions/artifacts?name=patched-jsc-linux-$arch&per_page=${PYRO_ARTIFACT_SCAN:-10}" \
                 --jq '.artifacts[] | select(.expired | not) | "\(.id) \(.workflow_run.id) \(.workflow_run.head_branch)"')
    if [[ -z "$found" ]]; then
        echo "quick-setup.sh: no CI artifact matches webkit/REVISION + patches ($key)." >&2
        echo "Build it with scripts/jsc/build.sh, or push the branch so jsc-linux.yml builds one." >&2
        exit 1
    fi
    rm -rf "$out"; mkdir -p "$cache"; mv "$tmp/x" "$out"
    echo "installed artifact $found: $out"
fi

step "Forge"
builder=(cargo build)
if FORGE_HOME="${FORGE_HOME:-$HOME/.forge}" "$root/scripts/setup-forge.sh" >"${TMPDIR:-/tmp}/pyro-forge-setup.log" 2>&1; then
    export PATH="${FORGE_HOME:-$HOME/.forge}/bin:$PATH"
    builder=(forge build)
    echo "ready ($(forge --forge-version | head -n 1))"
else
    echo "Forge unavailable, using cargo (log: ${TMPDIR:-/tmp}/pyro-forge-setup.log)"
    channel="$(sed -n 's/^channel = "\(.*\)"/\1/p' "$root/rust-toolchain.toml")"
    rustup toolchain install "$channel" --profile minimal --no-self-update
fi

if [[ "$build" == true ]]; then
    step "${builder[*]} --release -p pyro"
    (cd "$root" && "${builder[@]}" --release -p pyro)
    version="$("$root/target/release/pyro" version)"; echo "${version%%$'\n'*}"
fi

printf '\nDone in %d s.' "$((SECONDS - started))"
[[ "$build" == true ]] && printf ' Run: target/release/pyro serve --port 9222'
[[ "${builder[0]}" == forge ]] && printf '\nForge is in ~/.forge/bin: export PATH="$HOME/.forge/bin:$PATH"'
echo
