#!/usr/bin/env bash
# Installs the packed tarballs (no registry for the packages under test) and
# smokes them, as CI does on each runner and as anyone can locally:
#
#   scripts/npm/smoke-install.sh TARBALL_DIR [FORK]
#
# TARBALL_DIR holds povio-pyro-VERSION.tgz and povio-pyro-<platform>-<arch>-VERSION.tgz.
# Installs the thin package plus the tarball of THIS machine's platform; runs the CLI
# and scripts/npm/smoke.mjs with Node and with Bun; then the negative case: the thin
# package alone (--omit=optional) must fail with the error that names its platform
# package. FORK (true/false, default: not checked) is the `fork:` line of `pyro version`.
set -euo pipefail

tarballs="$(cd "${1:?usage: $0 TARBALL_DIR [FORK]}" && pwd)"
fork="${2:-}"
root="$(cd "$(dirname "$0")/../.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
export npm_config_cache="${npm_config_cache:-$tmp/npm-cache}"

# The package picks its browser by process.arch/platform: Node and Bun must both be this machine's.
node_id="$(node -p 'process.platform + "-" + process.arch')"
bun_id="$(bun -e 'console.log(process.platform + "-" + process.arch)')"
[[ "$node_id" == "$bun_id" ]] || { echo "::error::Node runs as $node_id and Bun as $bun_id"; exit 1; }
[[ -z "${ARCH:-}" || "$node_id" == *"-$ARCH" ]] || { echo "::error::Node runs as $node_id, not $ARCH"; exit 1; }

shopt -s nullglob
thin=("$tarballs"/povio-pyro-[0-9]*.tgz)
platform=("$tarballs"/povio-pyro-"$node_id"-[0-9]*.tgz)
[[ ${#thin[@]} -eq 1 && ${#platform[@]} -eq 1 ]] || { echo "::error::expected one thin and one $node_id tarball in $tarballs"; exit 1; }

echo "== install the thin package and @povio/pyro-$node_id from tarballs"
mkdir "$tmp/ok" && cd "$tmp/ok"
npm init -y > /dev/null
npm install --ignore-scripts --no-audit --no-fund "${thin[0]}" "${platform[0]}"
[[ -d node_modules/@povio/pyro-$node_id ]] || { echo "::error::@povio/pyro-$node_id was not installed"; exit 1; }
[[ ! -e node_modules/@povio/pyro/native ]] || { echo "::error::the thin package ships native/"; exit 1; }
version="$(node -p 'require("./node_modules/@povio/pyro/package.json").version')"
[[ "$(node -p 'require("./node_modules/@povio/pyro-'"$node_id"'/package.json").version')" == "$version" ]]
./node_modules/.bin/pyro version
./node_modules/.bin/pyro version | grep -Fx "pyro $version"
[[ -z "$fork" ]] || ./node_modules/.bin/pyro version | grep -q "fork: $fork"
node "$root/scripts/npm/smoke.mjs"
bun "$root/scripts/npm/smoke.mjs"

echo "== the thin package alone fails with the platform package named"
mkdir "$tmp/bare" && cd "$tmp/bare"
npm init -y > /dev/null
npm install --ignore-scripts --omit=optional --no-audit --no-fund "${thin[0]}"
[[ ! -e node_modules/@povio/pyro-$node_id ]] || { echo "::error::an optional dependency was installed despite --omit=optional"; exit 1; }
if ./node_modules/.bin/pyro version > "$tmp/neg.out" 2>&1; then echo "::error::the thin package alone launched a browser"; exit 1; fi
grep -F "@povio/pyro-$node_id" "$tmp/neg.out" | grep -qF "is not installed"
grep -qF "optional dependency" "$tmp/neg.out"
grep -qF -- "--omit=optional" "$tmp/neg.out"
echo "smoke-install ok ($node_id, pyro $version)"
