#!/usr/bin/env bash
# Fails when anything in the repository selects a nightly Rust toolchain.
#
# deny.toml ignores RUSTSEC-2026-0620 (curve25519-dalek 4.1.3) because the affected AVX-512 backend is compiled only
# under cfg(nightly), which that crate's build.rs sets only for a nightly rustc. That reason holds while every build
# uses stable; this check keeps it true. Reads files only (no toolchain needed).
set -euo pipefail
cd "$(dirname "$0")/../.."

fail=0
report() { echo "nightly toolchain: $1" >&2; fail=1; }

for f in rust-toolchain rust-toolchain.toml; do
  if [ -f "$f" ] && grep -qiE 'nightly' "$f"; then report "$f selects nightly"; fi
done

# `cargo +nightly`, `rustup ... nightly`, a `toolchain: nightly` input, `--default-toolchain nightly`, RUSTC_BOOTSTRAP
# (stable pretending to be nightly), and the backend override the advisory names.
pattern='(\+nightly\b|toolchain[[:space:]]*[:=][[:space:]]*"?nightly|default-toolchain[[:space:]]+nightly|rustup[^#\n]*[[:space:]]nightly\b|RUSTC_BOOTSTRAP|channel[[:space:]]*=[[:space:]]*"nightly|curve25519_dalek_backend)'
while IFS= read -r hit; do
  report "$hit"
done < <(grep -rnE "$pattern" .github/workflows scripts .cargo Cargo.toml 2>/dev/null \
           | grep -v '^scripts/ci/check-stable-toolchain.sh:' || true)

if [ "$fail" -ne 0 ]; then
  echo "A nightly toolchain makes RUSTSEC-2026-0620 apply: see the entry in deny.toml before changing this." >&2
  exit 1
fi
echo "toolchain: stable everywhere"
