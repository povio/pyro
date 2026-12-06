#!/usr/bin/env bash
# Installs and verifies the pinned Forge codegen backend matching rust-toolchain.toml.
# Used both for local development (`./scripts/setup-forge.sh`) and by CI (`.github/actions/rust-setup`).
#
# Environment overrides:
#   FORGE_HOME            Install directory (default: ~/.forge)
#   FORGE_VERSION         Pinned Forge release tag (default: v0.1.3)
#   FORGE_INSTALL_REF     Immutable 0xtlt/forge commit SHA for install.sh
#   FORGE_INSTALL_SHA256  Expected SHA-256 of install.sh at FORGE_INSTALL_REF
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/.." && pwd)"

FORGE_HOME="${FORGE_HOME:-$HOME/.forge}"
FORGE_VERSION="${FORGE_VERSION:-v0.1.3}"
FORGE_INSTALL_REF="${FORGE_INSTALL_REF:-3b644fe08c9dd26981d297d13a7eb77c783053ec}"
FORGE_INSTALL_SHA256="${FORGE_INSTALL_SHA256:-85ff2be2865b48b39a25f59cb4f11563ea8026d675e0d4d09270025aef4a3fc3}"

os_arch="$(uname -s)-$(uname -m)"
case "$os_arch" in
  Darwin-arm64|Darwin-aarch64|Linux-x86_64|Linux-amd64|Linux-aarch64|Linux-arm64) ;;
  *)
    echo "setup-forge.sh: no prebuilt Forge backend for $os_arch; use standard cargo (or WSL2 on Windows)." >&2
    exit 1
    ;;
esac

if [ "$(uname -s)" = "Linux" ] && command -v ldd >/dev/null 2>&1; then
  ldd_out="$(ldd --version 2>&1 || true)"
  case "$ldd_out" in
    *[Mm][Uu][Ss][Ll]*)
      echo "setup-forge.sh: prebuilt Forge Linux binaries require glibc; use standard cargo on musl." >&2
      exit 1
      ;;
  esac
fi

for cmd in rustup python3 curl; do
  if ! command -v "$cmd" >/dev/null 2>&1; then
    echo "setup-forge.sh: required command '$cmd' not found on PATH." >&2
    exit 1
  fi
done

if [ "${SKIP_RUSTUP:-0}" != "1" ] && [ -f "$repo_root/rust-toolchain.toml" ]; then
  channel="$(sed -n 's/^channel = "\(.*\)"/\1/p' "$repo_root/rust-toolchain.toml")"
  if [ -n "$channel" ]; then
    rustup toolchain install "$channel" --profile minimal --no-self-update
    rustup component add --toolchain "$channel" llvm-tools
  fi
fi

mkdir -p "$FORGE_HOME"

# Serialize first-time installation / upgrades across concurrent shells or CI runner registrations.
# Uses kernel-released flock so cancellation (SIGTERM) or crash (SIGKILL) never leaves a stale lock.
python3 - "$FORGE_HOME" "$FORGE_VERSION" "$FORGE_INSTALL_REF" "$FORGE_INSTALL_SHA256" <<'PY'
import fcntl, hashlib, os, subprocess, sys, tempfile

forge_home, version, ref, expected_sha = sys.argv[1:5]
lock_path = os.path.join(forge_home, ".install.lock")
with open(lock_path, "a+") as lf:
    fcntl.flock(lf.fileno(), fcntl.LOCK_EX)
    forge_bin = os.path.join(forge_home, "bin", "forge")
    installed = ""
    if os.path.isfile(forge_bin) and os.access(forge_bin, os.X_OK):
        res = subprocess.run([forge_bin, "--forge-version"], capture_output=True, text=True)
        if res.returncode == 0 and res.stdout:
            installed = res.stdout.splitlines()[0]
    if not installed.startswith(f"forge {version} "):
        url = f"https://raw.githubusercontent.com/0xtlt/forge/{ref}/install.sh"
        with tempfile.NamedTemporaryFile(prefix="forge-install-", suffix=".sh", delete=False) as tf:
            script_path = tf.name
        try:
            subprocess.run(
                [
                    "curl", "--proto", "=https", "--tlsv1.2", "-fsSL",
                    "--retry", "3", "--connect-timeout", "15", "--max-time", "60",
                    "-o", script_path, url,
                ],
                check=True,
            )
            with open(script_path, "rb") as sf:
                actual_sha = hashlib.sha256(sf.read()).hexdigest()
            if actual_sha != expected_sha:
                raise SystemExit(
                    f"Forge install.sh SHA-256 mismatch: expected {expected_sha}, got {actual_sha}"
                )
            env = os.environ.copy()
            env["FORGE_HOME"] = forge_home
            subprocess.run(["sh", script_path, "--version", version], env=env, check=True)
        finally:
            try:
                os.unlink(script_path)
            except OSError:
                pass
PY

(cd "$repo_root" && export FORGE_HOME PATH="$FORGE_HOME/bin:$PATH" && "$FORGE_HOME/bin/forge" doctor)

if [ -z "${GITHUB_PATH:-}" ]; then
  case ":${PATH:-}:" in
    *":$FORGE_HOME/bin:"*) ;;
    *)
      case "${SHELL:-}" in
        */fish) rc="$HOME/.config/fish/config.fish"; line="fish_add_path $FORGE_HOME/bin" ;;
        */zsh) rc="$HOME/.zshrc"; line="export PATH=\"$FORGE_HOME/bin:\$PATH\"" ;;
        *) rc="$HOME/.bashrc or $HOME/.profile"; line="export PATH=\"$FORGE_HOME/bin:\$PATH\"" ;;
      esac
      printf '\nAdd Forge to your PATH (in %s):\n\n    %s\n\n' "$rc" "$line"
      ;;
  esac
fi
